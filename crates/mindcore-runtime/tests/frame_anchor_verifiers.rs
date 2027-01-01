//! Production Fact verification in the admitted frame: a Fact whose anchor names bytes of an
//! admitted document assembles, and every anchor that cannot be proven against the admitted read
//! set refuses the frame with the existing named failure. The assembly path calls no provider.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_runtime::knowledge::CanonicalCompiler;
use mindcore_runtime::{Mind, MindProviders};
use mindcore_spi::frame::{FrameAdmission, FrameDeps, FrameRequest, RuleReader, RuleSet};
use mindcore_spi::knowledge::memory::MemoryDocumentStore;
use mindcore_spi::knowledge::{Compiler, DocumentRef, DocumentStore, StageRequest};
#[cfg(feature = "serving")]
use mindcore_spi::MindWorkflows;
use mindcore_spi::{
    Embedder, EmbeddingIdentity, Reasoner, RetrievalChannel, RetrievalInput, RetrievalResponse,
    RuleHead, RuleVersionFence, SpiError, StructuredReasonRequest, VisibleSet,
};
use mindcore_sqlite::{ConnectionHandle, MindStore, TenantAuthorities};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{KnowledgeEntry, Principal};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const OWNER: &str = "p_wren";
const SOURCE: &str = "spec.rules";

/// The fixture document: one note section the Fact anchors name. `SOURCE_MARKER` is body prose a
/// refusal must never echo.
const SOURCE_MARKER: &str = "MARKER-SOURCE-BODY-DO-NOT-LEAK";
/// The Fact payload's own marker, likewise never echoed by a refusal.
const FACT_MARKER: &str = "MARKER-FACT-PAYLOAD-DO-NOT-LEAK";

const DOCUMENT: &[u8] = b"---\ncanonical_path: docs/spec.rules\nsummary: Rules\n---\n\n# Rules\n\n## Note {#note kind=note}\n\nMARKER-SOURCE-BODY-DO-NOT-LEAK Keep this.\n";

/// The source document published while a frame is in release: the same canonical path and section
/// id, different body prose, so the head and its digest both move.
#[cfg(feature = "serving")]
const MOVED_DOCUMENT: &[u8] = b"---\ncanonical_path: docs/spec.rules\nsummary: Rules\n---\n\n# Rules\n\n## Note {#note kind=note}\n\nMARKER-SOURCE-BODY-DO-NOT-LEAK Keep this, revised.\n";

/// A second disclosed document cited only by a recalled Memory record, so a storage fault on its
/// bytes is a soft-only source fault: it can never be the hard-rule part's.
const NOTES_SOURCE: &str = "notes.only";
const NOTES_DOCUMENT: &[u8] = b"---\ncanonical_path: docs/notes.only\nsummary: Notes\n---\n\n# Notes\n\n## Body {#body kind=note}\n\nMARKER-NOTES-BODY-DO-NOT-LEAK Remember this.\n";

fn principal() -> Principal {
    serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": { "mindcore": { "tenant": TENANT } }
    }))
    .expect("the test principal")
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// Publish one document body at `entry_id` in `collection`, over the tenant's own repositories.
async fn publish_document(
    connection: &ConnectionHandle,
    repos: &mindcore_runtime::spoke::entry::TenantRepos,
    collection: &str,
    entry_id: &str,
    path: &str,
    bytes: &[u8],
) {
    let documents = ok(repos.for_tenant(TENANT).await);
    let document = DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    };
    let attempt = documents.begin_attempt().await.expect("an attempt");
    let staged = documents
        .stage(StageRequest {
            document: &document,
            path,
            bytes,
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("a staged document");
    documents.publish(&attempt, &staged).await.expect("a head");
    ok(mindcore_runtime::spoke::entry::rebuild::rebuild(connection, &documents).await);
}

/// Insert one document's own disclosure record, so the frame's layered read set names it.
async fn disclose(connection: &ConnectionHandle, collection: &str, entry_id: &str) {
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the disclosure row");
    ok(mindcore_sqlite::write_entry(
        &mut tx,
        collection,
        KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                .expect("a canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_owned(),
            entry_type: "spec".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        },
        None,
    )
    .await);
    tx.commit().await.expect("commit the disclosure row");
    drop(lease);
}

/// Remove one document's tree object, leaving its commit readable. Head listing, attribution and
/// rule reads still succeed; only the document bytes an anchor names cannot be read, so the storage
/// fault surfaces exactly in source resolution.
fn corrupt_document_tree_at(repo_path: &std::path::Path, entry_id: &str) {
    let git = |arguments: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--git-dir")
            .arg(repo_path)
            .args(arguments)
            .output()
            .expect("git is available");
        assert!(output.status.success(), "git {arguments:?} failed");
        String::from_utf8(output.stdout).expect("git output is UTF-8")
    };
    let listing = git(&["show-ref"]);
    // The ref name percent-encodes every byte outside `a-z 0-9 - _`.
    let suffix = format!("/{}/head", entry_id.replace('.', "%2E"));
    let commit = listing
        .lines()
        .find(|line| line.ends_with(&suffix))
        .and_then(|line| line.split_whitespace().nth(1))
        .expect("the document's head ref")
        .to_owned();
    let commit_body = git(&["cat-file", "-p", &commit]);
    let tree = commit_body
        .lines()
        .find_map(|line| line.strip_prefix("tree "))
        .expect("the commit names a tree")
        .trim()
        .to_owned();
    let loose = repo_path.join("objects").join(&tree[..2]).join(&tree[2..]);
    std::fs::remove_file(&loose).expect("the document's tree object is loose");
}

/// One tenant authority, one Mind and its published source document.
struct Fixture {
    _dir: TempDir,
    /// The one store over this fixture's database. A serving side takes it for good: the file is
    /// never opened twice in this process, and a case that needs the facade opens it first.
    store: Option<MindStore>,
    repos: Arc<mindcore_runtime::spoke::entry::TenantRepos>,
    collection: String,
    connection: ConnectionHandle,
    /// The tenant's bare document repository, for storage-fault induction.
    repo_path: std::path::PathBuf,
}

