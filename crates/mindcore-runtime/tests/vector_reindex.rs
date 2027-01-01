//! Runtime vector reindex, post-write auto-fill, catch-up preservation, and ranked MindFrame
//! fact knowledge through real APIs and a scripted embedder.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::activation;
use mindcore_runtime::spoke::entry::catchup::{catch_up, CatchUpOutcome};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::{
    Capture, Embedder, EmbeddingIdentity, MemoryRecordsUpdateRequest, Mind, MindProviders,
    Principal, ReindexVectorsReport, SpokeRejectCode, SpokeResult, TenantAuthorities,
};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_spi::{ChannelReadiness, RetrievalInput, SpiError, VectorQuery, VisibleSet};
use mindcore_sqlite::vectors::{
    identity_hash, read_document_vectors, read_knowledge_vectors, read_record_vectors,
};
use mindcore_sqlite::MindStore;
use serde_json::json;
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::KnowledgeEntry;
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "caller_wren";
const SUBJECT: &str = "subj_wren";
const MIND: &str = "spc_vectors";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn reject_code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn identity() -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "test".to_owned(),
        model_id: "scripted".to_owned(),
        model_version: "1".to_owned(),
        dim: 2,
    }
}

fn other_identity() -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "test".to_owned(),
        model_id: "scripted".to_owned(),
        model_version: "2".to_owned(),
        dim: 2,
    }
}

/// A deterministic scripted embedder that records every text it embeds and can fail on demand.
struct ScriptedEmbedder {
    identity: Option<EmbeddingIdentity>,
    calls: AtomicUsize,
    texts: Mutex<Vec<String>>,
    fail: AtomicUsize,
}

impl ScriptedEmbedder {
    fn new(identity: Option<EmbeddingIdentity>) -> Self {
        Self {
            identity,
            calls: AtomicUsize::new(0),
            texts: Mutex::new(Vec::new()),
            fail: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn texts(&self) -> Vec<String> {
        self.texts.lock().expect("recorded texts").clone()
    }

    fn fail_after(&self, calls: usize) {
        self.fail.store(calls, Ordering::SeqCst);
    }
}

#[async_trait]
impl Embedder for ScriptedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        self.identity.as_ref()
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let remaining = self.fail.load(Ordering::SeqCst);
        if remaining > 0 && self.fail.fetch_sub(1, Ordering::SeqCst) >= 1 {
            return Err(SpiError::EmbeddingFailed("scripted failure".to_owned()));
        }
        self.texts
            .lock()
            .expect("recorded texts")
            .extend(texts.iter().cloned());
        Ok(texts.iter().map(|text| vector_for(text)).collect())
    }
}

fn vector_for(text: &str) -> Vec<f32> {
    if text.contains("lighthouse") || text.contains("beacon") {
        vec![-1.0, 0.0]
    } else if text.contains("north") || text.contains("gate") {
        vec![1.0, 0.0]
    } else if text.contains("发布") || text.contains("策略") {
        vec![0.5, 0.5]
    } else {
        vec![0.0, 1.0]
    }
}

struct Fixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<TenantRepos>,
    mind: String,
    collection: String,
}

