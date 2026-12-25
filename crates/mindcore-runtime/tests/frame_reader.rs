//! The narrow reader: reserved-kind sections hydrated at the pinned version and verified against
//! their `span_digest`, suppression and conflicts surfaced from the caller's decision, live
//! reserved-type Facts with their anchors intact, one collection at a time (HCR:83–85).
//!
//! The document store is the in-memory reference provider, so the case drives a real publication
//! and a real pinned-version read with no file system and no provider.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{json, Value};
use sqlx::Row;
use tempfile::TempDir;
use tokio::sync::Notify;

use mindcore_runtime::knowledge::{CanonicalCompiler, VERSION};
use mindcore_runtime::spoke::frame_reader::{load_hard_rules, StoreRuleVersionFence};
use mindcore_spi::frame::{FrameAdmission, RuleConflict, RuleFact, RuleSection, RuleSet};
use mindcore_spi::knowledge::{
    AttemptCredential, BatchOutcome, ChangeEntry, Compilation, Compiler, DocumentDiff,
    DocumentHead, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError, LineageRecord,
    MemoryDocumentStore, StageRequest, StagedCandidate, StoreCapabilities,
};
use mindcore_spi::retrieval::{
    RuleHead, RuleSuppression, RuleVersionFence, Suppression, HARD_RULE_ENTRY_TYPE,
};
use mindcore_sqlite::projection::{
    replace_document, CursorFence, DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow,
    SectionRow,
};
use mindcore_sqlite::{ConnectionHandle, MindStore};
use spoke_operations::SpokeResult;

const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
/// The rules document: two reserved kinds and one soft section.
const BYTES: &[u8] = b"---\ncanonical_path: docs/spec.rules\nsummary: Rules\n---\n\n# Rules\n\n\
## Keep {#keep kind=rule}\n\nKeep thirty days.\n\n\
## Optional {#optional kind=rule.waivable}\n\nPrefer short names.\n\n\
## Note {#note kind=note}\n\nsoft content\n";

/// A document carrying one hard rule and two procedures, in document position order.
const PROCEDURE_BYTES: &[u8] = b"---\ncanonical_path: docs/spec.proc\nsummary: Procedures\n---\n\n\
# Procedures\n\n\
## Keep {#keep kind=rule}\n\nKeep thirty days.\n\n\
## First {#first kind=procedure}\n\nDo the first thing.\n\n\
## Second {#second kind=procedure}\n\nDo the second thing.\n";

/// A procedure-only document: no hard rule, so a frame built from it has no hard part.
const PROCEDURE_ONLY_BYTES: &[u8] =
    b"---\ncanonical_path: docs/spec.proc-only\nsummary: Procedures\n---\n\n\
# Procedures\n\n\
## First {#first kind=procedure}\n\nDo the first thing.\n\n\
## Second {#second kind=procedure}\n\nDo the second thing.\n";

/// One hard rule and nothing else, so exactly one head read precedes its one blob read.
const ONE_RULE_BYTES: &[u8] = b"---\ncanonical_path: docs/spec.one\nsummary: One rule\n---\n\n\
# One\n\n\
## Keep {#keep kind=rule}\n\nKeep thirty days.\n";

/// The caller's section suppression decision, keyed by `(entry_id, section_id)`; anything absent
/// is applicable. The real implementation is the T-W-backed index the frame assembly supplies.
struct SyntheticSuppression(BTreeMap<(String, String), Suppression>);

impl SyntheticSuppression {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn with(mut self, entry_id: &str, section_id: &str, decision: Suppression) -> Self {
        self.0
            .insert((entry_id.to_string(), section_id.to_string()), decision);
        self
    }
}

#[async_trait]
impl RuleSuppression for SyntheticSuppression {
    async fn decide(
        &self,
        _collection: &str,
        entry_id: &str,
        section_id: &str,
    ) -> SpokeResult<Suppression> {
        SpokeResult::Ok(
            self.0
                .get(&(entry_id.to_string(), section_id.to_string()))
                .copied()
                .unwrap_or(Suppression::Applicable),
        )
    }
}

/// The authoritative published head the caller supplies. The fixtures publish version one at
/// `COMMIT`; a case that names a document overrides what the fence reports for it, and a case that
/// names none reports no live head.
struct SyntheticFence(BTreeMap<(String, String), Option<RuleHead>>);

impl SyntheticFence {
    fn new() -> Self {
        Self(BTreeMap::new())
    }

    fn with(mut self, collection: &str, entry_id: &str, head: RuleHead) -> Self {
        self.0
            .insert((collection.to_string(), entry_id.to_string()), Some(head));
        self
    }

    fn without(mut self, collection: &str, entry_id: &str) -> Self {
        self.0
            .insert((collection.to_string(), entry_id.to_string()), None);
        self
    }
}

#[async_trait]
impl RuleVersionFence for SyntheticFence {
    async fn head(&self, collection: &str, entry_id: &str) -> SpokeResult<Option<RuleHead>> {
        SpokeResult::Ok(
            self.0
                .get(&(collection.to_string(), entry_id.to_string()))
                .cloned()
                .unwrap_or(Some(RuleHead {
                    version: 1,
                    commit: COMMIT.to_string(),
                })),
        )
    }
}

#[tokio::test]
async fn store_fence_tracks_the_published_commit_and_version() {
    let documents = MemoryDocumentStore::new();
    let document = DocumentRef {
        collection: "mind_a".to_owned(),
        entry_id: "rules".to_owned(),
    };
    let fence = StoreRuleVersionFence {
        documents: &documents,
    };
    assert!(matches!(
        fence.head("mind_a", "rules").await,
        SpokeResult::Ok(None)
    ));
    let attempt = documents.begin_attempt().await.unwrap();
    let first = documents
        .stage(StageRequest {
            document: &document,
            path: "docs/rules.md",
            bytes: BYTES,
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .unwrap();
    documents.publish(&attempt, &first).await.unwrap();
    let second = documents
        .stage(StageRequest {
            document: &document,
            path: "docs/rules.md",
            bytes: b"new rules",
            expected_base: Some(1),
            attempt: &attempt,
        })
        .await
        .unwrap();
    documents.publish(&attempt, &second).await.unwrap();
    assert!(matches!(
        fence.head("mind_a", "rules").await,
        SpokeResult::Ok(Some(head)) if head.version == 2 && head.commit == second.commit.0
    ));
}

#[tokio::test]
async fn rule_reader_rejects_projection_from_another_commit_at_the_same_version() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compile()),
    )
    .await;
    let fence = StoreRuleVersionFence {
        documents: &documents,
    };
    assert!(matches!(
        load_hard_rules(
            &connection,
            &documents,
            "mind_a",
            &admission(&connection, "mind_a", &SyntheticSuppression::new()).await,
            &fence,
        )
        .await,
        SpokeResult::Reject(_)
    ));
}