impl Fixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("a temporary root");
        Self::open_in(dir).await
    }

    /// The same fixture under a caller-owned root, so a second tenant can share it.
    async fn open_under(root: &TempDir) -> Self {
        let dir = TempDir::new_in(root.path()).expect("a fixture root");
        Self::open_in(dir).await
    }

    async fn open_in(dir: TempDir) -> Self {
        let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let store = MindStore::from_tenant(
            &authority,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the Mind");
        ok(mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: Some(mindcore_base::ids::MindId::new(MIND)),
                display_name: None,
                owner: CallerId::new(OWNER),
            },
        )
        .await);
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the subject");
        ok(mindcore_runtime::spoke::MemoryAdapter::new(false)
            .ensure_subject(
                &mut tx,
                &principal(),
                json!({ "space_id": MIND, "subject_id": "subj_wren" }),
            )
            .await);
        tx.commit().await.expect("commit the subject");
        drop(lease);
        let repos = Arc::new(mindcore_runtime::spoke::entry::TenantRepos::new(
            Arc::clone(&authorities),
        ));
        let collection =
            mindcore_sqlite::minds::knowledge_collection_of(&mindcore_base::ids::MindId::new(MIND));
        publish_document(
            &store.connection(),
            &repos,
            &collection,
            SOURCE,
            "docs/spec.rules.md",
            DOCUMENT,
        )
        .await;
        // The document's own disclosure record: the frame's layered read set names it.
        disclose(&store.connection(), &collection, SOURCE).await;
        let connection = store.connection();
        let repo_path = authority.repo_path.clone();
        Self {
            _dir: dir,
            store: Some(store),
            repos,
            collection,
            connection,
            repo_path,
        }
    }

    /// The `note` section's pinned span and digest, as the compiler the projection uses reads them.
    fn note_handle(&self) -> (u64, u64, String) {
        let compilation = CanonicalCompiler
            .compile(DOCUMENT)
            .expect("the fixture compiles");
        let section = compilation
            .sections
            .iter()
            .find(|section| section.id == "note")
            .expect("the fixture's note section");
        (
            section.span.start as u64,
            section.span.end as u64,
            section.span_digest.clone(),
        )
    }

    /// Insert one live rule Fact carrying `anchor`, built on the Mind's own carrier payload.
    async fn put_fact(&self, entry_id: &str, anchor: Value) {
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = 'ke_carrier'",
        )
        .bind(&self.collection)
        .fetch_one(&mut *self.connection.acquire().await.expect("conn"))
        .await
        .expect("the carrier payload");
        let mut payload: Value =
            serde_json::from_str(&template).expect("the carrier payload is JSON");
        payload["entry_id"] = json!(entry_id);
        payload["entry_type"] = json!("rule");
        payload["body"] = json!({ "summary": FACT_MARKER });
        payload["source_anchor"] = anchor;
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(&self.collection)
        .bind(entry_id)
        .bind(payload.to_string())
        .execute(&mut *self.connection.acquire().await.expect("conn"))
        .await
        .expect("the Fact row");
    }

    /// Remove one document's tree object, leaving its commit readable; see
    /// [`corrupt_document_tree_at`].
    fn corrupt_document_tree(&self, entry_id: &str) {
        corrupt_document_tree_at(&self.repo_path, entry_id);
    }

    async fn drop_fact(&self, entry_id: &str) {
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = ?")
            .bind(&self.collection)
            .bind(entry_id)
            .execute(&mut *self.connection.acquire().await.expect("conn"))
            .await
            .expect("the Fact row is removed");
    }

    fn anchor(&self, section: &str, start: u64, end: u64, digest: &str) -> Value {
        json!({
            "schema_version": 1,
            "source_id": format!("docs/{SOURCE}"),
            "extensions": { "mindcore": {
                "document_ref": { "collection": self.collection, "entry_id": SOURCE },
                "version": 1,
                "section_id": section,
                "byte_start": start,
                "byte_end": end,
                "span_digest": digest,
            }}
        })
    }

    /// The same anchor under the `quote_span` nesting a capture stored before the document
    /// namespace existed; the document member stays where resolution finds it.
    fn legacy_anchor(&self, section: &str, start: u64, end: u64, digest: &str) -> Value {
        let mut anchor = self.anchor(section, start, end, digest);
        let namespace = anchor["extensions"]["mindcore"].take();
        anchor["extensions"]["mindcore"] = json!({ "quote_span": namespace });
        anchor
    }

    fn request_for(&self, budget: usize) -> FrameRequest<'_> {
        FrameRequest {
            mind_id: MIND,
            memory: serde_json::from_value(json!({
                "space_id": MIND,
                "subject_id": "subj_wren",
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 }
            }))
            .expect("the recall request"),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection: &self.collection,
            retrieval: RetrievalInput {
                text: "frame".into(),
                query: None,
                k: 10,
                per_document_cap: 10,
                visible: VisibleSet::new(),
            },
            budget,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        }
    }

    /// Assemble through the admitted snapshot of `session`, as the production entry does.
    #[cfg(feature = "serving")]
    async fn assemble_with(
        &self,
        session: Arc<dyn mindcore_spi::frame::FrameSession>,
    ) -> Result<mindcore_spi::MindFrame, SpokeReject> {
        self.assemble_releasing(session, None, 4000).await
    }

    /// The same assembly with an optional retrieval modifier and a chosen M2 budget, so a test can
    /// observe what the frame emits after both have acted.
    #[cfg(feature = "serving")]
    async fn assemble_releasing(
        &self,
        session: Arc<dyn mindcore_spi::frame::FrameSession>,
        modifier: Option<&dyn mindcore_spi::frame::RetrievalMod>,
        budget: usize,
    ) -> Result<mindcore_spi::MindFrame, SpokeReject> {
        let admission = FrameAdmission::default();
        let documents = MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &Unreachable,
            rule_reader: &Unreachable,
            admission: &admission,
            freshness: &Unreachable,
            documents: &documents,
        };
        let workflows = mindcore_spi::SpiMindWorkflows::new(
            mindcore_runtime::spoke::MemoryWorkflowBinding::new(self.connection.clone(), false),
        )
        .with_frame_session(session);
        match workflows
            .assemble_mind_frame(
                &principal(),
                &self.request_for(budget),
                &deps,
                Utc::now(),
                modifier,
            )
            .await
        {
            Ok(frame) => Ok(frame),
            Err(SpiError::Settlement(reject)) => Err(reject),
            Err(other) => panic!("unexpected assembly error: {other:?}"),
        }
    }

    /// The fixture's one store.
    fn store(&self) -> &MindStore {
        self.store
            .as_ref()
            .expect("a serving side holds the fixture store")
    }

    /// The serving side over this fixture's tenant authority and repositories. It takes the
    /// fixture's store for good: one process serves this file once.
    #[cfg(feature = "serving")]
    async fn serve(&mut self) -> mindcore_runtime::MindcoreServe {
        ok(mindcore_runtime::MindcoreServe::new(
            self.store
                .take()
                .expect("the serving side already took the fixture store"),
            self.repos.authorities().clone(),
            self.repos.clone(),
            false,
            |_| Ok(()),
        ))
    }

    /// The production facade handle over this fixture: the same composition both entry paths read.
    async fn handle(&self, now: DateTime<Utc>, providers: Arc<ProviderCounter>) -> Mind {
        ok(Mind::open_authenticated_with_clock(
            self.store(),
            principal(),
            MIND,
            &self.repos,
            Arc::new(FixedClock(now)),
        )
        .await)
        .with_providers(MindProviders {
            embedder: Some(providers.clone()),
            reasoner: Some(providers.clone()),
            ..MindProviders::default()
        })
    }

    /// The frame tool's complete replay request for this fixture.
    fn arguments(&self, now: DateTime<Utc>) -> Value {
        json!({
            "mind_id": MIND,
            "memory": {
                "space_id": MIND,
                "subject_id": "subj_wren",
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 }
            },
            "counterparty_id": "other",
            "scene_ctx": "scene",
            "collection": self.collection,
            "retrieval": { "text": "frame", "k": 10, "per_document_cap": 10 },
            "budget": 4000,
            "now": now.to_rfc3339(),
        })
    }

    /// Assemble through the frame tool over the fixture's own tenant repositories.
    async fn assemble_tool(&self, now: DateTime<Utc>) -> SpokeResult<Value> {
        mindcore_runtime::frame_tool::assemble(
            &principal(),
            &self.repos,
            &self.connection,
            false,
            self.arguments(now),
        )
        .await
    }

    async fn assemble(&self) -> Result<(mindcore_spi::MindFrame, usize), SpokeReject> {
        self.assemble_at(Utc::now()).await
    }

    /// The same assembly at a pinned time, so an entry path's wire answer can be compared byte for
    /// byte with this one.
    async fn assemble_at(
        &self,
        now: DateTime<Utc>,
    ) -> Result<(mindcore_spi::MindFrame, usize), SpokeReject> {
        match self.assemble_observed(now).await {
            (Ok(frame), providers) => Ok((frame, providers)),
            (Err(reject), _) => Err(reject),
        }
    }

    /// The same assembly at a pinned time, keeping the provider count whether the frame assembles
    /// or refuses: a refused assembly must still be observed to call no provider.
    async fn assemble_observed(
        &self,
        now: DateTime<Utc>,
    ) -> (Result<mindcore_spi::MindFrame, SpokeReject>, usize) {
        self.assemble_observed_with(now, 4000).await
    }

    /// The same as [`Fixture::assemble_observed`] at a chosen budget, so the overflow path can be
    /// driven below the hard part's own size.
    async fn assemble_observed_with(
        &self,
        now: DateTime<Utc>,
        budget: usize,
    ) -> (Result<mindcore_spi::MindFrame, SpokeReject>, usize) {
        let providers = Arc::new(ProviderCounter::default());
        let handle = self.handle(now, providers.clone()).await;
        (
            self.assemble_over(&handle, now, budget).await,
            providers.count(),
        )
    }

    /// The same assembly over a handle the caller already opened: a serving side holds the
    /// fixture's store, so this path cannot open another one.
    async fn assemble_over(
        &self,
        handle: &Mind,
        now: DateTime<Utc>,
        budget: usize,
    ) -> Result<mindcore_spi::MindFrame, SpokeReject> {
        let admission = FrameAdmission::default();
        let documents = MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &Unreachable,
            rule_reader: &Unreachable,
            admission: &admission,
            freshness: &Unreachable,
            documents: &documents,
        };
        match handle
            .assemble_mind_frame(&self.request_for(budget), &deps, now, None)
            .await
        {
            SpokeResult::Ok(frame) => Ok(frame),
            SpokeResult::Reject(reject) => Err(reject),
        }
    }
}

struct FixedClock(DateTime<Utc>);

impl mindcore_spi::frame::FrameClock for FixedClock {
    fn now(&self) -> DateTime<Utc> {
        self.0
    }
}

#[derive(Default)]
struct ProviderCounter(AtomicUsize);

impl ProviderCounter {
    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Embedder for ProviderCounter {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        None
    }
    async fn embed_batch(&self, _: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(SpiError::EmbeddingsUnavailable)
    }
}

#[async_trait]
impl Reasoner for ProviderCounter {
    async fn reason_structured(&self, _: StructuredReasonRequest<'_>) -> Result<Value, SpiError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Err(SpiError::ReasonerUnavailable)
    }
}

/// The assembly never reaches a session-less dependency: the production snapshot answers first.
struct Unreachable;

#[async_trait]
impl RetrievalChannel for Unreachable {
    async fn search(&self, _: &str, _: &RetrievalInput) -> SpokeResult<RetrievalResponse> {
        panic!("a frame assembly reads its admitted snapshot only")
    }
}

#[async_trait]
impl RuleReader for Unreachable {
    async fn read_rules(
        &self,
        _: &dyn DocumentStore,
        _: &str,
        _: &FrameAdmission,
        _: &dyn RuleVersionFence,
    ) -> SpokeResult<RuleSet> {
        panic!("a frame assembly reads its admitted snapshot only")
    }
}

#[async_trait]
impl RuleVersionFence for Unreachable {
    async fn head(&self, _: &str, _: &str) -> SpokeResult<Option<RuleHead>> {
        panic!("a frame assembly reads its admitted snapshot only")
    }
}

/// A refusal must carry no source or Fact body byte: neither the document's prose, the Fact's
/// payload marker, nor structured details that could spell either.
fn assert_bodyless(refusal: &SpokeReject, case: &str) {
    assert!(
        !refusal.message.contains(SOURCE_MARKER),
        "{case}: the refusal echoed source body bytes: {}",
        refusal.message
    );
    assert!(
        !refusal.message.contains(FACT_MARKER),
        "{case}: the refusal echoed Fact body bytes: {}",
        refusal.message
    );
    assert!(
        refusal.details.is_none(),
        "{case}: the refusal carried details: {:?}",
        refusal.details
    );
}

/// Open a second tenant with its own authority, repository and Mind, and publish the same document
/// there. Its collection and digest are real: an anchor naming them is refused by isolation, not by
/// absence.
async fn foreign_source(root: &TempDir) -> (String, String) {
    let authorities = Arc::new(ok(
        TenantAuthorities::open(root.path().join("foreign")).await
    ));
    let authority = ok(authorities.for_tenant("other").await);
    let store = MindStore::from_tenant(
        &authority,
        mindcore_runtime::HostServices::single_threaded(),
    );
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the foreign Mind");
    ok(mindcore_sqlite::minds::create(
        &mut tx,
        &mindcore_sqlite::minds::CreateMind {
            mind_id: Some(mindcore_base::ids::MindId::new("spc_ash")),
            display_name: None,
            owner: CallerId::new("p_ash"),
        },
    )
    .await);
    tx.commit().await.expect("commit the foreign Mind");
    drop(lease);
    let repos = mindcore_runtime::spoke::entry::TenantRepos::new(Arc::clone(&authorities));
    let documents = ok(repos.for_tenant("other").await);
    let collection = mindcore_sqlite::minds::knowledge_collection_of(
        &mindcore_base::ids::MindId::new("spc_ash"),
    );
    let document = DocumentRef {
        collection: collection.clone(),
        entry_id: SOURCE.into(),
    };
    let attempt = documents.begin_attempt().await.expect("an attempt");
    let staged = documents
        .stage(StageRequest {
            document: &document,
            path: "docs/spec.rules.md",
            bytes: DOCUMENT,
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("a staged foreign document");
    documents
        .publish(&attempt, &staged)
        .await
        .expect("a foreign head");
    (collection, blake3::hash(DOCUMENT).to_hex()[..32].to_owned())
}

/// AC: a section-backed Fact anchor whose document and version are in the admitted read set
/// assembles, and the assembly calls no provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_section_backed_fact_anchored_to_its_source_assembles() {
    let fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    fixture
        .put_fact("spec.fact", fixture.anchor("note", start, end, &digest))
        .await;
    let (frame, providers) = fixture
        .assemble()
        .await
        .expect("the anchored Fact assembles");
    assert!(
        frame.m1.iter().any(|rule| rule.entry_id == "spec.fact"),
        "the verified Fact is in the hard part"
    );
    assert_eq!(providers, 0, "the assembly calls no provider");
}

/// AC: a whole-document anchor (empty `section_id`) verifies against the document's own bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_document_fact_anchor_assembles() {
    let fixture = Fixture::open().await;
    let digest = blake3::hash(DOCUMENT).to_hex()[..32].to_owned();
    fixture
        .put_fact(
            "spec.fact",
            fixture.anchor("", 0, DOCUMENT.len() as u64, &digest),
        )
        .await;
    let (frame, providers) = fixture
        .assemble()
        .await
        .expect("the anchored Fact assembles");
    assert!(frame.m1.iter().any(|rule| rule.entry_id == "spec.fact"));
    assert_eq!(providers, 0, "the assembly calls no provider");
}