fn principal(caller: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": caller,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("principal")
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().expect("temporary root");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: Some(MindId::new(MIND)),
            display_name: Some("Vectors".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
    Fixture {
        _dir: dir,
        store,
        repos,
        mind: created.id.as_str().to_owned(),
        collection,
    }
}

impl Fixture {
    async fn handle_with(&self, embedder: Option<Arc<dyn Embedder>>) -> Mind {
        ok(Mind::open_authenticated(&self.store, principal(OWNER), &self.mind, &self.repos).await)
            .with_providers(MindProviders {
                embedder,
                ..MindProviders::default()
            })
    }

    async fn handle(&self) -> Mind {
        self.handle_with(None).await
    }

    async fn ensure_subject(&self) {
        let adapter = mindcore_runtime::spoke::MemoryAdapter::new(false);
        let mut lease = self.store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin");
        let stage = adapter
            .ensure_subject(
                &mut tx,
                &principal(OWNER),
                json!({ "space_id": self.mind, "subject_id": SUBJECT }),
            )
            .await;
        assert!(stage.is_ok(), "subject registers: {stage:?}");
        tx.commit().await.expect("commit");
    }

    async fn write_fact(&self, handle: &Mind, entry_id: &str, summary: &str, key: &str) {
        self.put_fact(handle, entry_id, summary, None, key).await;
    }

    async fn put_fact(
        &self,
        handle: &Mind,
        entry_id: &str,
        summary: &str,
        expected_base_revision: Option<u64>,
        key: &str,
    ) {
        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody {
                summary: Some(summary.to_owned()),
                ..KnowledgeEntryBody::default()
            },
            canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                .expect("canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_owned(),
            entry_type: "fact".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: Some(1),
            schema_version: std::num::NonZeroU64::new(1).expect("schema baseline"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": format!("docs/{entry_id}"),
                    "extensions": {"mindcore": {}}
                }))
                .expect("anchor"),
            ),
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        ok(handle
            .knowledge_put(entry, expected_base_revision, key)
            .await);
    }

    async fn publish_document(&self, entry_id: &str, bytes: &[u8]) -> Arc<GitDocumentStore> {
        let documents = ok(self.repos.for_tenant(TENANT).await);
        let document = DocumentRef {
            collection: self.collection.clone(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = documents.begin_attempt().await.expect("attempt");
        let staged = documents
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}.md"),
                bytes,
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("staged");
        documents
            .publish(&attempt, &staged)
            .await
            .expect("published");
        documents
    }

    async fn create_memory(&self, handle: &Mind, key: &str, text: &str) -> String {
        let response = ok(handle
            .capture(&Capture {
                subject: SUBJECT,
                context: None,
                content: Box::leak(Box::new(json!({ "text": text }))),
                occurred_at: None,
                kind_hint: None,
                idempotency_key: Box::leak(key.to_owned().into_boxed_str()),
                extensions: Some(Box::leak(Box::new(json!({
                    "mindcore": {
                        "source_id": format!("docs/{key}"),
                        "quote_span": { "start": 0, "end": text.len() },
                    }
                })))),
            })
            .await);
        let body = serde_json::to_value(&response).expect("capture json");
        let candidate_id = body["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate id")
            .to_owned();
        let decision: spoke_schemas::memory_candidates_review_request::Decision =
            serde_json::from_value(json!({ "action": "promote" })).expect("promote");
        let reviewed = ok(handle
            .review(&candidate_id, &decision, &format!("rev-{key}"))
            .await);
        serde_json::to_value(&reviewed).expect("review json")["result"]["record_ids"][0]
            .as_str()
            .expect("record id")
            .to_owned()
    }

    async fn frame(
        &self,
        query_text: &str,
        query: Option<VectorQuery>,
        budget: usize,
    ) -> mindcore_spi::MindFrame {
        let handle = self.handle().await;
        let request = mindcore_spi::FrameRequest {
            mind_id: &self.mind,
            memory: serde_json::from_value(json!({
                "space_id": self.mind,
                "subject_id": SUBJECT,
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 }
            }))
            .expect("memory request"),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection: &self.collection,
            retrieval: RetrievalInput {
                text: query_text.to_owned(),
                query,
                k: 10,
                per_document_cap: 10,
                visible: VisibleSet::new(),
            },
            budget,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        };
        let empty = mindcore_spi::frame::FrameAdmission::default();
        let docs = mindcore_spi::knowledge::memory::MemoryDocumentStore::default();
        let unused = UnusedDeps;
        let deps = mindcore_spi::FrameDeps {
            retrieval: &unused,
            rule_reader: &unused,
            admission: &empty,
            freshness: &unused,
            documents: &docs,
        };
        ok(handle
            .assemble_mind_frame(&request, &deps, chrono::Utc::now(), None)
            .await)
    }
}

struct UnusedDeps;

#[async_trait]
impl mindcore_spi::RetrievalChannel for UnusedDeps {
    async fn search(
        &self,
        _: &str,
        _: &RetrievalInput,
    ) -> SpokeResult<mindcore_spi::RetrievalResponse> {
        unreachable!("frame assembly uses the authenticated snapshot")
    }
}

#[async_trait]
impl mindcore_spi::frame::RuleReader for UnusedDeps {
    async fn read_rules(
        &self,
        _: &dyn DocumentStore,
        _: &str,
        _: &mindcore_spi::frame::FrameAdmission,
        _: &dyn mindcore_spi::RuleVersionFence,
    ) -> SpokeResult<mindcore_spi::frame::RuleSet> {
        unreachable!("frame assembly uses the authenticated snapshot")
    }
}

#[async_trait]
impl mindcore_spi::RuleVersionFence for UnusedDeps {
    async fn head(&self, _: &str, _: &str) -> SpokeResult<Option<mindcore_spi::RuleHead>> {
        unreachable!("frame assembly uses the authenticated snapshot")
    }
}

#[tokio::test]
async fn reindex_without_embedder_or_identity_is_a_zero_provider_zero_sql_noop() {
    let fixture = fixture().await;
    let handle = fixture.handle().await;
    fixture
        .write_fact(&handle, "fact.none", "north gate", "put-none")
        .await;
    let report = ok(handle.reindex_vectors().await);
    assert_eq!(report, ReindexVectorsReport::default());

    let no_identity = Arc::new(ScriptedEmbedder::new(None));
    let handle = fixture.handle_with(Some(no_identity.clone())).await;
    let report = ok(handle.reindex_vectors().await);
    assert_eq!(report, ReindexVectorsReport::default());
    assert_eq!(
        no_identity.calls(),
        0,
        "identity-less embedder is never called"
    );
    assert!(no_identity.texts().is_empty());
}