async fn store(temp: &TempDir) -> MindStore {
    let store = MindStore::open(&temp.path().join("frame.db"))
        .await
        .expect("a migrated store");
    // Migration `0008` owns `revoked_at`; assert the real migration applied instead of
    // repairing the schema in the test, so a broken `0008` cannot stay invisible.
    let connection = store.connection();
    let columns = sqlx::query("SELECT name FROM pragma_table_info('knowledge_entries')")
        .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the entry table's columns");
    assert!(
        columns
            .iter()
            .any(|row| row.get::<String, _>(0) == "revoked_at"),
        "migration 0008 must add knowledge_entries.revoked_at"
    );
    store
}

async fn publish(store: &MemoryDocumentStore, collection: &str, entry_id: &str) -> u64 {
    publish_bytes(store, collection, entry_id, BYTES).await
}

async fn publish_bytes(
    store: &MemoryDocumentStore,
    collection: &str,
    entry_id: &str,
    bytes: &[u8],
) -> u64 {
    let document = DocumentRef {
        collection: collection.to_string(),
        entry_id: entry_id.to_string(),
    };
    let attempt = store.begin_attempt().await.expect("an attempt");
    let path = format!("docs/{entry_id}.md");
    let staged = store
        .stage(StageRequest {
            document: &document,
            path: &path,
            bytes,
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("staged bytes");
    let version = store.publish(&attempt, &staged).await.expect("published");
    version.version
}

fn rows(
    collection: &str,
    entry_id: &str,
    version: u64,
    bytes: &[u8],
    compiled: &Compilation,
) -> ProjectionRows {
    ProjectionRows {
        document: DocumentRow {
            collection: collection.to_string(),
            entry_id: entry_id.to_string(),
            path: format!("docs/{entry_id}.md"),
            version,
            commit: COMMIT.to_string(),
            compiler: VERSION.to_string(),
            span_digest: compiled.digest.clone(),
        },
        sections: compiled
            .sections
            .iter()
            .map(|section| SectionRow {
                section_id: section.id.clone(),
                kind: section.kind.clone(),
                byte_start: section.span.start as u64,
                byte_end: section.span.end as u64,
                title: section.heading.clone(),
                span_digest: section.span_digest.clone(),
                fingerprint: section.fingerprint.clone(),
            })
            .collect(),
        document_index: Some(DocumentIndexRow {
            title: entry_id.to_string(),
            summary: String::new(),
            tokens: r#"{}"#.to_string(),
            kind: None,
            tags: Vec::new(),
            byte_size: 0,
        }),
        section_index: compiled
            .sections
            .iter()
            .map(|section| SectionIndexRow {
                section_id: section.id.clone(),
                text: String::from_utf8_lossy(&bytes[section.span.clone()]).into_owned(),
                tokens: r#"{}"#.to_string(),
            })
            .collect(),
        vectors: Vec::new(),
    }
}

fn compile() -> Compilation {
    compile_of(BYTES)
}

fn compile_of(bytes: &[u8]) -> Compilation {
    let compiled = CanonicalCompiler
        .compile(bytes)
        .expect("the fixture compiles");
    assert!(
        compiled.violations.is_empty(),
        "the fixture is a valid document: {:?}",
        compiled.violations
    );
    compiled
}

async fn seed(connection: &ConnectionHandle, rows: &ProjectionRows) {
    match replace_document(connection, None, rows).await {
        SpokeResult::Ok(true) => {}
        SpokeResult::Ok(false) => panic!("the fixture write was fenced"),
        SpokeResult::Reject(reject) => panic!("the fixture rows were refused: {reject:?}"),
    }
}

/// Recompile an already projected document at a later version, against the cursor it left.
async fn reseed(connection: &ConnectionHandle, predecessor: &CursorFence, rows: &ProjectionRows) {
    match replace_document(connection, Some(predecessor), rows).await {
        SpokeResult::Ok(true) => {}
        SpokeResult::Ok(false) => panic!("the fixture reseed was fenced"),
        SpokeResult::Reject(reject) => panic!("the fixture rows were refused: {reject:?}"),
    }
}

async fn entry(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
    payload: Value,
    superseded_by: Option<&str>,
) {
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at, superseded_by) \
         VALUES (?1, ?2, 1, ?3, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z', ?4)",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(payload.to_string())
    .bind(superseded_by)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the fixture entry");
}

async fn admission(
    connection: &ConnectionHandle,
    collection: &str,
    suppression: &dyn RuleSuppression,
) -> FrameAdmission {
    let mut admission = FrameAdmission::default();
    let sections = sqlx::query("SELECT entry_id, section_id FROM sections WHERE collection = ?")
        .bind(collection)
        .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .unwrap();
    for row in sections {
        let entry: String = row.get("entry_id");
        let section: String = row.get("section_id");
        let decision = match suppression.decide(collection, &entry, &section).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        admission
            .sections
            .insert((collection.to_string(), entry, section), decision);
    }
    let facts = sqlx::query(
        "SELECT entry_id, revision, payload FROM knowledge_entries WHERE collection = ? \
         AND superseded_by IS NULL AND revoked_at IS NULL AND json_extract(payload, '$.entry_type') = 'rule'",
    )
    .bind(collection)
    .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .unwrap();
    for row in facts {
        let payload: String = row.get("payload");
        admission.facts.insert(
            (collection.to_string(), row.get("entry_id")),
            (
                row.get("revision"),
                *blake3::hash(payload.as_bytes()).as_bytes(),
            ),
        );
    }
    admission
}

async fn load(
    connection: &ConnectionHandle,
    store: &MemoryDocumentStore,
    collection: &str,
    suppression: &dyn RuleSuppression,
) -> RuleSet {
    let admission = admission(connection, collection, suppression).await;
    match load_hard_rules(
        connection,
        store,
        collection,
        &admission,
        &SyntheticFence::new(),
    )
    .await
    {
        SpokeResult::Ok(rules) => rules,
        SpokeResult::Reject(reject) => panic!("the rules were refused: {reject:?}"),
    }
}

fn expect_rule_section<'a>(rules: &'a RuleSet, section_id: &str) -> &'a RuleSection {
    rules
        .rules
        .iter()
        .find(|section| section.section_id == section_id)
        .unwrap_or_else(|| panic!("{section_id} was loaded with the rules"))
}