/// AC: every anchor that cannot be proven against the admitted read set refuses the frame with the
/// existing named failure, and never with a source byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unprovable_fact_anchor_refuses_bodylessly() {
    let fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    let whole = blake3::hash(DOCUMENT).to_hex()[..32].to_owned();
    let mut cross_collection = fixture.anchor("note", start, end, &digest);
    cross_collection["extensions"]["mindcore"]["document_ref"]["collection"] =
        json!("mind:spc_elsewhere");
    let mut stale = fixture.anchor("note", start, end, &digest);
    stale["extensions"]["mindcore"]["version"] = json!(9);
    let mut unknown_source = fixture.anchor("note", start, end, &digest);
    unknown_source["extensions"]["mindcore"]["document_ref"]["entry_id"] = json!("spec.absent");
    let cases = [
        ("cross-collection", cross_collection),
        ("stale-revision", stale),
        ("unknown-source", unknown_source),
        (
            "wrong-section",
            fixture.anchor("absent", start, end, &digest),
        ),
        ("bad-span", fixture.anchor("note", 0, 1_000_000, &digest)),
        (
            "bad-digest",
            fixture.anchor("note", start, end, &"0".repeat(32)),
        ),
        (
            "whole-bad-digest",
            fixture.anchor("", 0, DOCUMENT.len() as u64, &"0".repeat(32)),
        ),
        ("whole-bad-span", fixture.anchor("", 0, 1_000_000, &whole)),
        // A digest that is correct for a proper subrange proves only that subrange: a
        // whole-document anchor must prove the whole pinned artefact.
        (
            "whole-proper-subrange",
            fixture.anchor("", start, end, &digest),
        ),
    ];
    for (case, anchor) in cases {
        fixture.put_fact("spec.fact", anchor).await;
        let (result, providers) = fixture.assemble_observed(Utc::now()).await;
        match result {
            Err(refusal) => {
                assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{case}");
                assert!(
                    refusal.message.contains("UNANCHORED_HARD_RULE")
                        && refusal.message.contains("spec.fact"),
                    "{case}: the named failure: {}",
                    refusal.message
                );
                assert_bodyless(&refusal, case);
                assert_eq!(providers, 0, "{case}: the refusal calls no provider");
            }
            Ok(_) => panic!("{case}: an unprovable anchor must refuse the frame"),
        }
        fixture.drop_fact("spec.fact").await;
    }
}

/// AC: a source document of another tenant — a real head with the same bytes and digest — is not in
/// this frame's admitted read set, so its Fact refuses by isolation with no body bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cross_tenant_fact_anchor_refuses_without_reaching_the_foreign_source() {
    let root = TempDir::new().expect("the shared root");
    let fixture = Fixture::open_under(&root).await;
    let (foreign_collection, foreign_digest) = foreign_source(&root).await;
    let mut anchor = fixture.anchor("", 0, DOCUMENT.len() as u64, &foreign_digest);
    anchor["extensions"]["mindcore"]["document_ref"]["collection"] = json!(foreign_collection);
    fixture.put_fact("spec.fact", anchor).await;
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "cross-tenant");
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE"),
                "the named failure: {}",
                refusal.message
            );
            assert_bodyless(&refusal, "cross-tenant");
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "a foreign-tenant source must refuse the frame; rules={}",
            frame.m1.len()
        ),
    }
}

/// AC: a storage fault during whole-document source resolution propagates as the fixed bodyless
/// storage error, never as an invalid-anchor refusal and never with source or Fact bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_failure_during_whole_document_resolution_stays_a_storage_error() {
    let fixture = Fixture::open().await;
    let digest = blake3::hash(DOCUMENT).to_hex()[..32].to_owned();
    fixture
        .put_fact(
            "spec.fact",
            fixture.anchor("", 0, DOCUMENT.len() as u64, &digest),
        )
        .await;
    // Warm the projection first: a catch-up that still has to project reads the document itself,
    // and that fault would be the catch-up's, not the Fact's. With the cursor current, the only
    // reader of the document's bytes is the Fact's own source resolution.
    fixture
        .assemble()
        .await
        .expect("the warm assembly reads the document");
    // The document's tree object alone is unreadable: every commit object the head and rule reads
    // need stays intact, so the failure surfaces where the Fact's source bytes are read.
    fixture.corrupt_document_tree(SOURCE);
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::InternalError,
                "a storage fault is not an invalid anchor: {}",
                refusal.message
            );
            assert_eq!(
                refusal.message, "knowledge storage is unavailable",
                "the fixed bodyless storage text"
            );
            assert_bodyless(&refusal, "storage-failure");
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "an unreadable source must refuse the frame; rules={}",
            frame.m1.len()
        ),
    }
}

/// The Memory record's body marker: a refusal must never echo it.
const MEMORY_MARKER: &str = "MARKER-MEMORY-BODY-DO-NOT-LEAK";

impl Fixture {
    /// The section-backed Memory anchor: the record body is exactly the section's bytes.
    fn memory_section_anchor(&self) -> Value {
        let (start, end, digest) = self.note_handle();
        json!({
            "document_ref": { "collection": self.collection, "entry_id": SOURCE },
            "version": 1,
            "section_id": "note",
            "byte_start": start,
            "byte_end": end,
            "span_digest": digest,
        })
    }

    /// The whole-document Memory anchor: `section_id` empty, the digest over the whole file.
    fn memory_whole_anchor(&self) -> Value {
        self.memory_whole_anchor_for(SOURCE, DOCUMENT)
    }

    /// A whole-document Memory anchor over any disclosed document body.
    fn memory_whole_anchor_for(&self, entry_id: &str, bytes: &[u8]) -> Value {
        json!({
            "document_ref": { "collection": self.collection, "entry_id": entry_id },
            "version": 1,
            "section_id": "",
            "byte_start": 0,
            "byte_end": bytes.len() as u64,
            "span_digest": blake3::hash(bytes).to_hex()[..32].to_owned(),
        })
    }

    /// Insert one live Memory record whose single provenance anchor carries `quote_span`.
    async fn put_memory_record(&self, record_id: &str, body: &str, quote_span: Value) {
        self.put_memory_record_with_anchors(
            record_id,
            body,
            &[(format!("docs/{SOURCE}"), quote_span)],
        )
        .await;
    }

    /// Insert one live Memory record carrying several provenance anchors, in order.
    async fn put_memory_record_with_anchors(
        &self,
        record_id: &str,
        body: &str,
        anchors: &[(String, Value)],
    ) {
        let content = json!({ "text": body });
        let anchors: Vec<Value> = anchors
            .iter()
            .map(|(source_id, quote_span)| {
                json!({
                    "schema_version": 1,
                    "source_id": source_id,
                    "extensions": { "mindcore": { "quote_span": quote_span } }
                })
            })
            .collect();
        let provenance = json!({
            "source_context_ids": [],
            "anchors": anchors,
            "captured_by": OWNER,
            "captured_at": "2020-01-01T00:00:00Z"
        });
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
              scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
              revision, created_at, updated_at) \
             VALUES (?, ?, 'subj_wren', 'fact', ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, \
                     '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(record_id)
        .bind(MIND)
        .bind(content.to_string())
        .bind(provenance.to_string())
        .execute(&mut *self.connection.acquire().await.expect("conn"))
        .await
        .expect("the Memory row");
    }

    fn memory_item(frame: &mindcore_spi::MindFrame, record_id: &str) -> bool {
        frame.m2.iter().any(|item| {
            matches!(item, mindcore_spi::frame_binding::FrameItem::Memory { record_id: id, .. } if id == record_id)
        })
    }

    /// The section's exact bytes, as the record body must be.
    fn note_body(&self) -> String {
        let compilation = CanonicalCompiler
            .compile(DOCUMENT)
            .expect("the fixture compiles");
        let section = compilation
            .sections
            .iter()
            .find(|section| section.id == "note")
            .expect("the fixture's note section");
        String::from_utf8(DOCUMENT[section.span.clone()].to_vec()).expect("the section is UTF-8")
    }
}

/// AC: a section-backed Memory anchor whose body equals the pinned section bytes enters the frame,
/// and the assembly calls no provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_section_backed_memory_anchor_enters_the_frame() {
    let fixture = Fixture::open().await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;
    let (frame, providers) = fixture
        .assemble()
        .await
        .expect("the verified Memory record assembles");
    assert!(
        Fixture::memory_item(&frame, "rec_note"),
        "the verified Memory record is in the frame"
    );
    assert!(
        !frame
            .completeness_flags
            .unanchored
            .contains(&"rec_note".to_owned()),
        "a verified Memory record is not listed unanchored"
    );
    assert_eq!(providers, 0, "the assembly calls no provider");
}

/// AC: a whole-document Memory anchor (empty `section_id`) verifies against the document's own
/// bytes when the record body equals the document text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_whole_document_memory_anchor_enters_the_frame() {
    let fixture = Fixture::open().await;
    let body = String::from_utf8(DOCUMENT.to_vec()).expect("the document is UTF-8");
    fixture
        .put_memory_record("rec_whole", &body, fixture.memory_whole_anchor())
        .await;
    let (frame, providers) = fixture
        .assemble()
        .await
        .expect("the verified whole-document Memory record assembles");
    assert!(Fixture::memory_item(&frame, "rec_whole"));
    assert_eq!(providers, 0, "the assembly calls no provider");
}