#[tokio::test]
async fn reindex_is_refused_without_live_admission_before_provider_work() {
    let fixture = fixture().await;
    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedder.clone())).await;
    sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' \
         WHERE space_id = ? AND principal_id = ?",
    )
    .bind(&fixture.mind)
    .bind(OWNER)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("revoke grants");
    assert_eq!(
        reject_code(handle.reindex_vectors().await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(embedder.calls(), 0, "admission precedes provider work");
}

#[tokio::test]
async fn reindex_fills_document_knowledge_and_memory_vectors_under_exact_identity() {
    let fixture = fixture().await;
    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedder.clone())).await;
    fixture.ensure_subject().await;
    fixture
        .write_fact(&handle, "fact.gate", "north gate", "put-gate")
        .await;
    let documents = fixture
        .publish_document(
            "spec.notes",
            b"---\ncanonical_path: docs/spec.notes.md\nsummary: Notes\n---\n\n# Notes\n\n## Note {#note kind=note}\n\nnorth gate\n",
        )
        .await;
    let connection = fixture.store.connection();
    ok(mindcore_runtime::spoke::entry::rebuild::rebuild(&connection, documents.as_ref()).await);
    let record_id = fixture
        .create_memory(&handle, "mem-gate", "north gate")
        .await;
    let _ = handle.search("north gate", 10).await;
    let report = ok(handle.reindex_vectors().await);
    assert_eq!(report.knowledge_entries, 2, "carrier plus fact");
    assert_eq!(report.document_sections, 1);
    assert_eq!(report.memory_records, 1);
    assert_eq!(report.batches, 1);
    assert!(embedder.calls() >= 1);

    let active = identity();
    let hash = ok(identity_hash(
        &active.provider_id,
        &active.model_id,
        &active.model_version,
        active.dim,
    ));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let vectors = ok(read_knowledge_vectors(
        &mut *lease,
        &fixture.collection,
        &hash,
        &[("fact.gate", 1)],
        active.dim,
    )
    .await);
    assert!(
        vectors[0].is_some(),
        "knowledge vector stored under the identity"
    );
    let sections =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.notes", &active).await);
    assert!(
        sections.iter().any(|(section, _, _)| section == "note"),
        "document section vector stored: {sections:?}"
    );
    let memory: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT record_revision, vector FROM memory_embedding_vectors \
         WHERE record_id = ? AND identity_hash = ?",
    )
    .bind(&record_id)
    .bind(&hash)
    .fetch_optional(&mut *lease)
    .await
    .expect("memory vector read");
    assert!(memory.is_some(), "memory vector stored under the identity");
}

#[tokio::test]
async fn identities_are_isolated_and_a_second_identity_never_overwrites_the_first() {
    let fixture = fixture().await;
    let first = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(first.clone())).await;
    fixture
        .write_fact(&handle, "fact.gate", "north gate", "put-gate")
        .await;
    ok(handle.reindex_vectors().await);

    let second = Arc::new(ScriptedEmbedder::new(Some(other_identity())));
    let handle = fixture.handle_with(Some(second.clone())).await;
    ok(handle.reindex_vectors().await);

    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let first_hash = ok(identity_hash("test", "scripted", "1", 2));
    let second_hash = ok(identity_hash("test", "scripted", "2", 2));
    let first_rows = ok(read_knowledge_vectors(
        &mut *lease,
        &fixture.collection,
        &first_hash,
        &[("fact.gate", 1)],
        2,
    )
    .await);
    let second_rows = ok(read_knowledge_vectors(
        &mut *lease,
        &fixture.collection,
        &second_hash,
        &[("fact.gate", 1)],
        2,
    )
    .await);
    assert!(first_rows[0].is_some(), "first identity partition survives");
    assert!(
        second_rows[0].is_some(),
        "second identity partition exists separately"
    );
}