fn expect_rule_fact<'a>(rules: &'a RuleSet, entry_id: &str) -> &'a RuleFact {
    rules
        .facts
        .iter()
        .find(|fact| fact.entry_id == entry_id)
        .unwrap_or_else(|| panic!("{entry_id} was loaded with the rules"))
}

/// A rule section's bytes are the store's bytes at the pinned version, byte-for-byte, and the
/// soft section of the same document is not part of the rule set (HCR:83).
#[tokio::test]
async fn hard_rule_sections_are_loaded_whole_at_the_pinned_version() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    let compiled = compile();
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;

    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    assert_eq!(rules.rules.len(), 2, "{:?}", rules.rules);
    assert!(rules.conflicts.is_empty());
    for section in &compiled.sections {
        if !matches!(section.kind.as_str(), "rule" | "rule.waivable") {
            continue;
        }
        let loaded = expect_rule_section(&rules, &section.id);
        assert_eq!(loaded.kind, section.kind);
        assert_eq!(loaded.version, version);
        assert_eq!(
            loaded.bytes,
            BYTES[section.span.clone()].to_vec(),
            "the whole rule section travels"
        );
    }
    assert!(rules
        .rules
        .iter()
        .all(|section| section.section_id != "note"));
}

/// Soft procedures ride beside the hard rules: loaded whole at the pinned version, in document
/// position then section id, and never among the rules (SPS).
#[tokio::test]
async fn procedures_are_loaded_whole_in_position_order_beside_the_rules() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish_bytes(&documents, "mind_a", "spec.proc", PROCEDURE_BYTES).await;
    let compiled = compile_of(PROCEDURE_BYTES);
    seed(
        &connection,
        &rows("mind_a", "spec.proc", version, PROCEDURE_BYTES, &compiled),
    )
    .await;

    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    assert_eq!(rules.rules.len(), 1, "{:?}", rules.rules);
    assert_eq!(
        rules
            .procedures
            .iter()
            .map(|procedure| procedure.section_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );
    assert!(rules.unanchored.is_empty());
    for section in &compiled.sections {
        if section.kind != "procedure" {
            continue;
        }
        let loaded = rules
            .procedures
            .iter()
            .find(|procedure| procedure.section_id == section.id)
            .unwrap_or_else(|| panic!("{} was loaded with the procedures", section.id));
        assert_eq!(loaded.kind, "procedure");
        assert_eq!(loaded.version, version);
        assert_eq!(
            (loaded.byte_start, loaded.byte_end),
            (section.span.start, section.span.end)
        );
        assert_eq!(loaded.span_digest, section.span_digest);
        assert_eq!(loaded.bytes, PROCEDURE_BYTES[section.span.clone()].to_vec());
    }
}

/// A procedure is soft: a span that cannot be proven at the published head is named and skipped,
/// never a refusal, while the rules of the same document load as before (SPS).
#[tokio::test]
async fn an_unprovable_procedure_is_named_and_skipped_not_refused() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish_bytes(&documents, "mind_a", "spec.proc", PROCEDURE_BYTES).await;
    let compiled = compile_of(PROCEDURE_BYTES);
    seed(
        &connection,
        &rows("mind_a", "spec.proc", version, PROCEDURE_BYTES, &compiled),
    )
    .await;
    sqlx::query(
        "UPDATE sections SET span_digest = ?1 \
         WHERE collection = ?2 AND entry_id = ?3 AND section_id = 'second'",
    )
    .bind("0".repeat(32))
    .bind("mind_a")
    .bind("spec.proc")
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the tampered row");

    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    assert_eq!(rules.rules.len(), 1);
    assert_eq!(
        rules
            .procedures
            .iter()
            .map(|procedure| procedure.section_id.as_str())
            .collect::<Vec<_>>(),
        ["first"]
    );
    assert_eq!(
        rules
            .unanchored
            .iter()
            .map(|section| (section.entry_id.as_str(), section.section_id.as_str()))
            .collect::<Vec<_>>(),
        [("spec.proc", "second")]
    );
}

/// A procedure whose document has no live published head is named in `unanchored[]` and skipped;
/// the load still succeeds because a procedure never halts the frame. A rule in the same state
/// still refuses: a rule set that silently lost it is the failure the reader exists to prevent
/// (SPS, HCR).
#[tokio::test]
async fn a_procedure_without_an_obtainable_head_is_named_and_the_load_succeeds() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish_bytes(&documents, "mind_a", "spec.proc-only", PROCEDURE_ONLY_BYTES).await;
    let compiled = compile_of(PROCEDURE_ONLY_BYTES);
    seed(
        &connection,
        &rows(
            "mind_a",
            "spec.proc-only",
            version,
            PROCEDURE_ONLY_BYTES,
            &compiled,
        ),
    )
    .await;

    let suppression = SyntheticSuppression::new();
    let procedure_admission = admission(&connection, "mind_a", &suppression).await;
    let absent = SyntheticFence::new().without("mind_a", "spec.proc-only");
    let rules = match load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &procedure_admission,
        &absent,
    )
    .await
    {
        SpokeResult::Ok(rules) => rules,
        SpokeResult::Reject(reject) => {
            panic!("a procedure without a published head refused the load: {reject:?}")
        }
    };
    assert!(rules.rules.is_empty());
    assert!(rules.procedures.is_empty());
    assert_eq!(
        rules
            .unanchored
            .iter()
            .map(|section| section.section_id.as_str())
            .collect::<Vec<_>>(),
        ["first", "second"]
    );

    let version = publish_bytes(&documents, "mind_a", "spec.rules", BYTES).await;
    let compiled = compile();
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;
    let rules_admission = admission(&connection, "mind_a", &suppression).await;
    let absent = SyntheticFence::new().without("mind_a", "spec.rules");
    match load_hard_rules(&connection, &documents, "mind_a", &rules_admission, &absent).await {
        SpokeResult::Ok(rules) => panic!("a rule without a published head was served: {rules:?}"),
        SpokeResult::Reject(reject) => {
            assert!(
                reject.message.contains("no live published head")
                    && reject.message.contains("keep"),
                "{reject:?}"
            );
        }
    }
}