/// AC: every anchor that cannot be proven is excluded from the frame and named in `unanchored`:
/// legacy minimal, unknown source, wrong revision, span outside the source, bad digest and body
/// mismatch. No case echoes a source or Memory body byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unprovable_memory_anchor_stays_excluded_and_listed() {
    let fixture = Fixture::open().await;
    let body = fixture.note_body();
    let (start, end, _digest) = fixture.note_handle();

    let mut unknown_source = fixture.memory_section_anchor();
    unknown_source["document_ref"]["entry_id"] = json!("spec.absent");
    let mut stale = fixture.memory_section_anchor();
    stale["version"] = json!(9);
    let mut bad_span = fixture.memory_section_anchor();
    bad_span["byte_end"] = json!(1_000_000u64);
    let mut bad_digest = fixture.memory_section_anchor();
    bad_digest["span_digest"] = json!("0".repeat(32));
    let mut cross_collection = fixture.memory_section_anchor();
    cross_collection["document_ref"]["collection"] = json!("mind:spc_elsewhere");
    let note_digest = fixture.note_handle().2;
    // A structurally complete anchor whose bytes are the real section, but whose record body is
    // something else, must not verify.
    let cases = [
        (
            "legacy",
            body.clone(),
            json!({ "start": start, "end": end }),
        ),
        ("unknown-source", body.clone(), unknown_source),
        ("stale-revision", body.clone(), stale),
        ("bad-span", body.clone(), bad_span),
        ("bad-digest", body.clone(), bad_digest),
        ("cross-collection", body.clone(), cross_collection),
        // A whole-document anchor whose range and digest cover only a correct proper subrange
        // proves that subrange, not the document. The body equals that subrange's bytes, so only
        // the complete-range requirement can refuse it.
        (
            "whole-proper-subrange",
            body.clone(),
            json!({
                "document_ref": { "collection": fixture.collection, "entry_id": SOURCE },
                "version": 1,
                "section_id": "",
                "byte_start": start,
                "byte_end": end,
                "span_digest": note_digest,
            }),
        ),
        (
            "body-mismatch",
            format!("{MEMORY_MARKER} not the section bytes"),
            fixture.memory_section_anchor(),
        ),
    ];
    for (case, record_body, anchor) in cases {
        fixture
            .put_memory_record("rec_case", &record_body, anchor)
            .await;
        let (frame, providers) = fixture
            .assemble()
            .await
            .unwrap_or_else(|reject| panic!("{case}: assembly refused: {reject:?}"));
        assert!(
            !Fixture::memory_item(&frame, "rec_case"),
            "{case}: an unprovable Memory anchor must not enter the frame"
        );
        assert!(
            frame
                .completeness_flags
                .unanchored
                .contains(&"rec_case".to_owned()),
            "{case}: the excluded record is named in unanchored"
        );
        assert_eq!(providers, 0, "{case}: the assembly calls no provider");
        sqlx::query("DELETE FROM memory_records WHERE record_id = 'rec_case'")
            .execute(&mut *fixture.connection.acquire().await.expect("conn"))
            .await
            .expect("the case record is removed");
    }
}

/// A snapshot decorator that bumps every recalled record's revision after the production
/// admission resolved its anchors: the SPI verifier is then asked a key this admission never
/// recorded — the cache-miss case.
#[cfg(feature = "serving")]
struct RevisionBump<'a>(Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>);

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSnapshot for RevisionBump<'_> {
    fn content(&self) -> &mindcore_spi::frame::FrameContent {
        self.0.content()
    }

    fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
        self.0.fact_anchor_verifier()
    }

    fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
        self.0.memory_anchor_verifier()
    }

    async fn read_rules(&self) -> Result<RuleSet, SpiError> {
        self.0.read_rules().await
    }

    async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
        self.0.document_heads().await
    }

    async fn search(&self, input: &RetrievalInput) -> Result<RetrievalResponse, SpiError> {
        self.0.search(input).await
    }

    async fn recall(
        &self,
        request: &spoke_schemas::MemoryRecallRequest,
        query: Option<&mindcore_spi::VectorQuery>,
    ) -> Result<mindcore_spi::PageVectors, SpiError> {
        let mut records = self.0.recall(request, query).await?;
        for row in &mut records {
            if let spoke_schemas::RetainedRecord::LiveRecord(record) = &mut row.record {
                record.revision =
                    std::num::NonZeroU64::new(record.revision.get() + 1).expect("a revision");
            }
        }
        Ok(records)
    }

    async fn revalidate_release(&self) -> Result<(), SpiError> {
        self.0.revalidate_release().await
    }

    async fn revalidate_host_selections(
        &self,
        selections: &[mindcore_spi::routing::HostSelection],
    ) -> Result<(), SpiError> {
        self.0.revalidate_host_selections(selections).await
    }
}

/// A frame session whose admitted snapshot bumps recalled record revisions.
#[cfg(feature = "serving")]
struct BumpingSession(Arc<dyn mindcore_spi::frame::FrameSession>);

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSession for BumpingSession {
    fn principal(&self) -> &Principal {
        self.0.principal()
    }

    async fn admit(
        &self,
        mind_id: &str,
    ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
        Ok(Box::new(RevisionBump(self.0.admit(mind_id).await?)))
    }
}

/// AC: a Memory key this admission never resolved is a cache miss, never a default allow. A record
/// whose revision moved after resolution stays excluded and is named in `unanchored`.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_memory_anchor_cache_miss_stays_excluded_and_listed() {
    let mut fixture = Fixture::open().await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;

    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    // Control: the same production admission, unmodified, admits the record.
    let admitted = fixture
        .assemble_with(session.clone())
        .await
        .expect("the unmodified admission admits the record");
    assert!(Fixture::memory_item(&admitted, "rec_note"));

    let frame = fixture
        .assemble_with(Arc::new(BumpingSession(session)))
        .await
        .expect("a cache miss excludes the record, it does not refuse the frame");
    assert!(
        !Fixture::memory_item(&frame, "rec_note"),
        "a revision this admission never resolved must not enter the frame"
    );
    assert!(
        frame
            .completeness_flags
            .unanchored
            .contains(&"rec_note".to_owned()),
        "the cache-missed record is named in unanchored"
    );
}

/// AC: a storage fault during Memory anchor resolution propagates as the fixed bodyless storage
/// error, never as an unanchored exclusion and never with source or Memory body bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_failure_during_memory_resolution_stays_a_storage_error() {
    let fixture = Fixture::open().await;
    let body = String::from_utf8(DOCUMENT.to_vec()).expect("the document is UTF-8");
    fixture
        .put_memory_record("rec_whole", &body, fixture.memory_whole_anchor())
        .await;
    // Warm the projection: the catch-up reads the document itself, so with the cursor current the
    // only reader of these bytes is the Memory anchor's own resolution.
    let (warm, providers) = fixture.assemble_observed(Utc::now()).await;
    let warm = warm.expect("the warm assembly reads the document");
    assert!(Fixture::memory_item(&warm, "rec_whole"));
    assert_eq!(providers, 0, "the warm assembly calls no provider");

    fixture.corrupt_document_tree(SOURCE);
    // Prove the fault is Memory resolution's: with no Memory record to resolve, the same corrupt
    // store still assembles (the Fact path reads no rule from this note-only document).
    sqlx::query("DELETE FROM memory_records WHERE record_id = 'rec_whole'")
        .execute(&mut *fixture.connection.acquire().await.expect("conn"))
        .await
        .expect("the Memory record is removed");
    let (without, providers) = fixture.assemble_observed(Utc::now()).await;
    without.expect("without a Memory anchor the corrupt document is never read");
    assert_eq!(providers, 0, "the control assembly calls no provider");
    fixture
        .put_memory_record("rec_whole", &body, fixture.memory_whole_anchor())
        .await;
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::InternalError,
                "a storage fault is not an anchor miss: {}",
                refusal.message
            );
            assert_eq!(
                refusal.message, "knowledge storage is unavailable",
                "the fixed bodyless storage text"
            );
            assert!(
                !refusal.message.contains(SOURCE_MARKER)
                    && !refusal.message.contains(MEMORY_MARKER)
                    && !refusal.message.contains(&body),
                "the storage refusal carries no source or Memory body byte"
            );
            assert!(
                refusal.details.is_none(),
                "the storage refusal carries no details: {:?}",
                refusal.details
            );
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "an unreadable Memory source must refuse the frame; memory={}",
            frame.m2.len()
        ),
    }
}

/// AC: the Fact shape gate runs before source I/O. A carrier that parses but fails the SPI shape
/// gate names an unreadable disclosed source: the frame must keep the named malformed-anchor
/// refusal, never become the fixed storage error the read would give.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_malformed_fact_anchor_refuses_by_name_before_reading_its_source() {
    let fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    // Warm the projection so only the anchor's own request could read the document; then make the
    // document's bytes unreadable, so an early source read would answer the storage error.
    fixture
        .assemble()
        .await
        .expect("the warm assembly reads the document");
    fixture.corrupt_document_tree(SOURCE);
    // Shape-valid to the loose carrier, invalid to the SPI gate: the digest is upper-case hex.
    let mut malformed = fixture.anchor("note", start, end, &digest);
    malformed["extensions"]["mindcore"]["span_digest"] = json!(digest.to_uppercase());
    fixture.put_fact("spec.fact", malformed).await;
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE")
                    && refusal.message.contains("invalid source anchor")
                    && refusal.message.contains("spec.fact"),
                "the named malformed-anchor refusal: {}",
                refusal.message
            );
            assert_bodyless(&refusal, "malformed-before-io");
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "a malformed Fact anchor must refuse by name; rules={}",
            frame.m1.len()
        ),
    }
}

/// A stored Fact anchor under the legacy `quote_span` nesting that still names its document is
/// proved like the namespace shape and releases, so an upgrade does not refuse a frame whose
/// persisted anchor was already valid.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_legacy_quote_span_fact_anchor_still_verifies() {
    let fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    fixture
        .put_fact(
            "spec.fact",
            fixture.legacy_anchor("note", start, end, &digest),
        )
        .await;
    let (frame, providers) = fixture
        .assemble()
        .await
        .expect("a legacy anchor that names its document assembles");
    assert!(
        frame.m1.iter().any(|rule| rule.entry_id == "spec.fact"),
        "the verified Fact is in the hard part"
    );
    assert_eq!(providers, 0, "the assembly calls no provider");
}