#[tokio::test]
async fn auto_fill_writes_after_durable_writes_and_cache_failure_never_rolls_back() {
    let fixture = fixture().await;
    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedder.clone())).await;
    fixture
        .write_fact(&handle, "fact.auto", "north gate", "put-auto")
        .await;
    let hash = ok(identity_hash("test", "scripted", "1", 2));
    let rows = {
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        ok(read_knowledge_vectors(
            &mut *lease,
            &fixture.collection,
            &hash,
            &[("fact.auto", 1)],
            2,
        )
        .await)
    };
    assert!(
        rows[0].is_some(),
        "post-write auto-fill stored the knowledge vector"
    );

    // A failing embedder must not roll back the durable knowledge write.
    let failing = Arc::new(ScriptedEmbedder::new(Some(identity())));
    failing.fail_after(1);
    let handle = fixture.handle_with(Some(failing.clone())).await;
    ok(handle
        .knowledge_put(
            KnowledgeEntry {
                adoption_anchor: None,
                body: KnowledgeEntryBody {
                    summary: Some("north gate durable".to_owned()),
                    ..KnowledgeEntryBody::default()
                },
                canonical_name: KnowledgeEntryCanonicalName::try_from("fact.durable".to_owned())
                    .expect("canonical"),
                created_at: None,
                disclosure: None,
                entry_id: "fact.durable".to_owned(),
                entry_type: "fact".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: Some(1),
                schema_version: std::num::NonZeroU64::new(1).expect("baseline"),
                source_anchor: Some(
                    serde_json::from_value(json!({
                        "schema_version": 1,
                        "source_id": "docs/fact.durable",
                        "extensions": {"mindcore": {}}
                    }))
                    .expect("anchor"),
                ),
                status: "confirmed".to_owned(),
                updated_at: None,
            },
            None,
            "put-durable",
        )
        .await);
    let stored = ok(handle.knowledge_get("fact.durable", None).await);
    assert_eq!(stored.entry_id, "fact.durable");
    let rows = {
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        ok(read_knowledge_vectors(
            &mut *lease,
            &fixture.collection,
            &hash,
            &[("fact.durable", 1)],
            2,
        )
        .await)
    };
    assert!(rows[0].is_none(), "cache failure leaves a recoverable miss");
    let report = ok(handle.reindex_vectors().await);
    assert!(report.knowledge_entries >= 3, "reindex recovers the miss");
}

#[tokio::test]
async fn catch_up_reindex_preserves_matching_identity_vectors() {
    let fixture = fixture().await;
    let _handle = fixture.handle().await;
    let documents = fixture
        .publish_document(
            "spec.notes",
            b"---\ncanonical_path: docs/spec.notes.md\nsummary: Notes\n---\n\n# Notes\n\n## Note {#note kind=note}\n\nnorth gate\n",
        )
        .await;
    let document = DocumentRef {
        collection: fixture.collection.clone(),
        entry_id: "spec.notes".to_owned(),
    };
    let connection = fixture.store.connection();
    let outcome = ok(catch_up(
        &connection,
        documents.as_ref(),
        documents.services(),
        &document,
    )
    .await);
    assert!(matches!(outcome, CatchUpOutcome::Applied { .. }));
    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedder)).await;
    ok(handle.reindex_vectors().await);
    let active = identity();
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let before =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.notes", &active).await);
    assert!(!before.is_empty(), "reindex stored section vector");
    drop(lease);

    // Mark index_ready false so catch-up reindexes the head's index rows, then reindex again.
    sqlx::query(
        "UPDATE projection_cursors SET index_ready = 0 WHERE collection = ? AND entry_id = 'spec.notes'",
    )
    .bind(&fixture.collection)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("mark index pending");
    let outcome = ok(catch_up(
        &connection,
        documents.as_ref(),
        documents.services(),
        &document,
    )
    .await);
    assert_eq!(outcome, CatchUpOutcome::Reindexed);
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let after =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.notes", &active).await);
    assert_eq!(
        after, before,
        "reindex preserves the existing matching-identity vectors"
    );
}

#[tokio::test]
async fn fact_knowledge_returns_empty_query_order_lexical_hybrid_and_honest_readiness() {
    let fixture = fixture().await;
    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedder)).await;
    fixture
        .write_fact(&handle, "fact.b", "unrelated prose", "put-b")
        .await;
    fixture
        .write_fact(&handle, "fact.a", "north gate policy", "put-a")
        .await;
    fixture
        .write_fact(&handle, "fact.cjk", "发布策略", "put-cjk")
        .await;
    fixture
        .write_fact(&handle, "fact.z", "other words", "put-z")
        .await;

    let empty = fixture.frame("", None, 8192).await;
    let ids: Vec<&str> = empty
        .fact_knowledge
        .iter()
        .map(|item| match item {
            mindcore_spi::frame_binding::FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
            _ => panic!("knowledge only"),
        })
        .collect();
    assert_eq!(ids, ["fact.a", "fact.b", "fact.cjk", "fact.z"]);
    let readiness = empty
        .completeness_flags
        .retrieval_readiness
        .expect("readiness");
    assert_eq!(readiness.vector, ChannelReadiness::Unavailable);

    let lexical = fixture.frame("north gate", None, 8192).await;
    let ids: Vec<&str> = lexical
        .fact_knowledge
        .iter()
        .map(|item| match item {
            mindcore_spi::frame_binding::FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
            _ => panic!("knowledge only"),
        })
        .collect();
    assert_eq!(
        ids[0], "fact.a",
        "lexical relevance orders the matching entry first"
    );
    assert_eq!(
        lexical
            .completeness_flags
            .retrieval_readiness
            .expect("readiness")
            .vector,
        ChannelReadiness::Unavailable,
        "no query vector means vector readiness is unavailable"
    );

    // Stored knowledge vectors under the exact identity let the vector channel rank.
    ok(handle.reindex_vectors().await);
    let query = VectorQuery {
        vector: vec![1.0, 0.0],
        identity: identity(),
    };
    let hybrid = fixture.frame("zzz", Some(query.clone()), 8192).await;
    let ids: Vec<&str> = hybrid
        .fact_knowledge
        .iter()
        .map(|item| match item {
            mindcore_spi::frame_binding::FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
            _ => panic!("knowledge only"),
        })
        .collect();
    assert_eq!(
        ids[0], "fact.a",
        "hybrid rank puts the vector-matching fact first: {ids:?}"
    );
    assert_eq!(
        hybrid
            .completeness_flags
            .retrieval_readiness
            .expect("readiness")
            .vector,
        ChannelReadiness::Served
    );

    let foreign = VectorQuery {
        vector: vec![1.0, 0.0],
        identity: other_identity(),
    };
    let unavailable = fixture.frame("zzz", Some(foreign), 8192).await;
    assert_eq!(
        unavailable
            .completeness_flags
            .retrieval_readiness
            .expect("readiness")
            .vector,
        ChannelReadiness::Unavailable,
        "another identity never fabricates vector readiness"
    );
}