/// A suppressed procedure — a superseded or revoked one in the caller's decision — is not loaded,
/// while an applicable sibling still is (RPS, SPS).
#[tokio::test]
async fn a_suppressed_procedure_is_not_loaded() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish_bytes(&documents, "mind_a", "spec.proc", PROCEDURE_BYTES).await;
    let compiled = compile_of(PROCEDURE_BYTES);
    seed(
        &connection,
        &rows("mind_a", "spec.proc", version, PROCEDURE_BYTES, &compiled),
    )
    .await;

    let suppression =
        SyntheticSuppression::new().with("spec.proc", "first", Suppression::Suppressed);
    let rules = load(&connection, &documents, "mind_a", &suppression).await;
    assert_eq!(
        rules
            .procedures
            .iter()
            .map(|procedure| procedure.section_id.as_str())
            .collect::<Vec<_>>(),
        ["second"]
    );
    assert!(rules.unanchored.is_empty());
}

/// Bytes that do not hash to the row's `span_digest` are refused, never served as a repaired
/// copy: the frame's only way to carry a rule whole is to prove the bytes.
#[tokio::test]
async fn a_section_whose_bytes_do_not_hash_to_its_digest_is_refused() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    let compiled = compile();
    let mut rows = rows("mind_a", "spec.rules", version, BYTES, &compiled);
    let rule = rows
        .sections
        .iter_mut()
        .find(|section| section.section_id == "keep")
        .expect("the rule section");
    rule.byte_end += 1;

    seed(&connection, &rows).await;
    match load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &admission(&connection, "mind_a", &SyntheticSuppression::new()).await,
        &SyntheticFence::new(),
    )
    .await
    {
        SpokeResult::Ok(rules) => panic!("a tampered range was served: {rules:?}"),
        SpokeResult::Reject(reject) => {
            assert!(
                reject.message.contains("keep") || reject.message.contains("span_digest"),
                "the refusal names what failed: {reject:?}"
            );
        }
    }
}

/// A stale or missing cursor refuses the whole load by name: a usable-looking rule set that
/// silently lost a rule is the failure the narrow reader exists to prevent.
#[tokio::test]
async fn a_stale_or_missing_cursor_refuses_the_load_by_name() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    let compiled = compile();
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;

    sqlx::query(
        "UPDATE projection_cursors SET projected_version = 2 WHERE entry_id = 'spec.rules'",
    )
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("move the cursor off its row");
    match load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &admission(&connection, "mind_a", &SyntheticSuppression::new()).await,
        &SyntheticFence::new(),
    )
    .await
    {
        SpokeResult::Ok(rules) => panic!("a stale projection returned rules: {rules:?}"),
        SpokeResult::Reject(reject) => {
            assert!(
                reject.message.contains("spec.rules") && reject.message.contains("projection"),
                "the refusal names the document and its state: {reject:?}"
            );
        }
    }

    sqlx::query("DELETE FROM projection_cursors WHERE entry_id = 'spec.rules'")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("drop the cursor row");
    match load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &admission(&connection, "mind_a", &SyntheticSuppression::new()).await,
        &SyntheticFence::new(),
    )
    .await
    {
        SpokeResult::Ok(rules) => panic!("a missing cursor returned rules: {rules:?}"),
        SpokeResult::Reject(reject) => {
            assert!(
                reject.message.contains("no cursor"),
                "the refusal names the missing cursor: {reject:?}"
            );
        }
    }
}

/// A cursor and its document row can lag the published head together, so their agreement is not
/// freshness: an applicable rule compiled from another version — or the same version at another
/// commit — is refused by name, while a head that names the projected pair still loads
/// (HCR:83; projection engine §2.2, §5.2).
#[tokio::test]
async fn a_rule_behind_the_published_head_refuses_the_load_by_name() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    let compiled = compile();
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;

    let advanced = SyntheticFence::new().with(
        "mind_a",
        "spec.rules",
        RuleHead {
            version: version + 1,
            commit: COMMIT.to_string(),
        },
    );
    match load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &admission(&connection, "mind_a", &SyntheticSuppression::new()).await,
        &advanced,
    )
    .await
    {
        SpokeResult::Ok(rules) => panic!("a rule behind the published head was served: {rules:?}"),
        SpokeResult::Reject(reject) => {
            assert!(
                reject.message.contains("spec.rules") && reject.message.contains("version 2"),
                "the refusal names the rule document and the published version: {reject:?}"
            );
        }
    }

    // The head stays at the projected version but names another commit: a desync, not freshness.
    let moved = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
    let rewritten = SyntheticFence::new().with(
        "mind_a",
        "spec.rules",
        RuleHead {
            version,
            commit: moved.to_string(),
        },
    );
    match load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &admission(&connection, "mind_a", &SyntheticSuppression::new()).await,
        &rewritten,
    )
    .await
    {
        SpokeResult::Ok(rules) => {
            panic!("a same-version rule at another commit was served: {rules:?}")
        }
        SpokeResult::Reject(reject) => {
            assert!(
                reject.message.contains("spec.rules") && reject.message.contains(moved),
                "the refusal names the rule document and the head's commit: {reject:?}"
            );
        }
    }

    // The published head naming the projected version and commit keeps the pinned hydration.
    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    assert_eq!(rules.rules.len(), 2, "{:?}", rules.rules);
    assert!(rules.rules.iter().all(|section| section.version == version));
}