/// A stored Fact anchor under the legacy `quote_span` nesting that names no document is not
/// malformed: the frame refuses it through the existing verification failure, bodylessly.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stored_legacy_fact_anchor_naming_no_document_refuses_by_name() {
    let fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    let mut anchor = fixture.legacy_anchor("note", start, end, &digest);
    anchor["extensions"]["mindcore"]["quote_span"]
        .as_object_mut()
        .expect("the legacy span is an object")
        .remove("document_ref");
    fixture.put_fact("spec.fact", anchor).await;
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "{refusal:?}");
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE")
                    && refusal.message.contains("source verification failed")
                    && refusal.message.contains("spec.fact"),
                "the existing verification failure: {}",
                refusal.message
            );
            assert!(
                !refusal.message.contains("invalid source anchor"),
                "a legacy shape is not malformed: {}",
                refusal.message
            );
            assert_bodyless(&refusal, "legacy-no-document");
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "an unprovable legacy Fact anchor must refuse; rules={}",
            frame.m1.len()
        ),
    }
}

/// AC: hard-rule overflow returns the hard part and its diagnostics even when a soft-only Memory
/// source is unreadable, and a normal budget still answers the fixed bodyless storage error.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hard_rule_overflow_survives_a_soft_memory_source_fault() {
    let fixture = Fixture::open().await;
    // A second disclosed document cited only by a Memory record: a fault on it can never replace
    // the hard part, which reads the first document only.
    publish_document(
        &fixture.connection,
        &fixture.repos,
        &fixture.collection,
        NOTES_SOURCE,
        "docs/notes.only.md",
        NOTES_DOCUMENT,
    )
    .await;
    disclose(&fixture.connection, &fixture.collection, NOTES_SOURCE).await;
    let notes_body = String::from_utf8(NOTES_DOCUMENT.to_vec()).expect("the notes are UTF-8");
    fixture
        .put_memory_record(
            "rec_notes",
            &notes_body,
            fixture.memory_whole_anchor_for(NOTES_SOURCE, NOTES_DOCUMENT),
        )
        .await;
    let (start, end, digest) = fixture.note_handle();
    fixture
        .put_fact("spec.fact", fixture.anchor("note", start, end, &digest))
        .await;
    // Warm both documents so the catch-up leaves the cursor current: the only later reader of the
    // notes bytes is the Memory anchor's own resolution.
    let (warm, providers) = fixture.assemble_observed(Utc::now()).await;
    let warm = warm.expect("the warm assembly reads both documents");
    assert!(Fixture::memory_item(&warm, "rec_notes"));
    assert_eq!(providers, 0, "the warm assembly calls no provider");

    fixture.corrupt_document_tree(NOTES_SOURCE);

    // A budget below the hard part overflows: the hard part and its diagnostics return, and the
    // soft Memory source is never asked, so its fault cannot replace the halt.
    let (overflow, providers) = fixture.assemble_observed_with(Utc::now(), 1).await;
    let overflow = overflow.expect("a soft Memory source fault must not refuse a halted frame");
    assert!(
        overflow.completeness_flags.rule_overflow && overflow.completeness_flags.overflow_halt,
        "the frame halts on the hard-rule overflow"
    );
    assert!(
        overflow.m1.iter().any(|rule| rule.entry_id == "spec.fact"),
        "the halted frame carries the hard part"
    );
    assert!(
        overflow.completeness_flags.overflow_needed_tokens
            > overflow.completeness_flags.overflow_budget,
        "the halted frame carries its budget gap: {:?}",
        overflow.completeness_flags
    );
    assert!(overflow.m2.is_empty(), "a halted frame carries no M2");
    assert_eq!(providers, 0, "the halted frame calls no provider");

    // The control: at a normal budget the same fault is a storage error, bodyless as before.
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::InternalError,
                "a storage fault is not an anchor miss: {}",
                refusal.message
            );
            assert_eq!(
                refusal.message, "knowledge storage is unavailable",
                "the fixed bodyless storage text"
            );
            assert!(
                !refusal.message.contains("MARKER-NOTES-BODY-DO-NOT-LEAK"),
                "the storage refusal carries no source or Memory body byte"
            );
            assert!(refusal.details.is_none(), "{:?}", refusal.details);
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "a normal-budget soft source fault must refuse; memory={}",
            frame.m2.len()
        ),
    }
}

/// AC: a recorded Memory source fault is surfaced even when an earlier anchor of the same record
/// verifies. SPI stops at the first verified anchor, so a fault recorded only against a later
/// anchor would never be asked and the record would release on a partial proof.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_later_faulting_memory_anchor_refuses_despite_an_earlier_verified_one() {
    let fixture = Fixture::open().await;
    publish_document(
        &fixture.connection,
        &fixture.repos,
        &fixture.collection,
        NOTES_SOURCE,
        "docs/notes.only.md",
        NOTES_DOCUMENT,
    )
    .await;
    disclose(&fixture.connection, &fixture.collection, NOTES_SOURCE).await;
    let notes_body = String::from_utf8(NOTES_DOCUMENT.to_vec()).expect("the notes are UTF-8");
    let body = fixture.note_body();
    // Anchor 1 proves the readable source document; anchor 2 cites the soft-only document whose
    // bytes go unreadable. The record's body is the proof-bearing section's bytes, so only the
    // second anchor's answer decides whether the record may release.
    fixture
        .put_memory_record_with_anchors(
            "rec_two",
            &body,
            &[
                (format!("docs/{SOURCE}"), fixture.memory_section_anchor()),
                (
                    format!("docs/{NOTES_SOURCE}"),
                    fixture.memory_whole_anchor_for(NOTES_SOURCE, NOTES_DOCUMENT),
                ),
            ],
        )
        .await;
    let (warm, providers) = fixture.assemble_observed(Utc::now()).await;
    let warm = warm.expect("the warm assembly reads both documents");
    assert!(Fixture::memory_item(&warm, "rec_two"));
    assert_eq!(providers, 0, "the warm assembly calls no provider");

    fixture.corrupt_document_tree(NOTES_SOURCE);
    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::InternalError,
                "a recorded later-anchor fault is a storage error: {}",
                refusal.message
            );
            assert_eq!(
                refusal.message, "knowledge storage is unavailable",
                "the fixed bodyless storage text"
            );
            assert!(
                !refusal.message.contains(&notes_body)
                    && !refusal.message.contains("MARKER-NOTES-BODY-DO-NOT-LEAK"),
                "the refusal carries no source or Memory body byte"
            );
            assert_bodyless(&refusal, "later-anchor-fault");
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(frame) => panic!(
            "a faulting anchor must not be hidden by an earlier verified one; memory={}",
            frame.m2.len()
        ),
    }
}

/// A frame session that makes the Memory source unreadable on its second admission — the release
/// re-admission. The recalled record and its revision are unchanged, so only a re-asked Memory
/// verifier can notice that the bytes are gone.
#[cfg(feature = "serving")]
struct FaultingRelease {
    inner: Arc<dyn mindcore_spi::frame::FrameSession>,
    fault: Box<dyn Fn() + Send + Sync>,
    admissions: AtomicUsize,
}

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSession for FaultingRelease {
    fn principal(&self) -> &Principal {
        self.inner.principal()
    }

    async fn admit(
        &self,
        mind_id: &str,
    ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
        // The first admission resolves against readable bytes; the release re-admission faults.
        if self.admissions.fetch_add(1, Ordering::SeqCst) == 1 {
            (self.fault)();
        }
        self.inner.admit(mind_id).await
    }
}

/// AC: the release fence refuses when the re-admission's Memory source verification faults, even
/// though the release comparison reads only record metadata.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_fault_at_release_refuses_the_frame() {
    let mut fixture = Fixture::open().await;
    let body = String::from_utf8(DOCUMENT.to_vec()).expect("the document is UTF-8");
    fixture
        .put_memory_record("rec_whole", &body, fixture.memory_whole_anchor())
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    // Control: unmodified, the frame assembles and releases the record.
    let control = fixture
        .assemble_with(session.clone())
        .await
        .expect("the unmodified session releases the verified record");
    assert!(Fixture::memory_item(&control, "rec_whole"));

    let repo_path = fixture.repo_path.clone();
    let faulting = Arc::new(FaultingRelease {
        inner: session,
        fault: Box::new(move || corrupt_document_tree_at(&repo_path, SOURCE)),
        admissions: AtomicUsize::new(0),
    });
    match fixture.assemble_with(faulting).await {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::InternalError,
                "the release fault is a storage error: {}",
                refusal.message
            );
            assert_eq!(
                refusal.message, "knowledge storage is unavailable",
                "the fixed bodyless storage text"
            );
            assert_bodyless(&refusal, "release-fault");
        }
        Ok(frame) => panic!(
            "an unreadable source must refuse the release; memory={}",
            frame.m2.len()
        ),
    }
}

/// A Fact verifier that proves nothing: the release re-admission's answer for a Fact the very same
/// admission did resolve, as a source that stopped proving its bytes would give.
#[cfg(feature = "serving")]
struct DeniedFacts;

#[cfg(feature = "serving")]
impl mindcore_spi::frame::FactAnchorVerifier for DeniedFacts {
    fn verify(&self, _: &mindcore_spi::frame::RuleFact) -> Result<bool, SpiError> {
        Ok(false)
    }
}

#[cfg(feature = "serving")]
static DENIED_FACTS: DeniedFacts = DeniedFacts;