#[tokio::test]
async fn auto_fill_embeds_only_the_written_documents_sections() {
    let fixture = fixture().await;
    let seed = fixture
        .handle_with(Some(Arc::new(ScriptedEmbedder::new(Some(identity())))))
        .await;
    ok(seed
        .write_document(
            &SourceDocument {
                entry_id: "spec.old".to_owned(),
                bytes: "unrelated words about a river\n".to_owned(),
            },
            None,
            "wd-old",
        )
        .await);
    let active = identity();
    let old_before = {
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.old", &active).await)
    };
    assert!(!old_before.is_empty(), "the existing document is embedded");

    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let writer = fixture.handle_with(Some(embedder.clone())).await;
    ok(writer
        .write_document(
            &SourceDocument {
                entry_id: "spec.new".to_owned(),
                bytes: "north gate policy\n".to_owned(),
            },
            None,
            "wd-new",
        )
        .await);
    assert!(
        embedder.calls() >= 1,
        "auto-fill embeds the written document"
    );
    let texts = embedder.texts();
    assert!(
        texts.iter().any(|text| text.contains("north gate")),
        "the written document's section is embedded: {texts:?}"
    );
    assert!(
        texts.iter().all(|text| !text.contains("river")),
        "unrelated existing documents are not re-embedded: {texts:?}"
    );

    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let new_sections =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.new", &active).await);
    assert!(
        new_sections
            .iter()
            .any(|(section, _, _)| section == "source"),
        "the written document's section vector is stored: {new_sections:?}"
    );
    let old_after =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.old", &active).await);
    assert_eq!(
        old_after, old_before,
        "the unrelated document's vectors stay untouched"
    );
}

#[tokio::test]
async fn auto_fill_returns_early_when_ensure_refuses_without_calling_the_embedder() {
    let fixture = fixture().await;
    let seed = fixture
        .handle_with(Some(Arc::new(ScriptedEmbedder::new(Some(identity())))))
        .await;
    ok(seed
        .write_document(
            &SourceDocument {
                entry_id: "spec.z-old".to_owned(),
                bytes: "old document\n".to_owned(),
            },
            None,
            "wd-old",
        )
        .await);
    let corrupted = sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ? \
         WHERE collection = ? AND entry_id = 'spec.z-old'",
    )
    .bind("0".repeat(40))
    .bind(&fixture.collection)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("corrupt cursor");
    assert_eq!(corrupted.rows_affected(), 1);

    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let writer = fixture.handle_with(Some(embedder.clone())).await;
    ok(writer
        .write_document(
            &SourceDocument {
                entry_id: "spec.a-new".to_owned(),
                bytes: "north gate policy\n".to_owned(),
            },
            None,
            "wd-new",
        )
        .await);
    assert_eq!(
        embedder.calls(),
        0,
        "a refused ensure returns before calling the embedder"
    );
    assert!(embedder.texts().is_empty());

    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let document_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM documents WHERE collection = ? AND entry_id = 'spec.a-new'",
    )
    .bind(&fixture.collection)
    .fetch_one(&mut *lease)
    .await
    .expect("durable document count");
    assert_eq!(document_count, 1, "the durable write remains");
    let section_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sections WHERE collection = ? AND entry_id = 'spec.a-new'",
    )
    .bind(&fixture.collection)
    .fetch_one(&mut *lease)
    .await
    .expect("projected section count");
    assert!(
        section_count > 0,
        "the ensure projected the new document before refusing the collection"
    );
    let vectors =
        ok(
            read_document_vectors(&mut *lease, &fixture.collection, "spec.a-new", &identity())
                .await,
        );
    assert!(
        vectors.is_empty(),
        "no section vector was written after the refused ensure: {vectors:?}"
    );
}