/// The freshness fence sits behind the suppression decision: a hidden rule document whose head
/// moved on neither refuses the load nor leaks into it, whether its sections are suppressed or
/// conflict (HCR:85).
#[tokio::test]
async fn a_hidden_rule_behind_the_head_neither_refuses_nor_leaks_into_the_load() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let compiled = compile();
    for entry_id in ["spec.a", "spec.hidden"] {
        let version = publish(&documents, "mind_a", entry_id).await;
        seed(
            &connection,
            &rows("mind_a", entry_id, version, BYTES, &compiled),
        )
        .await;
    }

    let fence = SyntheticFence::new().with(
        "mind_a",
        "spec.hidden",
        RuleHead {
            version: 2,
            commit: COMMIT.to_string(),
        },
    );
    let suppression = SyntheticSuppression::new()
        .with("spec.hidden", "keep", Suppression::Suppressed)
        .with("spec.hidden", "optional", Suppression::Conflict);
    let admission = admission(&connection, "mind_a", &suppression).await;
    let rules = match load_hard_rules(&connection, &documents, "mind_a", &admission, &fence).await {
        SpokeResult::Ok(rules) => rules,
        SpokeResult::Reject(reject) => panic!("a hidden stale head refused the load: {reject:?}"),
    };
    assert_eq!(
        rules.rules.len(),
        2,
        "the admitted rule document loads whole: {:?}",
        rules.rules
    );
    assert!(rules
        .rules
        .iter()
        .all(|section| section.entry_id == "spec.a"));
    assert_eq!(
        rules.conflicts,
        [RuleConflict {
            collection: "mind_a".to_string(),
            entry_id: "spec.hidden".to_string(),
            section_id: "optional".to_string(),
        }]
    );
}

/// A valid successor suppresses the old rule: it is not returned even though its section row
/// still exists (HCR:85, RPS).
#[tokio::test]
async fn a_valid_successor_suppresses_the_old_rule() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    let compiled = compile();
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;

    let suppression =
        SyntheticSuppression::new().with("spec.rules", "keep", Suppression::Suppressed);
    let rules = load(&connection, &documents, "mind_a", &suppression).await;
    assert!(rules.conflicts.is_empty());
    assert!(
        rules
            .rules
            .iter()
            .all(|section| section.section_id != "keep"),
        "the superseded rule is not loaded: {:?}",
        rules.rules
    );
    expect_rule_section(&rules, "optional");
}

/// An unadmitted (suppressed) section is decided before its projection state is read: a stale
/// hidden rule neither refuses the load nor appears in its result, while the admitted rule loads.
#[tokio::test]
async fn an_unadmitted_stale_rule_neither_refuses_nor_leaks_into_the_load() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let compiled = compile();
    for (entry_id, stale) in [("spec.a", false), ("spec.hidden", true)] {
        let version = publish(&documents, "mind_a", entry_id).await;
        seed(
            &connection,
            &rows("mind_a", entry_id, version, BYTES, &compiled),
        )
        .await;
        if stale {
            sqlx::query(
                "UPDATE projection_cursors SET projected_version = 2 WHERE entry_id = 'spec.hidden'",
            )
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("move the hidden rule's cursor off its row");
        }
    }

    // The serving face does not admit the hidden document's sections, so its decision is
    // `Suppressed` for both of them.
    let suppression = SyntheticSuppression::new()
        .with("spec.hidden", "keep", Suppression::Suppressed)
        .with("spec.hidden", "optional", Suppression::Suppressed);
    let rules = load(&connection, &documents, "mind_a", &suppression).await;
    assert!(rules.conflicts.is_empty());
    assert_eq!(
        rules.rules.len(),
        2,
        "the admitted rule document loads whole: {:?}",
        rules.rules
    );
    assert!(
        rules
            .rules
            .iter()
            .all(|section| section.entry_id == "spec.a"),
        "no hidden section is exposed: {:?}",
        rules.rules
    );
    assert!(
        !format!("{rules:?}").contains("spec.hidden"),
        "the load result names nothing of the hidden document"
    );
}

/// An undecidable suppression is reported, never returned as an applicable rule (HCR:35,85).
#[tokio::test]
async fn a_conflicting_suppression_is_reported_not_returned() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    let compiled = compile();
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;

    let suppression = SyntheticSuppression::new().with("spec.rules", "keep", Suppression::Conflict);
    let rules = load(&connection, &documents, "mind_a", &suppression).await;
    assert!(
        rules
            .rules
            .iter()
            .all(|section| section.section_id != "keep"),
        "a conflicted rule is not applicable: {:?}",
        rules.rules
    );
    assert_eq!(
        rules.conflicts,
        [RuleConflict {
            collection: "mind_a".to_string(),
            entry_id: "spec.rules".to_string(),
            section_id: "keep".to_string(),
        }]
    );
    expect_rule_section(&rules, "optional");
}

/// Only live Facts carrying the reserved `entry_type` are loaded: a superseded one is not, and a
/// live Fact of another type is not (HCR:84–85).
#[tokio::test]
async fn only_live_facts_with_the_reserved_entry_type_are_loaded() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    entry(
        &connection,
        "mind_a",
        "rule.keep",
        json!({"entry_type": HARD_RULE_ENTRY_TYPE, "canonical_name": "keep"}),
        None,
    )
    .await;
    entry(
        &connection,
        "mind_a",
        "rule.old",
        json!({"entry_type": HARD_RULE_ENTRY_TYPE, "canonical_name": "old"}),
        Some("rule.keep"),
    )
    .await;
    entry(
        &connection,
        "mind_a",
        "note.soft",
        json!({"entry_type": "note", "canonical_name": "soft"}),
        None,
    )
    .await;
    entry(
        &connection,
        "mind_a",
        "rule.gone",
        json!({"entry_type": HARD_RULE_ENTRY_TYPE, "canonical_name": "gone"}),
        None,
    )
    .await;
    sqlx::query(
        "UPDATE knowledge_entries SET revoked_at = '2026-12-02T00:00:00Z' \
         WHERE collection = 'mind_a' AND entry_id = 'rule.gone'",
    )
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("the revocation marker");

    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    assert_eq!(rules.facts.len(), 1, "{:?}", rules.facts);
    assert_eq!(
        expect_rule_fact(&rules, "rule.keep").payload["entry_type"],
        "rule"
    );
    assert!(!rules.facts.iter().any(|fact| fact.entry_id == "rule.gone"));
    assert!(!rules.facts.iter().any(|fact| fact.entry_id == "note.soft"));
    assert!(!rules.facts.iter().any(|fact| fact.entry_id == "rule.old"));
}