/// The release re-admission's snapshot: identical content and rules, but its Fact verifier no
/// longer proves what `read_rules` resolved.
#[cfg(feature = "serving")]
struct UnprovingFacts<'a>(Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>);

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSnapshot for UnprovingFacts<'_> {
    fn content(&self) -> &mindcore_spi::frame::FrameContent {
        self.0.content()
    }

    fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
        Some(&DENIED_FACTS)
    }

    fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
        self.0.memory_anchor_verifier()
    }

    async fn read_rules(&self) -> Result<RuleSet, SpiError> {
        self.0.read_rules().await
    }

    async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
        self.0.document_heads().await
    }

    async fn search(&self, input: &RetrievalInput) -> Result<RetrievalResponse, SpiError> {
        self.0.search(input).await
    }

    async fn recall(
        &self,
        request: &spoke_schemas::MemoryRecallRequest,
        query: Option<&mindcore_spi::VectorQuery>,
    ) -> Result<mindcore_spi::PageVectors, SpiError> {
        self.0.recall(request, query).await
    }

    async fn revalidate_release(&self) -> Result<(), SpiError> {
        self.0.revalidate_release().await
    }

    async fn revalidate_host_selections(
        &self,
        selections: &[mindcore_spi::routing::HostSelection],
    ) -> Result<(), SpiError> {
        self.0.revalidate_host_selections(selections).await
    }
}

/// A frame session whose second admission — the release re-admission — hands back a snapshot whose
/// Fact verifier denies.
#[cfg(feature = "serving")]
struct UnprovingRelease {
    inner: Arc<dyn mindcore_spi::frame::FrameSession>,
    admissions: AtomicUsize,
}

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSession for UnprovingRelease {
    fn principal(&self) -> &Principal {
        self.inner.principal()
    }

    async fn admit(
        &self,
        mind_id: &str,
    ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
        let snapshot = self.inner.admit(mind_id).await?;
        if self.admissions.fetch_add(1, Ordering::SeqCst) == 1 {
            return Ok(Box::new(UnprovingFacts(snapshot)));
        }
        Ok(snapshot)
    }
}

/// AC: a Fact proof valid at assembly but no longer proven at release refuses the frame. Content
/// and the loaded `RuleSet` are identical between the two admissions, so the metadata comparison
/// cannot see it: only re-asking the release admission's Fact verifier can.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fact_proof_lost_at_release_refuses_the_frame() {
    let mut fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    fixture
        .put_fact("spec.fact", fixture.anchor("note", start, end, &digest))
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    // Control: the unmodified admission proves the Fact at assembly and at release.
    let control = fixture
        .assemble_with(session.clone())
        .await
        .expect("the unmodified admission releases the verified Fact");
    assert!(control.m1.iter().any(|rule| rule.entry_id == "spec.fact"));

    let unproving = Arc::new(UnprovingRelease {
        inner: session,
        admissions: AtomicUsize::new(0),
    });
    match fixture.assemble_with(unproving).await {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::RevisionConflict,
                "the lost Fact proof refuses as a moved frame: {}",
                refusal.message
            );
            assert_eq!(refusal.message, "frame snapshot moved; retry assembly");
            assert_bodyless(&refusal, "fact-release-proof");
        }
        Ok(frame) => panic!(
            "a Fact the release admission no longer proves must not be released; rules={}",
            frame.m1.len()
        ),
    }
}

/// AC: a storage fault while the release admission resolves a Fact's source keeps its own fixed
/// bodyless answer, never the moved-frame refusal the new proof check would give.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fact_source_fault_at_release_stays_a_storage_error() {
    let mut fixture = Fixture::open().await;
    let whole = blake3::hash(DOCUMENT).to_hex()[..32].to_owned();
    fixture
        .put_fact(
            "spec.fact",
            fixture.anchor("", 0, DOCUMENT.len() as u64, &whole),
        )
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    let control = fixture
        .assemble_with(session.clone())
        .await
        .expect("the unmodified admission releases the verified Fact");
    assert!(control.m1.iter().any(|rule| rule.entry_id == "spec.fact"));

    let repo_path = fixture.repo_path.clone();
    let faulting = Arc::new(FaultingRelease {
        inner: session,
        fault: Box::new(move || corrupt_document_tree_at(&repo_path, SOURCE)),
        admissions: AtomicUsize::new(0),
    });
    match fixture.assemble_with(faulting).await {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::InternalError,
                "the release fault is a storage error: {}",
                refusal.message
            );
            assert_eq!(
                refusal.message, "knowledge storage is unavailable",
                "the fixed bodyless storage text"
            );
            assert_bodyless(&refusal, "fact-release-fault");
        }
        Ok(frame) => panic!(
            "an unreadable Fact source must refuse the release; rules={}",
            frame.m1.len()
        ),
    }
}

/// AC: a Memory record whose verified proof is lost during the release window — the record body
/// moves off the pinned section's bytes while its id, revision, anchors, document head and read
/// set all stay put — refuses the release. Only a re-asked verifier can see it: the watermark
/// comparison reads id, revision and vectors, so it answers identical. `Ok(false)` / `Ok(None)`
/// used to be discarded and the frame released Memory it could no longer prove.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proof_lost_between_assembly_and_release_refuses_the_frame() {
    let mut fixture = Fixture::open().await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    // Control: the untouched state releases the verified record.
    let control = fixture
        .assemble_with(session.clone())
        .await
        .expect("the untouched session releases the verified record");
    assert!(Fixture::memory_item(&control, "rec_note"));

    // The record body stops matching its pinned section, at the same revision and with the same
    // anchors: the source still reads, so this is not a storage fault, only a proof that is gone.
    // The fault runs from another thread's own runtime, never from inside this test's.
    let connection = fixture.connection.clone();
    let unproven = Arc::new(FaultingRelease {
        inner: session,
        fault: Box::new(move || {
            let connection = connection.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the fault's runtime")
                    .block_on(async move {
                        sqlx::query(
                            "UPDATE memory_records SET content_json = ? \
                             WHERE record_id = 'rec_note'",
                        )
                        .bind(
                            json!({ "text": format!("{MEMORY_MARKER} not the section bytes") })
                                .to_string(),
                        )
                        .execute(&mut *connection.acquire().await.expect("conn"))
                        .await
                        .expect("the record body moves");
                    });
            })
            .join()
            .expect("the fault thread finishes");
        }),
        admissions: AtomicUsize::new(0),
    });
    match fixture.assemble_with(unproven).await {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::RevisionConflict,
                "the lost proof refuses as a moved frame: {}",
                refusal.message
            );
            assert_eq!(refusal.message, "frame snapshot moved; retry assembly");
            assert!(
                !refusal.message.contains(MEMORY_MARKER) && !refusal.message.contains(&body),
                "the refusal carries no Memory body byte"
            );
            assert!(refusal.details.is_none(), "{:?}", refusal.details);
        }
        Ok(frame) => panic!(
            "a record whose proof is lost must not be released; memory={}",
            frame.m2.len()
        ),
    }
}

/// AC: the release proves the exact `(source_id, quote_span, body, revision)` tuple the frame
/// emits. A record replaced by a different record that keeps the same id and revision — and whose
/// new body happens to verify against the same section, so a re-asked record-level check would
/// accept it — must still refuse: the emitted pair's body is no longer what its anchor proves.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_same_revision_body_replacement_refuses_the_emitted_proof() {
    let mut fixture = Fixture::open().await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    let control = fixture
        .assemble_with(session.clone())
        .await
        .expect("the untouched session releases the verified record");
    assert!(Fixture::memory_item(&control, "rec_note"));

    // Replace the record under the same id and revision: a new body with a new, self-consistent
    // anchor that proves against the very same document. The recalled record now carries a valid
    // proof, so only asking about the emitted tuple can refuse the release.
    let replacement_body = String::from_utf8(DOCUMENT.to_vec()).expect("the document is UTF-8");
    let replacement_anchor = fixture.memory_whole_anchor();
    let connection = fixture.connection.clone();
    let replaced = Arc::new(FaultingRelease {
        inner: session,
        fault: Box::new(move || {
            let connection = connection.clone();
            let replacement_body = replacement_body.clone();
            let replacement_anchor = replacement_anchor.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the fault's runtime")
                    .block_on(async move {
                        let provenance = json!({
                            "source_context_ids": [],
                            "anchors": [{
                                "schema_version": 1,
                                "source_id": format!("docs/{SOURCE}"),
                                "extensions": { "mindcore": { "quote_span": replacement_anchor } },
                            }],
                            "captured_by": OWNER,
                            "captured_at": "2020-01-01T00:00:00Z",
                        });
                        sqlx::query(
                            "UPDATE memory_records SET content_json = ?, provenance_json = ? \
                             WHERE record_id = 'rec_note'",
                        )
                        .bind(json!({ "text": replacement_body }).to_string())
                        .bind(provenance.to_string())
                        .execute(&mut *connection.acquire().await.expect("conn"))
                        .await
                        .expect("the record is replaced under the same revision");
                    });
            })
            .join()
            .expect("the fault thread finishes");
        }),
        admissions: AtomicUsize::new(0),
    });
    match fixture.assemble_with(replaced).await {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::RevisionConflict,
                "the replaced proof refuses as a moved frame: {}",
                refusal.message
            );
            assert_eq!(refusal.message, "frame snapshot moved; retry assembly");
            assert!(
                !refusal.message.contains(MEMORY_MARKER) && !refusal.message.contains(&body),
                "the refusal carries no Memory body byte"
            );
            assert!(refusal.details.is_none(), "{:?}", refusal.details);
        }
        Ok(frame) => panic!(
            "an emitted proof the record no longer carries must not be released; memory={}",
            frame.m2.len()
        ),
    }
}

/// A retrieval modifier that drops every Memory item, keeping only Knowledge.
#[cfg(feature = "serving")]
struct DropMemory;

#[cfg(feature = "serving")]
impl mindcore_spi::frame::RetrievalMod for DropMemory {
    fn id(&self) -> &str {
        "drop-memory"
    }

    fn modify(
        &self,
        _: &mindcore_spi::frame::RetrievalModContext<'_>,
        candidates: &[mindcore_spi::frame_binding::FrameItem],
    ) -> Vec<mindcore_spi::frame_binding::FrameItem> {
        candidates
            .iter()
            .filter(|item| !matches!(item, mindcore_spi::frame_binding::FrameItem::Memory { .. }))
            .cloned()
            .collect()
    }
}