#[tokio::test]
async fn fact_knowledge_respects_the_shared_budget_and_reports_truncation() {
    let fixture = fixture().await;
    let handle = fixture.handle().await;
    fixture
        .write_fact(&handle, "fact.a", "north gate", "put-a")
        .await;
    let frame = fixture.frame("north gate", None, 40).await;
    assert!(
        frame.fact_knowledge.is_empty(),
        "tight budget omits fact items"
    );
    assert!(frame
        .completeness_flags
        .truncated
        .iter()
        .any(|entry| entry.contains("fact.a")));
}

fn knowledge_ids(frame: &mindcore_spi::MindFrame) -> Vec<&str> {
    frame
        .fact_knowledge
        .iter()
        .map(|item| match item {
            mindcore_spi::frame_binding::FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
            _ => panic!("knowledge only"),
        })
        .collect()
}

#[tokio::test]
async fn summary_less_knowledge_state_and_attributes_are_retrievable() {
    let fixture = fixture().await;
    let embedder = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedder)).await;
    fixture
        .write_fact(&handle, "fact.other", "unrelated prose", "put-other")
        .await;
    let body: KnowledgeEntryBody = serde_json::from_value(json!({
        "state": {"topic": "lighthouse"},
        "attributes": [{"trait_type": "asset", "value": "beacon"}]
    }))
    .expect("a summary-less body with state and attributes");
    let entry = KnowledgeEntry {
        adoption_anchor: None,
        body,
        canonical_name: KnowledgeEntryCanonicalName::try_from("fact.lighthouse".to_owned())
            .expect("canonical"),
        created_at: None,
        disclosure: None,
        entry_id: "fact.lighthouse".to_owned(),
        entry_type: "fact".to_owned(),
        extensions: Default::default(),
        modules: Default::default(),
        owner: None,
        revision: Some(1),
        schema_version: std::num::NonZeroU64::new(1).expect("baseline"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": "docs/fact.lighthouse",
                "extensions": {"mindcore": {}}
            }))
            .expect("anchor"),
        ),
        status: "confirmed".to_owned(),
        updated_at: None,
    };
    ok(handle.knowledge_put(entry, None, "put-lighthouse").await);

    let lexical = fixture.frame("lighthouse", None, 8192).await;
    assert_eq!(
        knowledge_ids(&lexical)[0],
        "fact.lighthouse",
        "state-only content ranks lexically"
    );
    let attribute = fixture.frame("beacon", None, 8192).await;
    assert_eq!(
        knowledge_ids(&attribute)[0],
        "fact.lighthouse",
        "attribute-only content ranks lexically"
    );
    let query = VectorQuery {
        vector: vec![-1.0, 0.0],
        identity: identity(),
    };
    let vector = fixture.frame("zzz", Some(query), 8192).await;
    assert_eq!(
        knowledge_ids(&vector)[0],
        "fact.lighthouse",
        "summary-less body content is embedded and ranks by vector"
    );
    assert_eq!(
        vector
            .completeness_flags
            .retrieval_readiness
            .expect("readiness")
            .vector,
        ChannelReadiness::Served
    );
}

#[tokio::test]
async fn a_changed_section_body_drops_and_never_ranks_the_old_vector() {
    let fixture = fixture().await;
    let embedded = Arc::new(ScriptedEmbedder::new(Some(identity())));
    let handle = fixture.handle_with(Some(embedded)).await;
    ok(handle
        .write_document(
            &SourceDocument {
                entry_id: "spec.edit".to_owned(),
                bytes: "north gateway\n".to_owned(),
            },
            None,
            "wd-edit-1",
        )
        .await);
    let active = identity();
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let before =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.edit", &active).await);
    drop(lease);
    assert_eq!(before.len(), 1, "the first body is embedded");
    let (section_id, old_fingerprint, _) = before[0].clone();
    assert_eq!(section_id, "source");

    // The same section id with a changed body must drop the old vector during catch-up.
    let lexical = fixture.handle().await;
    ok(lexical
        .write_document(
            &SourceDocument {
                entry_id: "spec.edit".to_owned(),
                bytes: "south harbor\n".to_owned(),
            },
            Some(1),
            "wd-edit-2",
        )
        .await);
    let _ = ok(lexical.search("projection-warmup-absent", 1).await);
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let after =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.edit", &active).await);
    let (new_section_id, new_fingerprint): (String, String) = sqlx::query_as(
        "SELECT section_id, fingerprint FROM sections \
         WHERE collection = ?1 AND entry_id = 'spec.edit' ORDER BY byte_start, section_id LIMIT 1",
    )
    .bind(&fixture.collection)
    .fetch_one(&mut *lease)
    .await
    .expect("the updated section");
    drop(lease);
    assert!(
        after.is_empty(),
        "a same-id changed body does not preserve the old vector: {after:?}"
    );
    assert_eq!(new_section_id, section_id, "the section id is unchanged");
    assert_ne!(
        new_fingerprint, old_fingerprint,
        "the changed body has a new fingerprint"
    );

    let hits = ok(lexical
        .search_with_vector(
            "zebraquasar",
            VectorQuery {
                vector: vec![1.0, 0.0],
                identity: active.clone(),
            },
            10,
        )
        .await);
    assert!(
        hits.is_empty(),
        "the old embedding never ranks the changed section: {hits:?}"
    );
}