/// The stored anchor is carried unchanged, so a packed Fact can be walked back to the bytes it
/// cites; the payload travels as stored beside it.
#[tokio::test]
async fn a_fact_anchor_round_trips_unchanged() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let anchor = json!({
        "schema_version": 1,
        "source_id": "docs/spec.rules",
        "quote_span": {"section_id": "keep", "byte_start": 0, "byte_end": 12},
        "extensions": {"mindcore": {"document_anchor": {
            "collection": "mind_a",
            "entry_id": "spec.rules",
            "version": 1,
            "section": "keep"
        }}}
    });
    let payload = json!({
        "entry_type": HARD_RULE_ENTRY_TYPE,
        "canonical_name": "keep",
        "source_anchor": anchor.clone(),
    });
    entry(&connection, "mind_a", "rule.keep", payload.clone(), None).await;

    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    let fact = expect_rule_fact(&rules, "rule.keep");
    assert_eq!(fact.source_anchor, Some(anchor));
    assert_eq!(fact.payload, payload);
}

#[tokio::test]
async fn fact_admission_is_independent_of_section_suppression() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let version = publish(&documents, "mind_a", "spec.rules").await;
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compile()),
    )
    .await;
    entry(
        &connection,
        "mind_a",
        "spec.rules",
        json!({
            "entry_type": HARD_RULE_ENTRY_TYPE, "source_anchor": {"secret": true}
        }),
        None,
    )
    .await;
    let mut decision = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;
    let admitted = decision
        .facts
        .remove(&("mind_a".into(), "spec.rules".into()))
        .unwrap();
    let result = load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &decision,
        &SyntheticFence::new(),
    )
    .await;
    assert!(
        matches!(&result, SpokeResult::Ok(rules) if !rules.rules.is_empty() && rules.facts.is_empty())
    );
    decision
        .facts
        .insert(("mind_a".into(), "spec.rules".into()), admitted);
    decision
        .sections
        .values_mut()
        .for_each(|value| *value = Suppression::Suppressed);
    let result = load_hard_rules(
        &connection,
        &documents,
        "mind_a",
        &decision,
        &SyntheticFence::new(),
    )
    .await;
    assert!(
        matches!(&result, SpokeResult::Ok(rules) if rules.rules.is_empty() && rules.facts.len() == 1)
    );

    sqlx::query("UPDATE knowledge_entries SET payload = json_set(payload, '$.disclosure', 'owner-private'), revision = revision + 1 WHERE collection = 'mind_a' AND entry_id = 'spec.rules'")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection")).await.unwrap();
    assert!(matches!(
        load_hard_rules(
            &connection,
            &documents,
            "mind_a",
            &decision,
            &SyntheticFence::new()
        )
        .await,
        SpokeResult::Reject(_)
    ));
}

#[tokio::test]
async fn admitted_fact_changed_to_non_rule_or_deleted_refuses() {
    let temp = TempDir::new().unwrap();
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    entry(
        &connection,
        "mind_a",
        "rule.keep",
        json!({"entry_type": HARD_RULE_ENTRY_TYPE, "canonical_name": "keep"}),
        None,
    )
    .await;
    let decision = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;
    assert!(matches!(
        load_hard_rules(&connection, &documents, "mind_a", &decision, &SyntheticFence::new()).await,
        SpokeResult::Ok(rules) if rules.facts.len() == 1 && rules.facts[0].entry_id == "rule.keep"
    ));
    sqlx::query("UPDATE knowledge_entries SET revoked_at = '2026-12-02T00:00:00Z' WHERE collection = 'mind_a' AND entry_id = 'rule.keep'")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection")).await.unwrap();
    assert!(matches!(
        load_hard_rules(
            &connection,
            &documents,
            "mind_a",
            &decision,
            &SyntheticFence::new()
        )
        .await,
        SpokeResult::Reject(_)
    ));
    sqlx::query("UPDATE knowledge_entries SET revoked_at = NULL WHERE collection = 'mind_a' AND entry_id = 'rule.keep'")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection")).await.unwrap();
    sqlx::query("UPDATE knowledge_entries SET payload = json_set(payload, '$.entry_type', 'note'), revision = revision + 1 WHERE collection = 'mind_a' AND entry_id = 'rule.keep'")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection")).await.unwrap();
    assert!(matches!(
        load_hard_rules(
            &connection,
            &documents,
            "mind_a",
            &decision,
            &SyntheticFence::new()
        )
        .await,
        SpokeResult::Reject(_)
    ));
    entry(
        &connection,
        "mind_a",
        "rule.delete",
        json!({"entry_type": HARD_RULE_ENTRY_TYPE, "canonical_name": "delete"}),
        None,
    )
    .await;
    let decision = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;
    assert!(matches!(
        load_hard_rules(&connection, &documents, "mind_a", &decision, &SyntheticFence::new()).await,
        SpokeResult::Ok(rules) if rules.facts.len() == 1 && rules.facts[0].entry_id == "rule.delete"
    ));
    sqlx::query(
        "DELETE FROM knowledge_entries WHERE collection = 'mind_a' AND entry_id = 'rule.delete'",
    )
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .unwrap();
    assert!(matches!(
        load_hard_rules(
            &connection,
            &documents,
            "mind_a",
            &decision,
            &SyntheticFence::new()
        )
        .await,
        SpokeResult::Reject(_)
    ));
}

/// The reader names one collection: a rule section and a rule Fact of another collection are
/// never read (the admitted primary collection is the only candidate set before S6).
#[tokio::test]
async fn the_reader_names_one_collection_and_reads_nothing_outside_it() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = MemoryDocumentStore::new();
    let compiled = compile();
    for (collection, entry_id) in [("mind_a", "spec.a"), ("mind_b", "spec.b")] {
        let version = publish(&documents, collection, entry_id).await;
        seed(
            &connection,
            &rows(collection, entry_id, version, BYTES, &compiled),
        )
        .await;
        entry(
            &connection,
            collection,
            "rule.keep",
            json!({"entry_type": HARD_RULE_ENTRY_TYPE, "canonical_name": "keep"}),
            None,
        )
        .await;
    }

    let rules = load(
        &connection,
        &documents,
        "mind_a",
        &SyntheticSuppression::new(),
    )
    .await;
    assert!(rules
        .rules
        .iter()
        .all(|section| section.collection == "mind_a" && section.entry_id == "spec.a"));
    assert!(rules.facts.iter().all(|fact| fact.collection == "mind_a"));
    assert!(!rules.rules.is_empty() && !rules.facts.is_empty());
}