/// AC: an item a retrieval modifier removes is not emitted, so its lost proof cannot block the
/// release. The modifier drops the Memory record; its later proof loss is then irrelevant.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_modifier_removed_record_never_blocks_the_release() {
    let mut fixture = Fixture::open().await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    let control = fixture
        .assemble_releasing(session.clone(), Some(&DropMemory), 4000)
        .await
        .expect("a modifier that drops Memory still releases the frame");
    assert!(!Fixture::memory_item(&control, "rec_note"));

    // The record's proof is lost during the release window; nothing changes, because it is not
    // emitted and so never asked.
    let connection = fixture.connection.clone();
    let dropping = Arc::new(FaultingRelease {
        inner: session,
        fault: Box::new(move || {
            let connection = connection.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the fault's runtime")
                    .block_on(async move {
                        sqlx::query(
                            "UPDATE memory_records SET content_json = ? \
                             WHERE record_id = 'rec_note'",
                        )
                        .bind(
                            json!({ "text": format!("{MEMORY_MARKER} not the section bytes") })
                                .to_string(),
                        )
                        .execute(&mut *connection.acquire().await.expect("conn"))
                        .await
                        .expect("the record body moves");
                    });
            })
            .join()
            .expect("the fault thread finishes");
        }),
        admissions: AtomicUsize::new(0),
    });
    let frame = fixture
        .assemble_releasing(dropping, Some(&DropMemory), 4000)
        .await
        .expect("a dropped record's lost proof must not refuse the release");
    assert!(!Fixture::memory_item(&frame, "rec_note"));
}

/// AC: a record the M2 budget truncates is not emitted, so its lost proof cannot block the
/// release. The record is proven at assembly, then the budget drops it from `m2`; only after that
/// does its body move off the pinned section.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_budget_truncated_record_never_blocks_the_release() {
    let mut fixture = Fixture::open().await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;
    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    // The mandatory slots plus this record's own size exceed a small budget, so the record is
    // truncated out of `m2` and named, while the frame still releases.
    let control = fixture
        .assemble_releasing(session.clone(), None, 200)
        .await
        .expect("a truncated Memory record still releases the frame");
    assert!(!Fixture::memory_item(&control, "rec_note"));
    assert!(
        control
            .completeness_flags
            .truncated
            .contains(&"rec_note".to_owned()),
        "the omitted record is named: {:?}",
        control.completeness_flags.truncated
    );

    let connection = fixture.connection.clone();
    let truncating = Arc::new(FaultingRelease {
        inner: session,
        fault: Box::new(move || {
            let connection = connection.clone();
            std::thread::spawn(move || {
                tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the fault's runtime")
                    .block_on(async move {
                        sqlx::query(
                            "UPDATE memory_records SET content_json = ? \
                             WHERE record_id = 'rec_note'",
                        )
                        .bind(
                            json!({ "text": format!("{MEMORY_MARKER} not the section bytes") })
                                .to_string(),
                        )
                        .execute(&mut *connection.acquire().await.expect("conn"))
                        .await
                        .expect("the record body moves");
                    });
            })
            .join()
            .expect("the fault thread finishes");
        }),
        admissions: AtomicUsize::new(0),
    });
    let frame = fixture
        .assemble_releasing(truncating, None, 200)
        .await
        .expect("a truncated record's lost proof must not refuse the release");
    assert!(!Fixture::memory_item(&frame, "rec_note"));
}

/// AC: both production entry paths — the `Mind` facade and the SPOKE frame tool — receive the
/// admission-bound verifiers, so a valid Fact and a full Memory anchor assemble on each. The
/// in-process entries' provider counters are observed at zero; the standalone tool composes its
/// own session with no provider injection seam, so its zero-call claim rests on the shared
/// assembly path rather than on an observed counter.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_production_entry_paths_release_verified_anchors() {
    let fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    fixture
        .put_fact("spec.fact", fixture.anchor("note", start, end, &digest))
        .await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;

    // The typed facade entry, at the same pinned time the JSON entries replay.
    let now = Utc::now();
    let (frame, providers) = fixture
        .assemble_at(now)
        .await
        .expect("the production facade assembles the verified anchors");
    assert!(frame.m1.iter().any(|rule| rule.entry_id == "spec.fact"));
    assert!(Fixture::memory_item(&frame, "rec_note"));
    assert_eq!(providers, 0, "the assembly calls no provider");

    // The JSON facade entry, over the same composition, and the SPOKE tool entry.
    let json_providers = Arc::new(ProviderCounter::default());
    let handle = fixture.handle(now, json_providers.clone()).await;
    let facade = ok(handle.assemble_frame(fixture.arguments(now)).await);
    let tool = ok(fixture.assemble_tool(now).await);
    assert_eq!(
        json_providers.count(),
        0,
        "the JSON entry calls no provider"
    );
    assert_eq!(
        serde_json::to_value(&frame).expect("the typed frame serializes"),
        facade,
        "the facade's JSON entry answers the typed frame"
    );
    assert_eq!(
        facade, tool,
        "the frame tool answers the same verified frame as the facade"
    );
    assert!(
        facade["m1"]
            .as_array()
            .expect("m1 is an array")
            .iter()
            .any(|rule| rule["entry_id"] == "spec.fact"),
        "the facade released the verified Fact"
    );
    assert!(
        facade["m2"]
            .as_array()
            .expect("m2 is an array")
            .iter()
            .any(|item| item["record_id"] == "rec_note"),
        "the facade released the verified Memory record"
    );
}

/// AC: an invalid Fact anchor refuses both production entry paths with the existing named
/// failure, bodylessly and without reaching a provider.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_production_entry_paths_refuse_an_invalid_fact_anchor() {
    let fixture = Fixture::open().await;
    let (start, end, _digest) = fixture.note_handle();
    fixture
        .put_fact(
            "spec.fact",
            fixture.anchor("note", start, end, &"0".repeat(32)),
        )
        .await;

    let (result, providers) = fixture.assemble_observed(Utc::now()).await;
    match result {
        Err(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE")
                    && refusal.message.contains("spec.fact"),
                "the existing named failure: {}",
                refusal.message
            );
            assert_bodyless(&refusal, "facade");
            assert_eq!(providers, 0, "the refusal calls no provider");
        }
        Ok(_) => panic!("an invalid Fact must refuse the facade"),
    }

    let now = Utc::now();
    let json_providers = Arc::new(ProviderCounter::default());
    let handle = fixture.handle(now, json_providers.clone()).await;
    match handle.assemble_frame(fixture.arguments(now)).await {
        SpokeResult::Reject(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "facade-json");
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE"),
                "facade-json: the existing named failure: {}",
                refusal.message
            );
            assert_bodyless(&refusal, "facade-json");
            assert_eq!(json_providers.count(), 0, "the refusal calls no provider");
        }
        SpokeResult::Ok(_) => panic!("facade-json: an invalid Fact must refuse the frame"),
    }

    // The standalone tool composes its own `FrameComposition` with no provider injection seam, so
    // its provider count cannot be observed here. It is asserted only for the same named refusal;
    // the zero-provider claim for this case rests on the two in-process entries above.
    match fixture.assemble_tool(now).await {
        SpokeResult::Reject(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput, "tool");
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE"),
                "tool: the existing named failure: {}",
                refusal.message
            );
            assert_bodyless(&refusal, "tool");
        }
        SpokeResult::Ok(_) => panic!("tool: an invalid Fact must refuse the frame"),
    }
}

/// AC: invalid and legacy Memory anchors release no unverified content on either production entry
/// path and are named in `unanchored`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn both_production_entry_paths_release_no_unverified_memory() {
    let fixture = Fixture::open().await;
    let body = fixture.note_body();
    let (start, end, _digest) = fixture.note_handle();
    let mut bad_digest = fixture.memory_section_anchor();
    bad_digest["span_digest"] = json!("0".repeat(32));
    fixture
        .put_memory_record("rec_legacy", &body, json!({ "start": start, "end": end }))
        .await;
    fixture
        .put_memory_record("rec_bad", &body, bad_digest)
        .await;

    let (frame, providers) = fixture
        .assemble()
        .await
        .expect("an unprovable Memory anchor excludes, it does not refuse");
    for record_id in ["rec_legacy", "rec_bad"] {
        assert!(
            !Fixture::memory_item(&frame, record_id),
            "{record_id}: unverified Memory must not enter the typed frame"
        );
        assert!(
            frame
                .completeness_flags
                .unanchored
                .contains(&record_id.to_owned()),
            "{record_id}: the excluded record is named"
        );
    }
    assert_eq!(providers, 0, "the assembly calls no provider");

    let now = Utc::now();
    let json_providers = Arc::new(ProviderCounter::default());
    let handle = fixture.handle(now, json_providers.clone()).await;
    let facade = ok(handle.assemble_frame(fixture.arguments(now)).await);
    let tool = ok(fixture.assemble_tool(now).await);
    assert_eq!(
        json_providers.count(),
        0,
        "the JSON entry calls no provider"
    );
    assert_eq!(facade, tool, "both entry paths release the same frame");
    for (path, output) in [("facade-json", &facade), ("tool", &tool)] {
        let m2 = output["m2"].as_array().expect("m2 is an array");
        for record_id in ["rec_legacy", "rec_bad"] {
            assert!(
                m2.iter()
                    .all(|item| item["record_id"].as_str() != Some(record_id)),
                "{path}: {record_id} must not enter the parsed m2"
            );
        }
        let unanchored: Vec<&str> = output["completeness_flags"]["unanchored"]
            .as_array()
            .expect("unanchored is an array")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        for record_id in ["rec_legacy", "rec_bad"] {
            assert!(
                unanchored.contains(&record_id),
                "{path}: {record_id} is named in unanchored: {unanchored:?}"
            );
        }
    }
}

/// A frame session whose admitted snapshot publishes a new version of the source document on the
/// release window's last read: every anchor has resolved against the admitted version and the
/// content comparison has run, so only the served read set can still stop the frame.
#[cfg(feature = "serving")]
struct MovingSource {
    inner: Arc<dyn mindcore_spi::frame::FrameSession>,
    repositories: Arc<mindcore_runtime::spoke::entry::TenantRepos>,
    connection: ConnectionHandle,
    collection: String,
    admissions: AtomicUsize,
}

#[cfg(feature = "serving")]
impl MovingSource {
    fn new(
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        repositories: Arc<mindcore_runtime::spoke::entry::TenantRepos>,
        connection: ConnectionHandle,
        collection: &str,
    ) -> Self {
        Self {
            inner,
            repositories,
            connection,
            collection: collection.to_owned(),
            admissions: AtomicUsize::new(0),
        }
    }
}

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSession for MovingSource {
    fn principal(&self) -> &Principal {
        self.inner.principal()
    }

    async fn admit(
        &self,
        mind_id: &str,
    ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
        let snapshot = self.inner.admit(mind_id).await?;
        if self.admissions.fetch_add(1, Ordering::SeqCst) == 1 {
            return Ok(Box::new(MovingSourceSnapshot {
                inner: snapshot,
                repositories: &self.repositories,
                connection: &self.connection,
                collection: &self.collection,
            }));
        }
        Ok(snapshot)
    }
}