struct UpdateDuringEmbed {
    identity: EmbeddingIdentity,
    updater: tokio::sync::Mutex<Option<Mind>>,
    updated: AtomicBool,
}

#[async_trait]
impl Embedder for UpdateDuringEmbed {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        if !self.updated.swap(true, Ordering::SeqCst) {
            if let Some(handle) = self.updater.lock().await.as_ref() {
                ok(handle
                    .write_document(
                        &SourceDocument {
                            entry_id: "spec.fresh".to_owned(),
                            bytes: "south harbor\n".to_owned(),
                        },
                        Some(1),
                        "wd-during-embed",
                    )
                    .await);
                let _ = handle.search("projection-warmup-absent", 1).await;
            }
        }
        Ok(texts.iter().map(|text| vector_for(text)).collect())
    }
}

#[tokio::test]
async fn document_update_during_embedding_does_not_write_a_stale_vector() {
    let fixture = fixture().await;
    let seed = fixture.handle().await;
    ok(seed
        .write_document(
            &SourceDocument {
                entry_id: "spec.fresh".to_owned(),
                bytes: "north gateway\n".to_owned(),
            },
            None,
            "wd-fresh-1",
        )
        .await);
    ok(seed.search("projection-warmup-absent", 1).await);

    let updater = fixture.handle().await;
    let embedder = Arc::new(UpdateDuringEmbed {
        identity: identity(),
        updater: tokio::sync::Mutex::new(Some(updater)),
        updated: AtomicBool::new(false),
    });
    let writer = fixture.handle_with(Some(embedder)).await;
    let report = ok(writer.reindex_vectors().await);
    assert_eq!(
        report.document_sections, 0,
        "the stale section is skipped inside the write transaction"
    );
    let active = identity();
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let stored =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.fresh", &active).await);
    assert!(
        stored.is_empty(),
        "no embedding of the old body was stored: {stored:?}"
    );
    let current_fingerprint: String = sqlx::query_scalar(
        "SELECT fingerprint FROM sections \
         WHERE collection = ?1 AND entry_id = 'spec.fresh' AND section_id = 'source'",
    )
    .bind(&fixture.collection)
    .fetch_one(&mut *lease)
    .await
    .expect("the updated section fingerprint");
    drop(lease);

    ok(writer.reindex_vectors().await);
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let stored =
        ok(read_document_vectors(&mut *lease, &fixture.collection, "spec.fresh", &active).await);
    assert!(
        stored
            .iter()
            .any(|(section, fingerprint, _)| section == "source"
                && fingerprint == &current_fingerprint),
        "a later reindex stores the current body under its fingerprint: {stored:?}"
    );
}

fn record_update_request(
    mind: &str,
    record_id: &str,
    expected_revision: u64,
    text: &str,
    key: &str,
) -> MemoryRecordsUpdateRequest {
    serde_json::from_value(json!({
        "space_id": mind,
        "record_id": record_id,
        "expected_revision": expected_revision,
        "content": { "text": text },
        "idempotency_key": key,
    }))
    .expect("record update request")
}

struct KnowledgeUpdateDuringEmbed {
    identity: EmbeddingIdentity,
    updater: tokio::sync::Mutex<Option<Mind>>,
    updated: AtomicBool,
}

#[async_trait]
impl Embedder for KnowledgeUpdateDuringEmbed {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        if !self.updated.swap(true, Ordering::SeqCst) {
            if let Some(handle) = self.updater.lock().await.as_ref() {
                let entry = KnowledgeEntry {
                    adoption_anchor: None,
                    body: KnowledgeEntryBody {
                        summary: Some("south harbor".to_owned()),
                        ..KnowledgeEntryBody::default()
                    },
                    canonical_name: KnowledgeEntryCanonicalName::try_from("fact.fresh".to_owned())
                        .expect("canonical name"),
                    created_at: None,
                    disclosure: None,
                    entry_id: "fact.fresh".to_owned(),
                    entry_type: "fact".to_owned(),
                    extensions: Default::default(),
                    modules: Default::default(),
                    owner: None,
                    revision: Some(1),
                    schema_version: std::num::NonZeroU64::new(1).expect("schema baseline"),
                    source_anchor: Some(
                        serde_json::from_value(json!({
                            "schema_version": 1,
                            "source_id": "docs/fact.fresh",
                            "extensions": {"mindcore": {}}
                        }))
                        .expect("anchor"),
                    ),
                    status: "confirmed".to_owned(),
                    updated_at: None,
                };
                ok(handle
                    .knowledge_put(entry, Some(2), "put-during-embed")
                    .await);
            }
        }
        Ok(texts.iter().map(|text| vector_for(text)).collect())
    }
}