/// A document store whose first blob read parks until the test releases it, so an acquisition made
/// while the read is in flight measures whether the load still holds the tenant's one connection.
/// Later reads pass through: the case is the wait, not the number of reads.
struct ParkedBlob {
    inner: MemoryDocumentStore,
    entered: Notify,
    release: Notify,
    parked: AtomicBool,
}

impl ParkedBlob {
    fn new() -> Self {
        Self {
            inner: MemoryDocumentStore::new(),
            entered: Notify::new(),
            release: Notify::new(),
            parked: AtomicBool::new(false),
        }
    }
}

#[async_trait]
impl DocumentStore for ParkedBlob {
    fn capabilities(&self) -> StoreCapabilities {
        self.inner.capabilities()
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        self.inner.begin_attempt().await
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        self.inner.head(document).await
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        if !self.parked.swap(true, Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.inner.blob(version).await
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        self.inner.stage(request).await
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        self.inner.publish(attempt, candidate).await
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        self.inner
            .publish_batch(operation_id, attempt, candidates, lineage, require_atomic)
            .await
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        self.inner.discard(attempt).await
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        self.inner.lineage(operation_id).await
    }

    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        self.inner.write_lineage(record).await
    }

    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        self.inner.changes(document).await
    }

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        self.inner.log(from, to).await
    }

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        self.inner.diff(from, to).await
    }
}