#[cfg(feature = "serving")]
struct MovingSourceSnapshot<'a> {
    inner: Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>,
    repositories: &'a Arc<mindcore_runtime::spoke::entry::TenantRepos>,
    connection: &'a ConnectionHandle,
    collection: &'a str,
}

#[cfg(feature = "serving")]
#[async_trait]
impl mindcore_spi::frame::FrameSnapshot for MovingSourceSnapshot<'_> {
    fn content(&self) -> &mindcore_spi::frame::FrameContent {
        self.inner.content()
    }

    fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
        self.inner.fact_anchor_verifier()
    }

    fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
        self.inner.memory_anchor_verifier()
    }

    async fn read_rules(&self) -> Result<RuleSet, SpiError> {
        self.inner.read_rules().await
    }

    async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
        self.inner.document_heads().await
    }

    async fn search(&self, input: &RetrievalInput) -> Result<RetrievalResponse, SpiError> {
        self.inner.search(input).await
    }

    async fn recall(
        &self,
        request: &spoke_schemas::MemoryRecallRequest,
        query: Option<&mindcore_spi::VectorQuery>,
    ) -> Result<mindcore_spi::PageVectors, SpiError> {
        self.inner.recall(request, query).await
    }

    async fn revalidate_release(&self) -> Result<(), SpiError> {
        // The release checkpoint's own first read is the live admitted read set: publish and
        // project a new source version here, so only that re-derivation can see the movement.
        self.move_source().await?;
        self.inner.revalidate_release().await
    }

    async fn revalidate_host_selections(
        &self,
        selections: &[mindcore_spi::routing::HostSelection],
    ) -> Result<(), SpiError> {
        self.inner.revalidate_host_selections(selections).await
    }
}

#[cfg(feature = "serving")]
impl MovingSourceSnapshot<'_> {
    /// Publish a new version of the source document and project it into the live read set.
    async fn move_source(&self) -> Result<(), SpiError> {
        let documents = match self.repositories.for_tenant(TENANT).await {
            SpokeResult::Ok(documents) => documents,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        let document = DocumentRef {
            collection: self.collection.to_owned(),
            entry_id: SOURCE.into(),
        };
        let attempt = documents
            .begin_attempt()
            .await
            .map_err(|_| SpiError::InvalidInput("the source attempt is unavailable".into()))?;
        let staged = documents
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.rules.md",
                bytes: MOVED_DOCUMENT,
                expected_base: Some(1),
                attempt: &attempt,
            })
            .await
            .map_err(|_| SpiError::InvalidInput("the source revision is unavailable".into()))?;
        documents
            .publish(&attempt, &staged)
            .await
            .map_err(|_| SpiError::InvalidInput("the source head is unavailable".into()))?;
        match mindcore_runtime::spoke::entry::rebuild::rebuild(self.connection, documents.as_ref())
            .await
        {
            SpokeResult::Ok(_) => Ok(()),
            SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
        }
    }
}

/// AC: source movement between admission and release still refuses through the existing release
/// checkpoint. The source document gains a new version after the Fact and Memory anchors verified
/// against version 1, so the admitted read set no longer matches the live one.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn source_movement_between_admission_and_release_still_refuses() {
    let mut fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    fixture
        .put_fact("spec.fact", fixture.anchor("note", start, end, &digest))
        .await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;

    // The serving side takes the fixture's store, so the facade handle the post-movement check
    // reads is opened first and reused.
    let providers = Arc::new(ProviderCounter::default());
    let handle = fixture.handle(Utc::now(), providers.clone()).await;

    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(Utc::now())),
        )
        .await);
    // Control: the unmodified production admission releases both anchored items.
    let admitted = fixture
        .assemble_with(session.clone())
        .await
        .expect("the unmodified admission releases the verified anchors");
    assert!(admitted.m1.iter().any(|rule| rule.entry_id == "spec.fact"));
    assert!(Fixture::memory_item(&admitted, "rec_note"));

    let moving = Arc::new(MovingSource::new(
        session,
        fixture.repos.clone(),
        fixture.connection.clone(),
        &fixture.collection,
    ));
    // This path drives `SpiMindWorkflows` over the session directly, so it has no provider port
    // to observe; the facade's own counters are observed in the cases above.
    match fixture.assemble_with(moving).await {
        Err(refusal) => {
            assert_eq!(
                refusal.code,
                SpokeRejectCode::RevisionConflict,
                "the moved read set refuses: {}",
                refusal.message
            );
            assert_eq!(refusal.message, "frame snapshot moved; retry assembly");
            assert!(
                refusal.details.is_none(),
                "the moved-frame refusal carries no details: {:?}",
                refusal.details
            );
        }
        Ok(frame) => panic!(
            "a source that moved between admission and release must refuse; rules={} memory={}",
            frame.m1.len(),
            frame.m2.len()
        ),
    }
    // The moved version really is the live head: the next assembly resolves anchors against it.
    let after = fixture.assemble_over(&handle, Utc::now(), 4000).await;
    match after {
        Err(refusal) => {
            assert_eq!(refusal.code, SpokeRejectCode::InvalidInput);
            assert!(
                refusal.message.contains("UNANCHORED_HARD_RULE"),
                "the anchor now names the previous version: {}",
                refusal.message
            );
            assert_eq!(
                providers.count(),
                0,
                "the post-movement refusal calls no provider"
            );
        }
        Ok(frame) => panic!(
            "a moved source must not verify the version-1 anchor; rules={}",
            frame.m1.len()
        ),
    }
}

/// AC: anchor admission reads the frame's trusted clock. A finite grant that is live at the host
/// instant but already expired at the wall clock still verifies section- and whole-document Fact
/// and Memory anchors, because every authorization decision of the frame is taken at that instant.
/// The facade's `Mind::open` re-reads the grant at the wall clock, so this case drives the
/// production frame session, which is the composition the facade hands its snapshots to.
#[cfg(feature = "serving")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_finite_grant_live_at_host_time_verifies_both_anchor_forms() {
    use chrono::Duration;

    let mut fixture = Fixture::open().await;
    let (start, end, digest) = fixture.note_handle();
    let whole_digest = blake3::hash(DOCUMENT).to_hex()[..32].to_owned();
    fixture
        .put_fact("spec.fact", fixture.anchor("note", start, end, &digest))
        .await;
    fixture
        .put_fact(
            "spec.whole",
            fixture.anchor("", 0, DOCUMENT.len() as u64, &whole_digest),
        )
        .await;
    let body = fixture.note_body();
    fixture
        .put_memory_record("rec_note", &body, fixture.memory_section_anchor())
        .await;
    let whole = String::from_utf8(DOCUMENT.to_vec()).expect("the document is UTF-8");
    fixture
        .put_memory_record("rec_whole", &whole, fixture.memory_whole_anchor())
        .await;

    let host_now = Utc::now() - Duration::hours(24);
    let expires_at = host_now + Duration::hours(1);
    assert!(
        expires_at < Utc::now(),
        "the fixture's grant is expired at the wall clock"
    );
    sqlx::query("UPDATE memory_grants SET expires_at = ? WHERE space_id = ?")
        .bind(expires_at.to_rfc3339())
        .bind(MIND)
        .execute(&mut *fixture.connection.acquire().await.expect("conn"))
        .await
        .expect("the finite grant window");

    let session = ok(fixture
        .serve()
        .await
        .frame_session_for_authenticated_principal_with_clock(
            principal(),
            Arc::new(FixedClock(host_now)),
        )
        .await);
    let frame = fixture
        .assemble_with(session)
        .await
        .expect("the grant is live at the frame's trusted clock");
    assert!(
        frame.m1.iter().any(|rule| rule.entry_id == "spec.fact"),
        "the section-backed Fact verifies at the host instant"
    );
    assert!(
        frame.m1.iter().any(|rule| rule.entry_id == "spec.whole"),
        "the whole-document Fact verifies at the host instant"
    );
    assert!(
        Fixture::memory_item(&frame, "rec_note"),
        "the section-backed Memory anchor verifies at the host instant"
    );
    assert!(
        Fixture::memory_item(&frame, "rec_whole"),
        "the whole-document Memory anchor verifies at the host instant"
    );
}

// Q01-AC44: one host authority per authenticated handle. A store and a cache composed separately
// never build one, and a handle that already holds an authenticated frame/port refuses an override
// that would mix a second composition into it.

/// A composition that is not the runtime-free default: a distinct timer and an inline worker.
fn custom_services() -> mindcore_spi::HostServices {
    struct CustomTimer;
    impl mindcore_spi::Timer for CustomTimer {
        fn sleep(&self, _duration: std::time::Duration) -> mindcore_spi::DeadlineTimer {
            mindcore_spi::DeadlineTimer::new(Box::pin(std::future::pending()))
        }
    }
    struct InlineWorker;
    impl mindcore_spi::Blocking for InlineWorker {
        fn call(
            &self,
            job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
        ) -> mindcore_spi::BlockingOutcome<Box<dyn std::any::Any + Send>> {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                .map_err(mindcore_spi::BlockingJoin::new);
            mindcore_spi::BlockingOutcome::new(Box::pin(std::future::ready(outcome)))
        }
    }
    mindcore_spi::HostServices::new(Arc::new(CustomTimer), Arc::new(InlineWorker))
}

#[tokio::test]
async fn an_authenticated_open_refuses_two_host_compositions() {
    let fixture = Fixture::open().await;
    let authorities = Arc::clone(fixture.repos.authorities());
    let mixed = Arc::new(
        mindcore_runtime::spoke::entry::TenantRepos::new(authorities)
            .with_host_services(custom_services()),
    );
    let refused = Mind::open_authenticated(fixture.store(), principal(), MIND, &mixed).await;
    match refused {
        SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InternalError,
            message,
            ..
        }) => assert_eq!(
            message, "the assembly cannot serve two host compositions",
            "the refusal names the composition contract"
        ),
        SpokeResult::Reject(other) => panic!("unexpected refusal: {other:?}"),
        SpokeResult::Ok(_) => panic!("a mixed composition must never build a handle"),
    }
}