#[tokio::test]
async fn knowledge_update_during_embedding_does_not_write_a_stale_vector_and_keeps_handle_usable() {
    let fixture = fixture().await;
    let updater = fixture.handle().await;
    fixture
        .write_fact(&updater, "fact.fresh", "north gate", "put-fresh-1")
        .await;

    let embedder = Arc::new(KnowledgeUpdateDuringEmbed {
        identity: identity(),
        updater: tokio::sync::Mutex::new(Some(updater)),
        updated: AtomicBool::new(false),
    });
    let writer = fixture.handle_with(Some(embedder)).await;
    fixture
        .put_fact(
            &writer,
            "fact.fresh",
            "north gate v2",
            Some(1),
            "put-writer-update",
        )
        .await;

    let active = identity();
    let hash = ok(identity_hash(
        &active.provider_id,
        &active.model_id,
        &active.model_version,
        active.dim,
    ));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let rows = ok(read_knowledge_vectors(
        &mut *lease,
        &fixture.collection,
        &hash,
        &[("fact.fresh", 2), ("fact.fresh", 3)],
        active.dim,
    )
    .await);
    assert!(
        rows.iter().all(Option::is_none),
        "a stale revision auto-fill stores no vector: {rows:?}"
    );
    drop(lease);

    fixture
        .write_fact(&writer, "fact.after", "north gate after", "put-after")
        .await;
    let current = ok(writer.knowledge_get("fact.fresh", None).await);
    assert_eq!(current.body.summary.as_deref(), Some("south harbor"));
    assert_eq!(current.revision, Some(3));
    let written = ok(writer.knowledge_get("fact.after", None).await);
    assert_eq!(written.body.summary.as_deref(), Some("north gate after"));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let stored = ok(read_knowledge_vectors(
        &mut *lease,
        &fixture.collection,
        &hash,
        &[("fact.after", 1)],
        active.dim,
    )
    .await);
    assert!(
        stored[0].is_some(),
        "the same handle still auto-fills a fresh write: {stored:?}"
    );
}

struct MemoryUpdateDuringEmbed {
    identity: EmbeddingIdentity,
    updater: tokio::sync::Mutex<Option<Mind>>,
    mind: String,
    record_id: String,
    updated: AtomicBool,
}

#[async_trait]
impl Embedder for MemoryUpdateDuringEmbed {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        if !self.updated.swap(true, Ordering::SeqCst) {
            if let Some(handle) = self.updater.lock().await.as_ref() {
                let request = record_update_request(
                    &self.mind,
                    &self.record_id,
                    2,
                    "south harbor",
                    "rec-during-embed",
                );
                ok(handle.update_record(&request).await);
            }
        }
        Ok(texts.iter().map(|text| vector_for(text)).collect())
    }
}

#[tokio::test]
async fn memory_update_during_embedding_does_not_write_a_stale_vector_and_keeps_handle_usable() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;
    let updater = fixture.handle().await;
    let record_id = fixture
        .create_memory(&updater, "mem-fresh", "north gate")
        .await;

    let embedder = Arc::new(MemoryUpdateDuringEmbed {
        identity: identity(),
        updater: tokio::sync::Mutex::new(Some(updater)),
        mind: fixture.mind.clone(),
        record_id: record_id.clone(),
        updated: AtomicBool::new(false),
    });
    let writer = fixture.handle_with(Some(embedder)).await;
    ok(writer
        .update_record(&record_update_request(
            &fixture.mind,
            &record_id,
            1,
            "north gate v2",
            "rec-writer-update",
        ))
        .await);

    let active = identity();
    let hash = ok(identity_hash(
        &active.provider_id,
        &active.model_id,
        &active.model_version,
        active.dim,
    ));
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let rows = ok(read_record_vectors(
        &mut *lease,
        &hash,
        &[(&record_id, 2), (&record_id, 3)],
        active.dim,
    )
    .await);
    assert!(
        rows.iter().all(Option::is_none),
        "a stale revision auto-fill stores no vector: {rows:?}"
    );
    drop(lease);

    ok(writer
        .update_record(&record_update_request(
            &fixture.mind,
            &record_id,
            3,
            "south harbor after",
            "rec-writer-after",
        ))
        .await);
    let read = serde_json::to_value(ok(writer
        .get_record(
            &serde_json::from_value(json!({
                "space_id": fixture.mind,
                "record_id": record_id,
            }))
            .expect("get request"),
        )
        .await))
    .expect("record json");
    assert_eq!(read["record"]["content"]["text"], "south harbor after");
    assert_eq!(read["record"]["revision"], 4);
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let stored = ok(read_record_vectors(&mut *lease, &hash, &[(&record_id, 4)], active.dim).await);
    assert!(
        stored[0].is_some(),
        "the same handle still auto-fills a fresh record update: {stored:?}"
    );
}