/// The tenant's one connection is free while a rule load waits on the document store: an
/// independent operation acquires it and answers while the load's blob read is parked.
#[tokio::test]
async fn a_parked_blob_read_leaves_the_tenant_connection_free() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    connection
        .set_acquire_timeout(Duration::from_secs(2))
        .expect("a nonzero acquisition deadline");
    let documents = Arc::new(ParkedBlob::new());
    let version = publish(&documents.inner, "mind_a", "spec.rules").await;
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compile()),
    )
    .await;
    let admission = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;

    let loading = {
        let documents = Arc::clone(&documents);
        let connection = connection.clone();
        tokio::spawn(async move {
            let fence = SyntheticFence::new();
            load_hard_rules(
                &connection,
                documents.as_ref(),
                "mind_a",
                &admission,
                &fence,
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), documents.entered.notified())
        .await
        .expect("the load reaches the document store's blob read");

    let mut lease = connection
        .acquire()
        .await
        .expect("the connection is free while the blob read is parked");
    let answer: i64 = sqlx::query_scalar("SELECT 1")
        .fetch_one(&mut *lease)
        .await
        .expect("an independent statement");
    assert_eq!(answer, 1);
    drop(lease);
    documents.release.notify_one();

    match loading.await.expect("the load task") {
        SpokeResult::Ok(rules) => {
            let section = expect_rule_section(&rules, "keep");
            assert_eq!(section.version, version);
        }
        SpokeResult::Reject(reject) => panic!("the rules were refused: {reject:?}"),
    }
}

/// A published-head source the case moves while the load is parked on the document store: the
/// move touches no row, so only a second head read can see it.
struct MovingFence(Mutex<Option<RuleHead>>);

impl MovingFence {
    fn new(head: RuleHead) -> Self {
        Self(Mutex::new(Some(head)))
    }

    fn publish(&self, head: RuleHead) {
        *self.0.lock().expect("the head lock") = Some(head);
    }
}

#[async_trait]
impl RuleVersionFence for MovingFence {
    async fn head(&self, _collection: &str, _entry_id: &str) -> SpokeResult<Option<RuleHead>> {
        SpokeResult::Ok(self.0.lock().expect("the head lock").clone())
    }
}

/// A store-only publication that moves the published head while the load waits on the store is
/// refused: a rule set is only as fresh as the head that named it.
#[tokio::test]
async fn a_head_that_moves_while_the_blob_is_parked_refuses_the_load() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = Arc::new(ParkedBlob::new());
    let version = publish_bytes(&documents.inner, "mind_a", "spec.one", ONE_RULE_BYTES).await;
    seed(
        &connection,
        &rows(
            "mind_a",
            "spec.one",
            version,
            ONE_RULE_BYTES,
            &compile_of(ONE_RULE_BYTES),
        ),
    )
    .await;
    let admission = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;
    let fence = Arc::new(MovingFence::new(RuleHead {
        version,
        commit: COMMIT.to_string(),
    }));

    let loading = {
        let documents = Arc::clone(&documents);
        let connection = connection.clone();
        let fence = Arc::clone(&fence);
        tokio::spawn(async move {
            load_hard_rules(
                &connection,
                documents.as_ref(),
                "mind_a",
                &admission,
                fence.as_ref(),
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), documents.entered.notified())
        .await
        .expect("the load reaches the document store's blob read");
    // The store publishes over the head the load already checked, touching no row.
    fence.publish(RuleHead {
        version: version + 1,
        commit: "b".repeat(40),
    });
    documents.release.notify_one();

    match loading.await.expect("the load task") {
        SpokeResult::Reject(reject) => assert!(
            reject.message.contains("would be stale"),
            "the moved head refused with {}",
            reject.message
        ),
        SpokeResult::Ok(rules) => {
            panic!("a moved head answered {} rule sections", rules.rules.len())
        }
    }
}

/// A hidden document and a procedure-only document that move while the load waits do not refuse
/// it: the answer is built from the applicable rules and the admitted Facts only.
#[tokio::test]
async fn a_hidden_or_procedure_only_change_while_the_blob_is_parked_keeps_the_load() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = Arc::new(ParkedBlob::new());
    let compiled = compile();
    let hidden = publish(&documents.inner, "mind_a", "spec.hidden").await;
    seed(
        &connection,
        &rows("mind_a", "spec.hidden", hidden, BYTES, &compiled),
    )
    .await;
    let procedure = publish_bytes(
        &documents.inner,
        "mind_a",
        "spec.proc",
        PROCEDURE_ONLY_BYTES,
    )
    .await;
    seed(
        &connection,
        &rows(
            "mind_a",
            "spec.proc",
            procedure,
            PROCEDURE_ONLY_BYTES,
            &compile_of(PROCEDURE_ONLY_BYTES),
        ),
    )
    .await;
    let version = publish(&documents.inner, "mind_a", "spec.rules").await;
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compiled),
    )
    .await;
    let suppression = SyntheticSuppression::new()
        .with("spec.hidden", "keep", Suppression::Suppressed)
        .with("spec.hidden", "optional", Suppression::Suppressed)
        .with("spec.hidden", "note", Suppression::Suppressed);
    let admission = admission(&connection, "mind_a", &suppression).await;

    let loading = {
        let documents = Arc::clone(&documents);
        let connection = connection.clone();
        tokio::spawn(async move {
            let fence = SyntheticFence::new();
            load_hard_rules(
                &connection,
                documents.as_ref(),
                "mind_a",
                &admission,
                &fence,
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), documents.entered.notified())
        .await
        .expect("the load reaches the document store's blob read");
    // Two documents the answer is not built from are recompiled while the load is parked.
    reseed(
        &connection,
        &CursorFence {
            version: hidden,
            commit: COMMIT.to_string(),
            compiler: VERSION.to_string(),
        },
        &rows("mind_a", "spec.hidden", hidden + 1, BYTES, &compiled),
    )
    .await;
    reseed(
        &connection,
        &CursorFence {
            version: procedure,
            commit: COMMIT.to_string(),
            compiler: VERSION.to_string(),
        },
        &rows(
            "mind_a",
            "spec.proc",
            procedure + 1,
            PROCEDURE_ONLY_BYTES,
            &compile_of(PROCEDURE_ONLY_BYTES),
        ),
    )
    .await;
    documents.release.notify_one();

    match loading.await.expect("the load task") {
        SpokeResult::Ok(rules) => {
            assert!(
                rules
                    .rules
                    .iter()
                    .all(|section| section.entry_id == "spec.rules"),
                "only the applicable rule document is answered: {:?}",
                rules.rules
            );
            assert!(!rules.procedures.is_empty());
            assert!(rules.conflicts.is_empty());
        }
        SpokeResult::Reject(reject) => panic!(
            "a hidden or procedure-only change refused the load: {}",
            reject.message
        ),
    }
}

/// An applicable rule document that is recompiled while the load waits still refuses it: the
/// rule set would mix the state it was decided from with a state it never checked.
#[tokio::test]
async fn an_applicable_rule_that_moves_while_the_blob_is_parked_refuses_the_load() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = Arc::new(ParkedBlob::new());
    let version = publish(&documents.inner, "mind_a", "spec.rules").await;
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compile()),
    )
    .await;
    let admission = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;

    let loading = {
        let documents = Arc::clone(&documents);
        let connection = connection.clone();
        tokio::spawn(async move {
            let fence = SyntheticFence::new();
            load_hard_rules(
                &connection,
                documents.as_ref(),
                "mind_a",
                &admission,
                &fence,
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), documents.entered.notified())
        .await
        .expect("the load reaches the document store's blob read");
    reseed(
        &connection,
        &CursorFence {
            version,
            commit: COMMIT.to_string(),
            compiler: VERSION.to_string(),
        },
        &rows("mind_a", "spec.rules", version + 1, BYTES, &compile()),
    )
    .await;
    documents.release.notify_one();

    match loading.await.expect("the load task") {
        SpokeResult::Reject(reject) => assert!(
            reject.message.contains("changed while it was loaded"),
            "the moved rule refused with {}",
            reject.message
        ),
        SpokeResult::Ok(rules) => panic!(
            "a moved rule document answered {} rule sections",
            rules.rules.len()
        ),
    }
}

/// A document whose only section is soft, so the first snapshot carries no hard rule for it.
const NOTE_ONLY_BYTES: &[u8] = b"---\ncanonical_path: docs/spec.note\nsummary: Notes\n---\n\n\
# Notes\n\n\
## Kept {#kept kind=note}\n\nsoft content\n";

/// The same document recompiled so the section a frame saw as soft is now a hard rule.
const NOTE_TO_RULE_BYTES: &[u8] = b"---\ncanonical_path: docs/spec.note\nsummary: Notes\n---\n\n\
# Notes\n\n\
## Kept {#kept kind=rule}\n\nBecomes a hard rule.\n";

/// A soft section that becomes a hard rule while the load waits refuses it: the answer would omit
/// a rule the store now carries, which no applicable-rule whitelist taken from the first snapshot
/// could see.
#[tokio::test]
async fn a_section_that_becomes_a_hard_rule_while_the_blob_is_parked_refuses_the_load() {
    let temp = TempDir::new().expect("temporary root");
    let store = store(&temp).await;
    let connection = store.connection();
    let documents = Arc::new(ParkedBlob::new());
    let note = publish_bytes(&documents.inner, "mind_a", "spec.note", NOTE_ONLY_BYTES).await;
    seed(
        &connection,
        &rows(
            "mind_a",
            "spec.note",
            note,
            NOTE_ONLY_BYTES,
            &compile_of(NOTE_ONLY_BYTES),
        ),
    )
    .await;
    let version = publish(&documents.inner, "mind_a", "spec.rules").await;
    seed(
        &connection,
        &rows("mind_a", "spec.rules", version, BYTES, &compile()),
    )
    .await;
    let admission = admission(&connection, "mind_a", &SyntheticSuppression::new()).await;

    let loading = {
        let documents = Arc::clone(&documents);
        let connection = connection.clone();
        tokio::spawn(async move {
            let fence = SyntheticFence::new();
            load_hard_rules(
                &connection,
                documents.as_ref(),
                "mind_a",
                &admission,
                &fence,
            )
            .await
        })
    };
    tokio::time::timeout(Duration::from_secs(5), documents.entered.notified())
        .await
        .expect("the load reaches the document store's blob read");
    reseed(
        &connection,
        &CursorFence {
            version: note,
            commit: COMMIT.to_string(),
            compiler: VERSION.to_string(),
        },
        &rows(
            "mind_a",
            "spec.note",
            note + 1,
            NOTE_TO_RULE_BYTES,
            &compile_of(NOTE_TO_RULE_BYTES),
        ),
    )
    .await;
    documents.release.notify_one();

    match loading.await.expect("the load task") {
        SpokeResult::Reject(reject) => assert!(
            reject.message.contains("changed while it was loaded"),
            "the new hard rule refused with {}",
            reject.message
        ),
        SpokeResult::Ok(rules) => panic!(
            "a section that became a hard rule answered {} rule sections",
            rules.rules.len()
        ),
    }
}
