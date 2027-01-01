//! The served layered read's production boundary: the admitted candidate set before retrieval,
//! ranking and limiting inside it, shared-container reads, per-version disclosure, the release
//! revalidation, pinned hydration and determinism (`knowledge-layered-read-contract.md`,
//! `shared-knowledge-read-authority.md`).
//!
//! The fixture drives the production `MindKnowledgePort` over a real tenant authority database and
//! a real bare document repository: documents are published through the store, then projected
//! through the tenant walk, and every read goes through the port's own `layered_read` entry — the
//! same one a served face would install.

use std::sync::Arc;

use chrono::Utc;
use mindcore_sqlite::ConnectionHandle;
use serde_json::{json, Value};
use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::knowledge::CanonicalCompiler;
use mindcore_runtime::spoke::entry::catchup::{catch_up_collection, CatchUpOutcome};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{
    ContainerCursor, ContainerView, MindKnowledgePort, NodeKind, OutlineView, OversizedEntry,
    ProjectionReadBinding, ServedLayeredRead, SqliteReadAdmission, B_L1,
};
use mindcore_spi::knowledge::{
    AdmittedReadBinding, Compiler, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError,
    SectionHandle, StageRequest,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{bind_caller, MindStore, RoutedKnowledgeStore, TenantAuthorities, TenantDb};
use spoke_operations::{ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::KnowledgeEntry;
use spoke_schemas::Scope;

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const SECOND_MIND: &str = "spc_ash";
const THIRD_MIND: &str = "spc_hollow";
const OWNER: &str = "p_wren";
const READER: &str = "p_reader";
const STRANGER: &str = "p_stranger";
const SHARED: &str = "shared:design";
const PROBE_ROOT: &str = "MINDCORE_LAYERED_READ_PROBE_ROOT";
const PROBE_COLLECTION: &str = "MINDCORE_LAYERED_READ_PROBE_COLLECTION";
const PROBE_MIND: &str = "MINDCORE_LAYERED_READ_PROBE_MIND";
const PROBE_PRINCIPAL: &str = "MINDCORE_LAYERED_READ_PROBE_PRINCIPAL";
const SESSION: &str = "1733020800000000000-1";

/// One canonical document whose `marker` revision carries distinct bytes and distinct index
/// terms, so a row from the wrong version is visible in a value and not only in a count.
fn bytes(entry_id: &str, marker: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: docs/{entry_id}.md\nsummary: the {marker} revision\n---\n\n\
         # {entry_id}\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
    )
    .into_bytes()
}

/// The fixture: one tenant authority, one bare repository and the Minds a test registers.
struct Harness {
    _dir: TempDir,
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
    authority: Arc<TenantDb>,
    connection: ConnectionHandle,
    store: Arc<GitDocumentStore>,
}

impl Harness {
    async fn open(minds: &[&str]) -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let authority = expect_ok(authorities.for_tenant(TENANT).await, "the tenant");
        let store = expect_ok(
            TenantRepos::new(Arc::clone(&authorities))
                .for_tenant(TENANT)
                .await,
            "the tenant's repository",
        );
        let mind_store = MindStore::from_tenant(
            &authority,
            mindcore_runtime::HostServices::single_threaded(),
        );
        for mind in minds {
            let mut lease = mind_store
                .connection()
                .acquire()
                .await
                .expect("the tenant's connection");
            let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
            expect_ok(
                mindcore_sqlite::minds::create(
                    &mut tx,
                    &CreateMind {
                        mind_id: Some(MindId::new(*mind)),
                        display_name: None,
                        owner: CallerId::new(OWNER),
                    },
                )
                .await,
                "the Mind registry row",
            );
            tx.commit().await.expect("commit the Mind");
            drop(lease);
        }
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        Self {
            _dir: dir,
            authorities,
            repos,
            connection: mind_store.connection(),
            store,
            authority,
        }
    }

    fn port(&self) -> MindKnowledgePort {
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.authorities)));
        MindKnowledgePort::new(
            Arc::clone(&self.authorities),
            Arc::clone(&self.repos),
            routed.clone(),
            routed,
        )
    }

    async fn grant(&self, space: &str, principal: &str, capabilities: &[&str]) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{space}_{principal}"))
        .bind(space)
        .bind(principal)
        .bind(serde_json::to_string(capabilities).expect("capabilities"))
        .bind("2026-12-03T00:00:00.000Z")
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("seed the grant");
    }

    async fn share(&self, collection: &str, space: &str) {
        sqlx::query("INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)")
            .bind(collection)
            .bind(space)
            .execute(
                &mut *self
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("seed the shared read row");
    }

    /// Publish `versions` ascending revisions of one document through the store, with the plain
    /// disclosure record a visible document carries.
    async fn publish(&self, collection: &str, entry_id: &str, versions: &[&str]) {
        self.publish_head(collection, entry_id, versions).await;
        self.seed_entry(collection, entry_id, None, None).await;
    }

    /// Publish the document head only: a projected document with no disclosure record, which the
    /// read treats as absent.
    async fn publish_rowless(&self, collection: &str, entry_id: &str, versions: &[&str]) {
        self.publish_head(collection, entry_id, versions).await;
    }

    /// One live entry row for a document: its disclosure record. `disclosure`/`owner` are
    /// `None` for the ordinary shared declaration.
    async fn seed_entry(
        &self,
        collection: &str,
        entry_id: &str,
        disclosure: Option<&str>,
        owner: Option<&str>,
    ) {
        use spoke_schemas::knowledge_entry::{KnowledgeEntryDisclosure, KnowledgeEntryOwner};
        use std::str::FromStr;

        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: spoke_schemas::knowledge_entry::KnowledgeEntryBody::default(),
            canonical_name: spoke_schemas::knowledge_entry::KnowledgeEntryCanonicalName::try_from(
                entry_id.to_owned(),
            )
            .expect("a non-empty canonical name"),
            created_at: None,
            disclosure: disclosure
                .map(|value| KnowledgeEntryDisclosure::from_str(value).expect("a disclosure")),
            entry_id: entry_id.to_owned(),
            entry_type: "spec".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: owner.map(|value| KnowledgeEntryOwner::try_from(value).expect("an owner")),
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("non-zero schema"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the entry row");
        expect_ok(
            mindcore_sqlite::write_entry(&mut tx, collection, entry, None).await,
            "the document's disclosure record",
        );
        tx.commit().await.expect("commit the entry row");
    }

    /// Publish one document whose metadata declares `kind` and `tags`, plus its disclosure row.
    async fn publish_tagged(
        &self,
        collection: &str,
        entry_id: &str,
        marker: &str,
        kind: &str,
        tags: &[&str],
    ) {
        let body = format!(
            "---\ncanonical_path: docs/{entry_id}.md\nsummary: the {marker} revision\n\
             kind: {kind}\ntags: {}\n---\n\n# {entry_id}\n\n## rule {{#rule kind=policy}}\n\n\
             keep {marker} days.\n",
            tags.join(", ")
        );
        self.publish_body(collection, entry_id, body.as_bytes())
            .await;
    }

    /// Publish one document's head from explicit bytes, with the plain disclosure record.
    async fn publish_body(&self, collection: &str, entry_id: &str, body: &[u8]) {
        let document = DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = self.store.begin_attempt().await.expect("an attempt");
        let staged = self
            .store
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}.md"),
                bytes: body,
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged document");
        self.store
            .publish(&attempt, &staged)
            .await
            .expect("a published head");
        self.seed_entry(collection, entry_id, None, None).await;
    }

    /// Publish `versions` ascending revisions of one document's head through the store.
    async fn publish_head(&self, collection: &str, entry_id: &str, versions: &[&str]) {
        let document = DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = self.store.begin_attempt().await.expect("an attempt");
        for (index, marker) in versions.iter().enumerate() {
            let staged = self
                .store
                .stage(StageRequest {
                    document: &document,
                    path: &format!("docs/{entry_id}.md"),
                    bytes: &bytes(entry_id, marker),
                    expected_base: (index > 0).then_some(index as u64),
                    attempt: &attempt,
                })
                .await
                .expect("a staged candidate");
            self.store
                .publish(&attempt, &staged)
                .await
                .expect("a published head");
        }
    }

    /// Publish one update at an explicit base: the head advances without touching the disclosure
    /// row, which is what a resumable pinned outline must survive.
    async fn publish_update(&self, collection: &str, entry_id: &str, base: u64, marker: &str) {
        let bytes = bytes(entry_id, marker);
        self.publish_update_bytes(collection, entry_id, base, &bytes)
            .await;
    }

    /// Publish explicit bytes at an explicit base, so a test can change the next head's metadata.
    async fn publish_update_bytes(
        &self,
        collection: &str,
        entry_id: &str,
        base: u64,
        bytes: &[u8],
    ) {
        let document = DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = self.store.begin_attempt().await.expect("an attempt");
        let staged = self
            .store
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}.md"),
                bytes,
                expected_base: Some(base),
                attempt: &attempt,
            })
            .await
            .expect("a staged update");
        self.store
            .publish(&attempt, &staged)
            .await
            .expect("a published update");
    }

    async fn project(&self, collection: &str) {
        expect_ok(
            catch_up_collection(&self.connection, self.store.as_ref(), collection).await,
            "the projection walk",
        );
        let connection = self.connection.clone();
        expect_ok(
            mindcore_runtime::spoke::entry::evidence::refresh(
                &self.connection,
                self.store.as_ref(),
                &[],
                |document, version| {
                    let connection = connection.clone();
                    let document = document.clone();
                    async move {
                        mindcore_runtime::spoke::entry::evidence::projected_shape(
                            &connection,
                            &document,
                            version,
                        )
                        .await
                    }
                },
            )
            .await,
            "the derived refresh",
        );
    }

    /// Write `entry_id`'s own entry row with `owner-private` disclosure, the way the write gate
    /// stores a private document. The projection head is separate: a document is not a row.
    async fn private_entry(&self, entry_id: &str, owner: &str) {
        use spoke_schemas::knowledge_entry::{KnowledgeEntryDisclosure, KnowledgeEntryOwner};
        use std::str::FromStr;

        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: spoke_schemas::knowledge_entry::KnowledgeEntryBody::default(),
            canonical_name: spoke_schemas::knowledge_entry::KnowledgeEntryCanonicalName::try_from(
                entry_id.to_owned(),
            )
            .expect("a non-empty canonical name"),
            created_at: None,
            disclosure: Some(
                KnowledgeEntryDisclosure::from_str("owner-private").expect("a disclosure"),
            ),
            entry_id: entry_id.to_owned(),
            entry_type: "spec".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: Some(KnowledgeEntryOwner::try_from(owner).expect("a non-empty owner")),
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("non-zero schema"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the entry row");
        expect_ok(
            mindcore_sqlite::write_entry(&mut tx, SHARED, entry, Some(1)).await,
            "the document's own entry row",
        );
        tx.commit().await.expect("commit the entry row");
    }

    /// The authority the assertions read raw rows through.
    fn authority(&self) -> &TenantDb {
        &self.authority
    }
}

fn collection_of(mind: &str) -> String {
    knowledge_collection_of(&MindId::new(mind))
}

fn bound_scope(principal: &str, mind: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": mind })).expect("scope JSON matches the schema");
    bind_caller(&mut scope, principal, TENANT, SESSION);
    scope
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn expect_read_ok<T>(result: Result<T, KnowledgeError>, context: &str) -> T {
    match result {
        Ok(value) => value,
        Err(error) => panic!("{context}: {error:?}"),
    }
}

fn expect_refused(result: SpokeResult<ServedLayeredRead>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Ok(_) => panic!("{context}: the read was assembled"),
        SpokeResult::Reject(reject) => reject,
    }
}

fn assert_fixed_refusal(reject: &SpokeReject, context: &str) {
    assert_eq!(
        reject.code,
        SpokeRejectCode::NotAuthorized,
        "{context}: refused on the fixed answer"
    );
    assert_eq!(
        reject.message, "knowledge scope not authorized",
        "{context}: Connect's own admission-deny message"
    );
    assert!(reject.details.is_none(), "{context}: no details");
}

fn hit_addresses(hits: &[mindcore_spi::knowledge::SearchHit]) -> Vec<String> {
    hits.iter()
        .map(|hit| {
            format!(
                "{}/{}#{}",
                hit.handle.document.collection, hit.handle.document.entry_id, hit.handle.section
            )
        })
        .collect()
}

/// The section handle a caller would hold from a prior outline: compiled from the published bytes
/// that version carries, so the fixture never invents a span the document does not have.
fn handle_of(collection: &str, entry_id: &str, version: u64, marker: &str) -> SectionHandle {
    let compilation = CanonicalCompiler
        .compile(&bytes(entry_id, marker))
        .expect("the fixture document compiles");
    let section = compilation
        .sections
        .iter()
        .find(|section| section.id == "rule")
        .expect("the fixture's rule section");
    SectionHandle {
        document: DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        },
        version,
        section: section.id.clone(),
        span: section.span.clone(),
        span_digest: section.span_digest.clone(),
    }
}

/// Round 2, finding 1: a projected document with no disclosure record proves nothing and is
/// absent-like — it does not rank, take a limit slot, or hydrate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_document_without_a_disclosure_record_is_absent() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.visible", &["alpha"])
        .await;
    harness
        .publish_rowless(&collection_of(MIND), "spec.a_rowless", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    let scope = served.scope(&collection_of(MIND));
    let hits = expect_read_ok(
        served.reader().search(Some(&scope), "keep", 10).await,
        "the admitted search",
    );
    assert_eq!(
        hit_addresses(&hits),
        vec![format!("{}/spec.visible#rule", collection_of(MIND))],
        "a rowless document is absent from ranking"
    );
    let first = expect_read_ok(
        served.reader().search(Some(&scope), "keep", 1).await,
        "the admitted search under limit one",
    );
    assert_eq!(
        hit_addresses(&first),
        vec![format!("{}/spec.visible#rule", collection_of(MIND))],
        "a rowless document that would sort first takes no limit slot"
    );
    let rowless = handle_of(&collection_of(MIND), "spec.a_rowless", 1, "alpha");
    match served.reader().hydrate(Some(&scope), &rowless).await {
        Err(KnowledgeError::NotFound(label)) => assert_eq!(
            label,
            format!("{}/spec.a_rowless", collection_of(MIND)),
            "the refusal names only the address the caller supplied"
        ),
        other => panic!("a rowless document must not hydrate: {other:?}"),
    }
}

/// AC: a caller without `knowledge_read` reaches neither `search` nor `hydrate` — and a grant in
/// one Mind's space is no grant in another's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_without_knowledge_read_reaches_neither_search_nor_hydrate() {
    let harness = Harness::open(&[MIND, SECOND_MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, STRANGER, &["recall"]).await;
    let port = harness.port();

    let refused = expect_refused(
        port.layered_read(&bound_scope(STRANGER, MIND)).await,
        "a caller without knowledge_read",
    );
    assert_fixed_refusal(&refused, "the served face's own guard");

    // The same boundary, assembled directly, still refuses before either provider read: the
    // admission wrapper is what a face would call, so the proof does not rest on the port alone.
    let admission = SqliteReadAdmission::new(harness.connection.clone(), STRANGER);
    let binding = ProjectionReadBinding::new(
        harness.connection.clone(),
        harness.store.clone() as Arc<dyn DocumentStore>,
    );
    let reader = AdmittedReadBinding {
        binding: &binding,
        admission: &admission,
    };
    let scope = mindcore_spi::knowledge::ReadScope {
        mind: MIND.to_owned(),
        collection: collection_of(MIND),
    };
    let handle = handle_of(&collection_of(MIND), "spec.rules", 1, "alpha");
    for (result, context) in [
        (
            reader.search(Some(&scope), "keep", 10).await.err(),
            "search",
        ),
        (reader.hydrate(Some(&scope), &handle).await.err(), "hydrate"),
    ] {
        match result {
            Some(KnowledgeError::CapabilityUnavailable(capability)) => {
                assert_eq!(
                    capability, "knowledge_read",
                    "{context}: names the capability"
                )
            }
            other => panic!("{context}: expected the capability refusal, got {other:?}"),
        }
    }

    // A `knowledge_read` grant in another Mind's space is not this Mind's authority.
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_elsewhere', ?, NULL, ?, '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(SECOND_MIND)
    .bind(READER)
    .bind("2026-12-03T00:00:00.000Z")
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("seed the other space's grant");
    let refused = expect_refused(
        port.layered_read(&bound_scope(READER, MIND)).await,
        "a grant in another space",
    );
    assert_fixed_refusal(&refused, "no scope is inferred from the grant");
}

/// The release primitive re-runs the admission evaluation: a revocation that lands after a read
/// refuses the version set the boundary would try to release. (The frame assembly does not call it
/// yet — that integration is the wp2 release blocker, reported, not faked.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_release_primitive_refuses_a_revocation_that_landed_after_the_read() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    let scope = served.scope(&collection_of(MIND));
    let hits = expect_read_ok(
        served.reader().search(Some(&scope), "keep", 10).await,
        "the admitted search",
    );
    assert_eq!(hit_addresses(&hits).len(), 1, "the frame carries one hit");
    let frame: Vec<DocumentVersion> = hits
        .iter()
        .map(|hit| DocumentVersion {
            document: hit.handle.document.clone(),
            version: hit.handle.version,
        })
        .collect();
    expect_read_ok(
        served.release(&frame).await,
        "the release before any change",
    );

    sqlx::query("UPDATE memory_grants SET revoked_at = ? WHERE principal_id = ? AND space_id = ?")
        .bind("2026-12-03T12:00:00.000Z")
        .bind(READER)
        .bind(MIND)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("revoke the grant");

    match served.release(&frame).await {
        Err(KnowledgeError::CapabilityUnavailable("knowledge_read")) => {}
        other => panic!("the revocation must stop the frame: {other:?}"),
    }
}

/// A trusted clock that is one second later on every read, counted from a fixed instant: an
/// admission that sampled it once would keep authorizing at the instant of its first operation.
/// Both instants come from the caller, never from the wall clock, so the case cannot race it.
struct AdvancingClock {
    base: chrono::DateTime<Utc>,
    step: std::sync::atomic::AtomicI64,
}

impl mindcore_spi::frame::FrameClock for AdvancingClock {
    fn now(&self) -> chrono::DateTime<Utc> {
        let step = self.step.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.base + chrono::Duration::seconds(step)
    }
}

/// A trusted clock pinned to one instant.
struct PinnedClock(chrono::DateTime<Utc>);

impl mindcore_spi::frame::FrameClock for PinnedClock {
    fn now(&self) -> chrono::DateTime<Utc> {
        self.0
    }
}

/// AC: every source authorization samples the trusted clock afresh, so a grant that expires
/// mid-frame is honoured at each read instead of being carried by one stale instant. Two admitted
/// sources are hydrated through one admission: with a pinned clock both are live and both read;
/// with a clock that advances per read the first is live and still reads, and the second sees the
/// expiry and is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_trusted_clock_is_read_per_authorization_not_once_per_admission() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness.publish(&collection, "spec.rules", &["alpha"]).await;
    harness.publish(&collection, "spec.notes", &["alpha"]).await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    // Every instant below is derived from this fixed base, so no wall-clock sample can move the
    // grant's window: the first read is at `base`, the second at `expires_at`, which is expired.
    let base = chrono::DateTime::parse_from_rfc3339("2030-01-01T00:00:00Z")
        .expect("a fixed base instant")
        .with_timezone(&Utc);
    let expires_at = base + chrono::Duration::seconds(1);
    sqlx::query("UPDATE memory_grants SET expires_at = ? WHERE principal_id = ? AND space_id = ?")
        .bind(expires_at.to_rfc3339())
        .bind(READER)
        .bind(MIND)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the finite grant window");

    let binding = ProjectionReadBinding::new(
        harness.connection.clone(),
        harness.store.clone() as Arc<dyn DocumentStore>,
    );
    let scope = mindcore_spi::knowledge::ReadScope {
        mind: MIND.to_owned(),
        collection: collection.clone(),
    };
    let rules = handle_of(&collection, "spec.rules", 1, "alpha");
    let notes = handle_of(&collection, "spec.notes", 1, "alpha");

    // Control: pinned at the base, one instant admits both reads.
    let pinned = SqliteReadAdmission::new(harness.connection.clone(), READER)
        .with_clock(Arc::new(PinnedClock(base)));
    let pinned_reader = AdmittedReadBinding {
        binding: &binding,
        admission: &pinned,
    };
    expect_read_ok(
        pinned_reader.hydrate(Some(&scope), &rules).await,
        "the pinned live instant admits the first source",
    );
    expect_read_ok(
        pinned_reader.hydrate(Some(&scope), &notes).await,
        "the pinned live instant admits the second source",
    );

    // The same admission over a clock that advances per read: the first source is live and reads,
    // the second crosses the expiry and is refused — a single sampled instant cannot do both.
    let advancing = SqliteReadAdmission::new(harness.connection.clone(), READER).with_clock(
        Arc::new(AdvancingClock {
            base,
            step: Default::default(),
        }),
    );
    let reader = AdmittedReadBinding {
        binding: &binding,
        admission: &advancing,
    };
    expect_read_ok(
        reader.hydrate(Some(&scope), &rules).await,
        "the first authorization is before expiry",
    );
    match reader.hydrate(Some(&scope), &notes).await {
        Err(KnowledgeError::CapabilityUnavailable("knowledge_read")) => {}
        other => panic!("the later authorization must read the expired instant: {other:?}"),
    }
}

/// AC #2's served leg: the frame release checkpoint re-derives the Mind's read set on live
/// authority, so a grant revoked after admission refuses the frame and a collection that left the
/// set is absent-like. The frame assembly reaches this port from
/// `mindcore_spi::frame::FrameSnapshot::revalidate_release`.
#[tokio::test]
async fn the_release_checkpoint_refuses_a_grant_revoked_after_admission() {
    let harness = Harness::open(&[MIND]).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let admission = SqliteReadAdmission::new(harness.connection.clone(), READER);
    let collection = collection_of(MIND);
    expect_read_ok(
        admission.release(MIND, &collection, Utc::now()).await,
        "the live grant and read set",
    );

    sqlx::query("UPDATE memory_grants SET revoked_at = ? WHERE principal_id = ? AND space_id = ?")
        .bind("2020-01-01T00:00:00.000Z")
        .bind(READER)
        .bind(MIND)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("revoke the grant");
    match admission.release(MIND, &collection, Utc::now()).await {
        Err(KnowledgeError::CapabilityUnavailable("knowledge_read")) => {}
        other => panic!("the revocation must stop the frame: {other:?}"),
    }

    sqlx::query(
        "UPDATE memory_grants SET revoked_at = NULL WHERE principal_id = ? AND space_id = ?",
    )
    .bind(READER)
    .bind(MIND)
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("restore the grant");
    match admission.release(MIND, "mind:elsewhere", Utc::now()).await {
        Err(KnowledgeError::NotFound(_)) => {}
        other => panic!("a collection outside the read set is absent-like: {other:?}"),
    }
}

/// AC: the same shared container under two Mind scopes returns each scope's admitted child subset,
/// and a missing scope is refused with no default. The container is granted to both Minds, so the
/// difference can only come from each document's own disclosure: a child owner-private to one
/// caller is absent for the other — it does not rank, take a limit slot, or hydrate.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_mind_scopes_read_their_own_admitted_subsets_of_one_shared_container() {
    let harness = Harness::open(&[MIND, SECOND_MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.wren", &["alpha"])
        .await;
    harness
        .publish(&collection_of(SECOND_MIND), "spec.ash", &["beta"])
        .await;
    harness.publish(SHARED, "spec.brief", &["shared"]).await;
    harness.publish(SHARED, "spec.a_private", &["shared"]).await;
    for collection in [
        collection_of(MIND),
        collection_of(SECOND_MIND),
        SHARED.to_owned(),
    ] {
        harness.project(&collection).await;
    }
    harness.private_entry("spec.a_private", OWNER).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    harness
        .grant(SECOND_MIND, READER, &["knowledge_read"])
        .await;
    // Both Minds are granted the same shared container.
    harness.share(SHARED, MIND).await;
    harness.share(SHARED, SECOND_MIND).await;
    let port = harness.port();

    let owner = expect_ok(
        port.layered_read(&bound_scope(OWNER, MIND)).await,
        "the owner's read",
    );
    let reader = expect_ok(
        port.layered_read(&bound_scope(READER, SECOND_MIND)).await,
        "the reader's read",
    );
    let owner_hits = expect_read_ok(
        owner
            .reader()
            .search(Some(&owner.scope(&collection_of(MIND))), "shared", 10)
            .await,
        "the owner's search",
    );
    assert_eq!(
        hit_addresses(&owner_hits),
        vec![
            format!("{SHARED}/spec.a_private#rule"),
            format!("{SHARED}/spec.brief#rule"),
        ],
        "the owner of the private child reads both children of the shared container"
    );
    let reader_hits = expect_read_ok(
        reader
            .reader()
            .search(
                Some(&reader.scope(&collection_of(SECOND_MIND))),
                "shared",
                10,
            )
            .await,
        "the reader's search",
    );
    assert_eq!(
        hit_addresses(&reader_hits),
        vec![format!("{SHARED}/spec.brief#rule")],
        "the same container yields only the child this scope's disclosure admits"
    );

    // The hidden child takes no limit slot: under limit one each scope gets its own first child.
    let owner_first = expect_read_ok(
        owner
            .reader()
            .search(Some(&owner.scope(&collection_of(MIND))), "shared", 1)
            .await,
        "the owner's first child",
    );
    assert_eq!(
        hit_addresses(&owner_first),
        vec![format!("{SHARED}/spec.a_private#rule")],
        "the owner's first child is the private one it admits"
    );

    // QC1-02: the same shared container through the negotiated tool, addressed by its explicit
    // collection. The primary-only route would answer the Mind's own `docs` container instead.
    let owner_view = expect_ok(
        mindcore_runtime::spoke::carrier::read_container_view(
            &port,
            &bound_scope(OWNER, MIND),
            Some(SHARED),
            "docs",
            &["l1".to_owned()],
            None,
        )
        .await,
        "the owner's shared container",
    );
    assert_eq!(
        container_children(&owner_view),
        vec!["spec.a_private".to_string(), "spec.brief".to_string()],
        "the owner sees both admitted children of the shared container"
    );
    let reader_view = expect_ok(
        mindcore_runtime::spoke::carrier::read_container_view(
            &port,
            &bound_scope(READER, SECOND_MIND),
            Some(SHARED),
            "docs",
            &["l1".to_owned()],
            None,
        )
        .await,
        "the reader's shared container",
    );
    assert_eq!(
        container_children(&reader_view),
        vec!["spec.brief".to_string()],
        "the second Mind sees only the child its disclosure admits"
    );
    let primary_view = expect_ok(
        mindcore_runtime::spoke::carrier::read_container_view(
            &port,
            &bound_scope(READER, SECOND_MIND),
            None,
            "docs",
            &["l1".to_owned()],
            None,
        )
        .await,
        "the primary container",
    );
    assert!(
        !container_children(&primary_view).contains(&"spec.brief".to_string()),
        "omitting the collection reads the Mind's primary container, not the shared one"
    );
    let reader_first = expect_read_ok(
        reader
            .reader()
            .search(
                Some(&reader.scope(&collection_of(SECOND_MIND))),
                "shared",
                1,
            )
            .await,
        "the reader's first child",
    );
    assert_eq!(
        hit_addresses(&reader_first),
        vec![format!("{SHARED}/spec.brief#rule")],
        "the hidden child never occupies the reader's slot"
    );

    // Container L1 is bounded child navigation under the same authority: each scope navigates
    // only the children its own disclosure admits.
    let owner_children = expect_read_ok(
        owner.container(SHARED, "docs", None, B_L1).await,
        "the owner's container L1",
    );
    assert_eq!(
        owner_children.card.node_kind,
        NodeKind::Collection,
        "the container answer carries its own derived L0 card"
    );
    assert_eq!(owner_children.card.canonical_path, "docs");
    assert_eq!(owner_children.card.children, 2);
    assert_eq!(
        owner_children.card.summary, "docs: 2 document(s)",
        "the card summary is the bounded count, never a per-child list"
    );
    assert_eq!(
        owner_children
            .children
            .iter()
            .map(|child| child.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.a_private", "spec.brief"],
        "the owner navigates both admitted children"
    );
    let reader_children = expect_read_ok(
        reader.container(SHARED, "docs", None, B_L1).await,
        "the reader's container L1",
    );
    assert_eq!(
        reader_children.card.children, 1,
        "the card counts only the children this scope admits"
    );
    assert_eq!(
        reader_children.card.summary, "docs: 1 document(s)",
        "the card counts only the children this scope admits"
    );
    assert_eq!(
        reader_children
            .children
            .iter()
            .map(|child| child.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.brief"],
        "the other caller's navigation omits the child it does not admit"
    );
    let reader_cards = expect_read_ok(reader.l0(SHARED, None).await, "the reader's L0");
    assert_eq!(
        reader_cards.len(),
        1,
        "an L0 card is admitted through the same disclosure"
    );
    assert_eq!(reader_cards[0].entry_id, "spec.brief");
    assert_eq!(reader_cards[0].version, 1);
    assert_eq!(reader_cards[0].canonical_path, "docs/spec.brief.md");

    // Document L1 is the section outline of the admitted, pinned version; the private child's
    // outline is absent-like for the other caller.
    let outline = expect_read_ok(
        owner.outline(SHARED, "spec.a_private", 1, None, B_L1).await,
        "the owner's outline",
    );
    assert!(
        outline
            .sections
            .iter()
            .any(|entry| entry.section_id == "rule"),
        "the outline names the section without its body"
    );
    assert!(
        outline
            .sections
            .iter()
            .all(|entry| entry.byte_end >= entry.byte_start),
        "every outline entry carries its byte range"
    );
    assert!(!outline.truncated && outline.oversized.is_none());
    match reader
        .outline(SHARED, "spec.a_private", 1, None, B_L1)
        .await
    {
        Err(KnowledgeError::NotFound(label)) => {
            assert_eq!(label, format!("{SHARED}/spec.a_private"))
        }
        other => panic!("a private outline must be absent-like: {other:?}"),
    }

    // Hydration of the hidden child is absent-like, never a refusal that confirms it exists.
    let private = handle_of(SHARED, "spec.a_private", 1, "shared");
    match reader
        .reader()
        .hydrate(Some(&reader.scope(SHARED)), &private)
        .await
    {
        Err(KnowledgeError::NotFound(label)) => {
            assert_eq!(label, format!("{SHARED}/spec.a_private"))
        }
        other => panic!("a private child must be absent-like: {other:?}"),
    }
    expect_read_ok(
        owner
            .reader()
            .hydrate(Some(&owner.scope(SHARED)), &private)
            .await,
        "the owner hydrates the private child",
    );

    let missing = reader
        .reader()
        .search(None, "shared", 10)
        .await
        .expect_err("a missing scope reaches no provider");
    match missing {
        KnowledgeError::InvalidDocument(message) => {
            assert_eq!(message, "missing read scope", "the refusal names the cause")
        }
        other => panic!("a missing scope must be refused with no default: {other:?}"),
    }
}

/// AC: the container's child set is the selected *Mind's* admitted read set, never the
/// principal's capabilities. One principal holds `knowledge_read` in both Minds and the container
/// is shared with only one of them: holding the principal and the container fixed and changing the
/// selected Mind changes the child subset, and the unshared Mind's child is absent-like.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_principal_sees_a_container_only_through_the_mind_that_was_granted_it() {
    let harness = Harness::open(&[MIND, SECOND_MIND]).await;
    harness.publish(SHARED, "spec.brief", &["shared"]).await;
    harness.project(SHARED).await;
    // The same principal holds the capability in both Minds.
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    harness
        .grant(SECOND_MIND, READER, &["knowledge_read"])
        .await;
    // The container is granted to one Mind only.
    harness.share(SHARED, SECOND_MIND).await;
    let port = harness.port();

    let granted = expect_ok(
        port.layered_read(&bound_scope(READER, SECOND_MIND)).await,
        "the granted Mind's read",
    );
    let children = expect_read_ok(
        granted.container(SHARED, "docs", None, B_L1).await,
        "the granted Mind's container L1",
    );
    assert_eq!(
        children
            .children
            .iter()
            .map(|child| child.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.brief"],
        "the Mind the container was granted to navigates its child"
    );

    // Same principal, same container, the other Mind: no shared row, so no child.
    let other = expect_ok(
        port.layered_read(&bound_scope(READER, MIND)).await,
        "the other Mind's read",
    );
    let empty = expect_read_ok(
        other.container(SHARED, "docs", None, B_L1).await,
        "the other Mind's container L1",
    );
    assert!(
        empty.children.is_empty(),
        "an unshared container admits no child through this Mind"
    );
    assert_eq!(
        empty.card.children, 0,
        "and the derived card counts no child"
    );
    assert!(
        expect_read_ok(other.l0(SHARED, None).await, "the other Mind's L0").is_empty(),
        "and no L0 card"
    );
    match other.outline(SHARED, "spec.brief", 1, None, B_L1).await {
        Err(KnowledgeError::NotFound(label)) => {
            assert_eq!(label, format!("{SHARED}/spec.brief"))
        }
        other => panic!("an unshared child's outline must be absent-like: {other:?}"),
    }
    let handle = handle_of(SHARED, "spec.brief", 1, "shared");
    match other
        .reader()
        .hydrate(Some(&other.scope(SHARED)), &handle)
        .await
    {
        Err(KnowledgeError::NotFound(label)) => {
            assert_eq!(label, format!("{SHARED}/spec.brief"))
        }
        other => panic!("an unshared child must not hydrate: {other:?}"),
    }
}

/// AC: L1 is bounded and resumable. A document whose outline exceeds the budget answers the
/// entries that fit with `truncated`, the omitted count and a continuation position; the
/// continuation returns the remainder in position order; every listed entry hydrates from its own
/// handle. A first entry that alone cannot fit answers the fixed oversized descriptor and the
/// continuation advances past it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_document_outline_is_budgeted_resumable_and_hydratable() {
    let harness = Harness::open(&[MIND]).await;
    let mut body = String::from(
        "---\ncanonical_path: docs/spec.many.md\nsummary: the many revision\n---\n\n# many\n\n",
    );
    for index in 0..40 {
        body.push_str(&format!(
            "## section {index} {{#s{index} kind=note}}\n\nkeep alpha {index} days.\n\n"
        ));
    }
    harness
        .publish_body(&collection_of(MIND), "spec.many", body.as_bytes())
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let first = expect_read_ok(
        served
            .outline(&collection, "spec.many", 1, None, 1024)
            .await,
        "the first outline page",
    );
    assert!(first.truncated, "the budget truncates a 40-section outline");
    assert!(!first.sections.is_empty(), "some entries fit");
    assert!(first.omitted > 0, "the omitted entries are counted");
    let continuation = first.continuation.expect("a continuation position");

    // Every listed entry hydrates from the handle it carries, with no other read.
    let handle = first.sections[0].handle.clone();
    let hydrated = expect_read_ok(
        served
            .reader()
            .hydrate(Some(&served.scope(&collection)), &handle)
            .await,
        "the outline handle hydrates",
    );
    assert_eq!(
        hydrated.handle, handle,
        "the pinned handle is the one listed"
    );

    // The continuation returns the remainder in position order, with no entry lost.
    let mut positions: Vec<usize> = first.sections.iter().map(|entry| entry.position).collect();
    let mut cursor = Some(continuation);
    while let Some(after) = cursor {
        let page = expect_read_ok(
            served
                .outline(&collection, "spec.many", 1, Some(after), 1024)
                .await,
            "the next outline page",
        );
        positions.extend(page.sections.iter().map(|entry| entry.position));
        cursor = page.continuation;
    }
    assert_eq!(
        positions,
        (0..40).collect::<Vec<_>>(),
        "the continuation walks every section once, in position order"
    );

    // A first entry that alone cannot fit answers the descriptor, and the continuation skips it.
    // The budget is the descriptor page's exact size: nothing else fits, the descriptor does.
    let expected_descriptor = OutlineView {
        sections: Vec::new(),
        oversized: Some(OversizedEntry {
            entry_id: "spec.many".to_owned(),
            kind: first.sections[0].kind.clone(),
            byte_size: first.sections[0].byte_size,
            oversized: true,
            handle: first.sections[0].handle.clone(),
        }),
        document: None,
        truncated: true,
        omitted: 39,
        continuation: Some(1),
    };
    let descriptor_budget = serde_json::to_vec(&expected_descriptor)
        .expect("the descriptor bytes")
        .len();
    let descriptor_page = expect_read_ok(
        served
            .outline(&collection, "spec.many", 1, None, descriptor_budget)
            .await,
        "the oversized descriptor",
    );
    let descriptor = descriptor_page
        .oversized
        .clone()
        .expect("the first entry cannot fit the budget");
    assert!(descriptor.oversized);
    assert_eq!(descriptor.handle.section, "s0");
    assert_eq!(descriptor_page.continuation, Some(1));
    assert!(
        serde_json::to_vec(&descriptor_page)
            .expect("the descriptor page bytes")
            .len()
            <= descriptor_budget,
        "the descriptor page fits the budget"
    );
    let after = expect_read_ok(
        served
            .outline(&collection, "spec.many", 1, Some(1), 1024)
            .await,
        "the page after the descriptor",
    );
    assert_eq!(
        after.sections.first().map(|entry| entry.position),
        Some(1),
        "the entry after the skipped one is reachable"
    );

    // A budget too small for even the descriptor is the caller's budget, never the document's size.
    match served
        .outline(&collection, "spec.many", 1, None, descriptor_budget - 1)
        .await
    {
        Err(KnowledgeError::InvalidDocument(reason)) => {
            assert_eq!(reason, "LAYER_BUDGET_TOO_SMALL")
        }
        other => panic!("a budget below the descriptor must refuse: {other:?}"),
    }
}

/// AC: container L1 is canonical-path ordered and resumable under the budget, and a later child is
/// reachable through the continuation.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_container_l1_is_path_ordered_and_resumable() {
    let harness = Harness::open(&[MIND]).await;
    for entry in ["spec.c", "spec.a", "spec.b"] {
        harness
            .publish(&collection_of(MIND), entry, &["alpha"])
            .await;
    }
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let all = expect_read_ok(
        served.container(&collection, "docs", None, B_L1).await,
        "the whole container",
    );
    assert_eq!(
        all.children
            .iter()
            .map(|child| child.canonical_path.as_str())
            .collect::<Vec<_>>(),
        vec!["docs/spec.a.md", "docs/spec.b.md", "docs/spec.c.md"],
        "children are in canonical-path order, not row order"
    );
    assert!(
        all.children
            .iter()
            .all(|child| child.node_kind == NodeKind::Document),
        "every child names its node kind"
    );
    assert_eq!(
        all.card.node_kind,
        NodeKind::Collection,
        "the answer carries the container's own derived card"
    );
    // A caller cannot buy a bigger page than the declared budget.
    let clamped = expect_read_ok(
        served.container(&collection, "docs", None, B_L1 * 8).await,
        "the clamped container page",
    );
    assert!(
        serde_json::to_vec(&clamped).expect("the page bytes").len() <= B_L1,
        "the answer never exceeds B_L1"
    );
    assert_eq!(all.card.canonical_path, "docs");
    assert_eq!(all.card.parent, None);
    assert_eq!(all.card.name, "docs");
    assert_eq!(all.card.children, 3);

    // A page that fits one child resumes after it, and the later children stay reachable. The
    // budget is the exact size of the one-child page, so the whole page — card, envelope and
    // continuation — fits and a second child does not.
    let one_child = ContainerView {
        card: all.card.clone(),
        children: all.children[..1].to_vec(),
        truncated: true,
        omitted: all.children.len() - 1,
        continuation: Some(ContainerCursor {
            canonical_path: all.children[0].canonical_path.clone(),
            entry_id: all.children[0].entry_id.clone(),
        }),
    };
    let budget = serde_json::to_vec(&one_child)
        .expect("the page bytes")
        .len();
    let first = expect_read_ok(
        served.container(&collection, "docs", None, budget).await,
        "the first container page",
    );
    assert!(first.truncated);
    assert_eq!(first.children.len(), 1);
    assert_eq!(first.omitted, 2);
    assert!(
        serde_json::to_vec(&first).expect("the page bytes").len() <= budget,
        "the serialized page fits the budget"
    );
    let mut seen: Vec<String> = first
        .children
        .iter()
        .map(|child| child.entry_id.clone())
        .collect();
    let mut cursor = first.continuation.clone();
    while let Some(after) = cursor {
        let page = expect_read_ok(
            served
                .container(&collection, "docs", Some(&after), budget)
                .await,
            "the next container page",
        );
        assert!(
            serde_json::to_vec(&page).expect("the page bytes").len() <= budget,
            "every page fits the budget"
        );
        seen.extend(page.children.iter().map(|child| child.entry_id.clone()));
        cursor = page.continuation;
    }
    assert_eq!(
        seen,
        vec!["spec.a", "spec.b", "spec.c"],
        "the continuation walks every child once"
    );
}

/// F-008: two children may share a canonical path. A page boundary between them must not skip the
/// second: the continuation is `(canonical_path, entry_id)`, and both are reachable.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_container_page_boundary_keeps_same_path_children_reachable() {
    let harness = Harness::open(&[MIND]).await;
    for entry in ["spec.first", "spec.second"] {
        let body = format!(
            "---\ncanonical_path: docs/shared.md\nsummary: the {entry} revision\n---\n\n\
             # {entry}\n\n## rule {{#rule kind=policy}}\n\nkeep alpha days.\n"
        );
        harness
            .publish_body(&collection_of(MIND), entry, body.as_bytes())
            .await;
    }
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let all = expect_read_ok(
        served.container(&collection, "docs", None, B_L1).await,
        "the whole container",
    );
    assert_eq!(
        all.children
            .iter()
            .map(|child| (child.canonical_path.as_str(), child.entry_id.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("docs/shared.md", "spec.first"),
            ("docs/shared.md", "spec.second")
        ],
        "both same-path children are admitted"
    );

    // A budget that carries exactly one child ends the page between the two.
    let one_child = ContainerView {
        card: all.card.clone(),
        children: all.children[..1].to_vec(),
        truncated: true,
        omitted: 1,
        continuation: Some(ContainerCursor {
            canonical_path: all.children[0].canonical_path.clone(),
            entry_id: all.children[0].entry_id.clone(),
        }),
    };
    let budget = serde_json::to_vec(&one_child)
        .expect("the page bytes")
        .len();
    let first = expect_read_ok(
        served.container(&collection, "docs", None, budget).await,
        "the page that ends between them",
    );
    assert!(first.truncated, "the page ends between the two children");
    assert_eq!(first.children.len(), 1);
    let cursor = first.continuation.clone().expect("a cursor");
    assert_eq!(cursor.canonical_path, "docs/shared.md");
    assert_eq!(cursor.entry_id, "spec.first");

    let second = expect_read_ok(
        served
            .container(&collection, "docs", Some(&cursor), budget)
            .await,
        "the page after the boundary",
    );
    assert_eq!(
        second
            .children
            .iter()
            .map(|child| child.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.second"],
        "the same-path child after the boundary is still reachable"
    );
    assert!(!second.truncated);
}

/// F-007: the budget covers the whole page, so a page whose envelope cannot fit refuses even when
/// no entry remains to emit — the end of a continuation is not an exemption.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_layer_page_still_must_fit_the_budget() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    for budget in [0usize, 1, 16] {
        match served.container(&collection, "docs", None, budget).await {
            Err(KnowledgeError::InvalidDocument(reason)) => {
                assert_eq!(reason, "LAYER_BUDGET_TOO_SMALL")
            }
            other => panic!("budget {budget} cannot carry the envelope: {other:?}"),
        }
    }
    // The last page of a walk carries no entry; its envelope must still fit.
    let end = ContainerCursor {
        canonical_path: "docs/spec.rules.md".to_owned(),
        entry_id: "spec.rules".to_owned(),
    };
    match served.container(&collection, "docs", Some(&end), 0).await {
        Err(KnowledgeError::InvalidDocument(reason)) => {
            assert_eq!(reason, "LAYER_BUDGET_TOO_SMALL")
        }
        other => panic!("an empty container page's envelope must fit: {other:?}"),
    }
    // The same for an outline's final page.
    match served
        .outline(&collection, "spec.rules", 1, Some(1), 0)
        .await
    {
        Err(KnowledgeError::InvalidDocument(reason)) => {
            assert_eq!(reason, "LAYER_BUDGET_TOO_SMALL")
        }
        other => panic!("an empty outline page's envelope must fit: {other:?}"),
    }

    // A budget that fits the header but not the first child must refuse: a child is navigation
    // with no body to hydrate, so a page truncated without a cursor could never make progress.
    let whole = expect_read_ok(
        served.container(&collection, "docs", None, B_L1).await,
        "the whole container",
    );
    let header = ContainerView {
        card: whole.card.clone(),
        children: Vec::new(),
        truncated: true,
        omitted: 1,
        continuation: None,
    };
    let header_size = serde_json::to_vec(&header).expect("the header bytes").len();
    match served
        .container(&collection, "docs", None, header_size)
        .await
    {
        Err(KnowledgeError::InvalidDocument(reason)) => {
            assert_eq!(reason, "LAYER_BUDGET_TOO_SMALL")
        }
        other => panic!("a page that cannot carry its first child must refuse: {other:?}"),
    }
    // No budget ever answers truncation without a way to resume.
    for budget in [header_size, header_size + 1, header_size + 20, 600] {
        match served.container(&collection, "docs", None, budget).await {
            Ok(page) => assert!(
                !(page.truncated && page.continuation.is_none()),
                "budget {budget} answered truncation without a continuation"
            ),
            Err(KnowledgeError::InvalidDocument(reason)) => {
                assert_eq!(reason, "LAYER_BUDGET_TOO_SMALL")
            }
            Err(other) => panic!("budget {budget}: {other:?}"),
        }
    }
}

/// F-012: the container card is bounded independently of the corpus. A hundred admitted children
/// still navigate, and the card carries counts rather than a per-child list or tag union.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_large_container_still_navigates_under_a_bounded_card() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    for index in 0..100 {
        let entry = format!("spec.{index:03}");
        let body = format!(
            "---\ncanonical_path: docs/{entry}.md\nsummary: the {entry} revision\n---\n\n\
             # {entry}\n\n## rule {{#rule kind=policy}}\n\nkeep alpha days.\n"
        );
        harness
            .publish_body(&collection, &entry, body.as_bytes())
            .await;
    }
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let all = expect_read_ok(
        served.container(&collection, "docs", None, B_L1).await,
        "the large container",
    );
    assert_eq!(all.card.children, 100);
    assert!(
        serde_json::to_vec(&all.card).expect("the card bytes").len() < 512,
        "the card is bounded by its count, not by the corpus"
    );
    assert_eq!(all.card.summary, "docs: 100 document(s)");

    let mut seen = all.children.len();
    let mut cursor = all.continuation.clone();
    while let Some(after) = cursor {
        let page = expect_read_ok(
            served
                .container(&collection, "docs", Some(&after), B_L1)
                .await,
            "the next large-container page",
        );
        seen += page.children.len();
        cursor = page.continuation;
    }
    assert_eq!(seen, 100, "every child is reachable across the pages");
}

/// An admitted older pinned version answers its own outline: the projection holds the head, so the
/// pinned bytes are compiled rather than the answer coming back empty. A version the store does not
/// hold refuses by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_older_pinned_version_answers_its_own_outline() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha", "beta"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let head = expect_read_ok(
        served
            .outline(&collection, "spec.rules", 2, None, B_L1)
            .await,
        "the head outline",
    );
    assert!(
        !head.sections.is_empty(),
        "the projected head answers its outline"
    );
    assert!(head.sections.iter().all(|entry| entry.handle.version == 2));

    let older = expect_read_ok(
        served
            .outline(&collection, "spec.rules", 1, None, B_L1)
            .await,
        "the older pinned outline",
    );
    assert!(
        !older.sections.is_empty(),
        "an older pin answers its own outline, not an empty one"
    );
    assert!(older.sections.iter().all(|entry| entry.handle.version == 1));

    // The listed handle hydrates the older version's own bytes.
    let handle = older.sections[0].handle.clone();
    let hydrated = expect_read_ok(
        served
            .reader()
            .hydrate(Some(&served.scope(&collection)), &handle)
            .await,
        "the older handle hydrates",
    );
    assert_eq!(hydrated.handle, handle);
    assert!(
        String::from_utf8_lossy(&hydrated.bytes).contains("alpha"),
        "the older version's bytes, not the head's"
    );

    // A version ahead of the head is refused by the admission, naming the document.
    match served
        .outline(&collection, "spec.rules", 9, None, B_L1)
        .await
    {
        Err(KnowledgeError::NotFound(label)) => {
            assert_eq!(label, format!("{collection}/spec.rules"))
        }
        other => panic!("a version ahead of the head must refuse by name: {other:?}"),
    }
    // A version the store does not hold refuses with the store's own label, never an empty
    // outline.
    match served
        .outline(&collection, "spec.rules", 0, None, B_L1)
        .await
    {
        Err(KnowledgeError::NotFound(label)) => {
            assert_eq!(label, format!("{collection}/spec.rules@0"))
        }
        other => panic!("a version the store does not hold must refuse by name: {other:?}"),
    }
}

/// AC: L0 ranks from document-level rows, not from row order, and the card carries the declared
/// metadata the layer contract lists.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l0_cards_carry_declared_metadata_and_rank_from_document_rows() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish_tagged(
            &collection_of(MIND),
            "spec.a",
            "alpha",
            "policy",
            &["finance"],
        )
        .await;
    harness
        .publish_tagged(
            &collection_of(MIND),
            "spec.z",
            "zulu",
            "note",
            &["ops", "runbook"],
        )
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let unranked = expect_read_ok(served.l0(&collection, None).await, "the unranked cards");
    assert_eq!(
        unranked
            .iter()
            .map(|card| card.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.a", "spec.z"],
        "with no query the cards are in canonical-path order"
    );
    let ranked = expect_read_ok(
        served.l0(&collection, Some("zulu")).await,
        "the ranked cards",
    );
    assert_eq!(
        ranked
            .iter()
            .map(|card| card.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.z", "spec.a"],
        "the document whose own summary matches ranks first, not the row order"
    );
    let card = &ranked[0];
    assert_eq!(card.node_kind, NodeKind::Document);
    assert_eq!(card.kind.as_deref(), Some("note"));
    assert_eq!(card.tags, vec!["ops".to_owned(), "runbook".to_owned()]);
    assert_eq!(card.summary, "the zulu revision");
    assert_eq!(card.version, 1);
    assert!(card.size > 0, "the card carries the pinned size");
    assert!(card.sections >= 1, "the card carries the section count");
}

/// Fix 3: the by-ID card is the admitted L0 card of that entry, and the batch catalog derives the
/// same section identities and pinned handles the paged outline does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_by_id_card_is_the_l0_card_and_the_batch_catalog_matches_the_outline() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish_tagged(&collection, "spec.a", "alpha", "policy", &["finance"])
        .await;
    harness
        .publish_tagged(&collection, "spec.z", "zulu", "note", &["ops"])
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );

    let cards = expect_read_ok(served.l0(&collection, None).await, "the L0 cards");
    let card = expect_read_ok(
        served.card_by_id(&collection, "spec.z").await,
        "the by-ID card",
    )
    .expect("the admitted card");
    assert_eq!(
        Some(&card),
        cards
            .iter()
            .find(|candidate| candidate.entry_id == "spec.z"),
        "the by-ID card is the L0 card of that entry"
    );
    assert!(
        expect_read_ok(
            served.card_by_id(&collection, "spec.absent").await,
            "an absent id",
        )
        .is_none(),
        "a document without an admitted card is absent"
    );

    let sections = expect_ok(
        served.view_catalog(&collection, "spec.z", 1).await,
        "the batch catalog",
    );
    let outline = expect_read_ok(
        served.outline(&collection, "spec.z", 1, None, B_L1).await,
        "the paged outline",
    );
    assert_eq!(
        sections
            .iter()
            .map(|section| section.section.section_id.as_str())
            .collect::<Vec<_>>(),
        outline
            .sections
            .iter()
            .map(|entry| entry.section_id.as_str())
            .collect::<Vec<_>>(),
    );
    for (section, entry) in sections.iter().zip(outline.sections.iter()) {
        assert_eq!(
            section.handle, entry.handle,
            "one pinned handle per section"
        );
        assert_eq!(section.section.text.len() as u64, entry.byte_size);
    }
}

/// F-009: a projection that predates `0014` is reindexed before a card serves its metadata. The
/// migration leaves the old index row's defaults and marks the cursor not ready; the next catch-up
/// reindexes the head from its pinned bytes, and the card then carries the declared metadata.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_upgraded_projection_is_reindexed_before_a_card_serves_its_metadata() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish_tagged(&collection, "spec.tagged", "alpha", "policy", &["finance"])
        .await;
    harness.project(&collection).await;

    // The state `0014` leaves: the pre-migration index row and a cursor that is not ready.
    sqlx::query(
        "UPDATE document_index SET kind = NULL, tags = '[]', byte_size = 0 \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.tagged")
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the pre-0014 row");
    sqlx::query(
        "UPDATE projection_cursors SET index_ready = 0 WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.tagged")
    .execute(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the upgrade marker");

    // A served layer call before the refresh must never read those defaults.
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    match served.l0(&collection, None).await {
        Err(KnowledgeError::ViewStale) => {}
        other => panic!("an unready projection must refuse, never serve defaults: {other:?}"),
    }
    match served.container(&collection, "docs", None, B_L1).await {
        Err(KnowledgeError::ViewStale) => {}
        other => panic!("an unready container must refuse: {other:?}"),
    }

    // The next catch-up reindexes the head from its pinned bytes.
    match catch_up_collection(&harness.connection, harness.store.as_ref(), &collection).await {
        SpokeResult::Ok(outcome) => assert_eq!(
            outcome.documents,
            vec![(
                DocumentRef {
                    collection: collection.clone(),
                    entry_id: "spec.tagged".to_owned(),
                },
                CatchUpOutcome::Reindexed,
            )],
            "the upgraded cursor is reindexed, not answered as current"
        ),
        SpokeResult::Reject(reject) => panic!("the reindex: {reject:?}"),
    }
    let (kind, tags, byte_size): (Option<String>, String, i64) = sqlx::query_as(
        "SELECT kind, tags, byte_size FROM document_index WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.tagged")
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the refreshed row");
    assert_eq!(kind.as_deref(), Some("policy"), "the declared kind is back");
    assert_eq!(tags, r#"["finance"]"#, "the declared tags are back");
    assert!(byte_size > 0, "the pinned byte size is back");

    let cards = expect_read_ok(served.l0(&collection, None).await, "the refreshed card");
    assert_eq!(cards[0].kind.as_deref(), Some("policy"));
    assert_eq!(cards[0].tags, vec!["finance".to_owned()]);
    assert_eq!(cards[0].size as i64, byte_size);
}

/// AC: pinned handles never return `ViewStale`; hidden, deleted and foreign items are absent-like.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pinned_handle_never_answers_view_stale_and_hidden_items_are_absent() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha", "beta"])
        .await;
    harness
        .publish(&collection_of(SECOND_MIND), "spec.hidden", &["gamma"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.project(&collection_of(SECOND_MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    let scope = served.scope(&collection_of(MIND));
    let first = handle_of(&collection_of(MIND), "spec.rules", 1, "alpha");
    let hydrated = expect_read_ok(
        served.reader().hydrate(Some(&scope), &first).await,
        "a pinned hydration after the head moved",
    );
    let expected = CanonicalCompiler
        .compile(&bytes("spec.rules", "alpha"))
        .expect("the pinned version compiles");
    let pinned = expected
        .sections
        .iter()
        .find(|section| section.id == "rule")
        .expect("the fixture's rule section");
    assert_eq!(
        hydrated.bytes,
        bytes("spec.rules", "alpha")[pinned.span.clone()].to_vec(),
        "the answer is the pinned version's bytes, never the moved head's"
    );
    assert_eq!(hydrated.handle.version, 1, "the handle keeps its version");

    // A hidden document and an absent one answer the same way: no bytes, one `NotFound`.
    let hidden = handle_of(&collection_of(SECOND_MIND), "spec.hidden", 1, "gamma");
    let absent = handle_of(&collection_of(MIND), "spec.absent", 1, "delta");
    for (handle, context) in [
        (&hidden, "a foreign collection"),
        (&absent, "an absent document"),
    ] {
        match served.reader().hydrate(Some(&scope), handle).await {
            Err(KnowledgeError::NotFound(label)) => assert_eq!(
                label,
                format!(
                    "{}/{}",
                    handle.document.collection, handle.document.entry_id
                ),
                "{context}: the refusal names only the address the caller supplied"
            ),
            other => panic!("{context} must be absent-like: {other:?}"),
        }
    }

    // A version the history never carried is absent too, never stale.
    let ahead = handle_of(&collection_of(MIND), "spec.rules", 9, "alpha");
    match served.reader().hydrate(Some(&scope), &ahead).await {
        Err(KnowledgeError::NotFound(_)) => {}
        other => panic!("a version ahead of the head must be absent-like: {other:?}"),
    }
}

/// AC: the layers this read does not serve are refused by name, and no internal metadata — table
/// names, cursors, fingerprints — appears in a refusal or a result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_layers_refuse_by_name_without_internal_metadata() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    let scope = served.scope(&collection_of(MIND));
    let reader = served.reader();
    assert_eq!(
        reader.binding.read_capabilities(),
        mindcore_spi::knowledge::ReadCapabilities {
            search: true,
            hydrate: true,
            anchored: false,
            findings: false,
        },
        "the served read declares only the layers it carries"
    );
    let handle = handle_of(&collection_of(MIND), "spec.rules", 1, "alpha");
    for (result, capability) in [
        (
            reader.anchored(Some(&scope), &handle).await.err(),
            "knowledge.read.anchored",
        ),
        (
            reader
                .findings(
                    Some(&scope),
                    &DocumentVersion {
                        document: handle.document.clone(),
                        version: handle.version,
                    },
                )
                .await
                .err(),
            "knowledge.read.findings",
        ),
    ] {
        match result {
            Some(KnowledgeError::CapabilityUnavailable(named)) => {
                assert_eq!(named, capability, "the refusal names the unsupported layer")
            }
            other => panic!("{capability} must be refused by name: {other:?}"),
        }
    }

    // A container has no leaf span: naming one as a section is absent, never a container body.
    let container = SectionHandle {
        document: DocumentRef {
            collection: collection_of(MIND),
            entry_id: "spec.rules".to_owned(),
        },
        version: 1,
        section: "docs".to_owned(),
        span: 0..0,
        span_digest: "0".repeat(32),
    };
    match reader.hydrate(Some(&scope), &container).await {
        Err(KnowledgeError::NotFound(section)) => {
            assert_eq!(
                section, "docs",
                "the refusal names only the section asked for"
            )
        }
        other => panic!("a container named as a leaf must be refused by name: {other:?}"),
    }

    // The one hit carries exactly the pinned handle and its score; nothing about the tenant, the
    // projection or the grant set travels with it.
    let hits = expect_read_ok(
        reader.search(Some(&scope), "keep", 10).await,
        "the admitted search",
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].handle.document.collection, collection_of(MIND));
    assert_eq!(hits[0].handle.document.entry_id, "spec.rules");
    assert_eq!(hits[0].handle.version, 1);
    assert_eq!(hits[0].handle.section, "rule");
    assert_eq!(
        hits[0].handle.span, handle.span,
        "the hit's span is the projection's, not a re-typed one"
    );
    assert_eq!(hits[0].handle.span_digest, handle.span_digest);
}

/// AC: a high-privilege prewarm cannot change a lower-privilege result.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_high_privilege_prewarm_cannot_change_a_lower_privilege_result() {
    let harness = Harness::open(&[MIND, THIRD_MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.wren", &["alpha"])
        .await;
    harness.publish(SHARED, "spec.brief", &["gamma"]).await;
    harness
        .publish(&collection_of(THIRD_MIND), "spec.hollow", &["delta"])
        .await;
    for collection in [
        collection_of(MIND),
        SHARED.to_owned(),
        collection_of(THIRD_MIND),
    ] {
        harness.project(&collection).await;
    }
    harness.grant(THIRD_MIND, READER, &["knowledge_read"]).await;
    harness.share(SHARED, MIND).await;
    let port = harness.port();
    let low = expect_ok(
        port.layered_read(&bound_scope(READER, THIRD_MIND)).await,
        "the lower-privilege read",
    );
    let low_scope = low.scope(&collection_of(THIRD_MIND));
    let before = expect_read_ok(
        low.reader().search(Some(&low_scope), "keep", 10).await,
        "the lower-privilege search before any prewarm",
    );

    // The owner of the first Mind reads through its wider read set, walking the projection as a
    // served read would.
    let high = expect_ok(
        port.layered_read(&bound_scope(OWNER, MIND)).await,
        "the high-privilege read",
    );
    let high_hits = expect_read_ok(
        high.reader()
            .search(Some(&high.scope(&collection_of(MIND))), "keep", 10)
            .await,
        "the high-privilege prewarm",
    );
    assert!(
        hit_addresses(&high_hits).contains(&format!("{SHARED}/spec.brief#rule")),
        "the high-privilege set does admit the shared child"
    );

    let after = expect_read_ok(
        low.reader().search(Some(&low_scope), "keep", 10).await,
        "the lower-privilege search after the prewarm",
    );
    assert_eq!(
        hit_addresses(&after),
        hit_addresses(&before),
        "the lower-privilege answer is unchanged by another scope's read"
    );
    assert!(
        hit_addresses(&after)
            .iter()
            .all(|address| address.starts_with(&format!("{}/", collection_of(THIRD_MIND)))),
        "the lower-privilege answer carries only its own admitted child"
    );
    let cached: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM container_cache_keys")
        .fetch_one(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the container cache count");
    assert_eq!(cached, 0, "no served read prewarms a container view");
}

/// AC: L0 and L1 for the same admitted set are byte-identical across processes. Each child is a
/// real second process of this test binary that opens the production served read and serializes
/// its own L0 cards and container L1 navigation; the parent compares the two outputs byte for byte
/// and against its own served read. Cross-host parity is not physically available in a
/// single-machine test run and is reported as infeasible rather than simulated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l0_and_l1_bytes_are_identical_across_two_processes() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let collection = collection_of(MIND);
    let root = harness
        .authority()
        .directory
        .parent()
        .and_then(std::path::Path::parent)
        .expect("the authority root above the tenant");
    // Capture the parent's own served bytes before closing its connection so both child
    // processes can open the same persisted authority root independently.
    let parent_served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    let cards = expect_read_ok(
        parent_served.l0(&collection, None).await,
        "the parent's L0 cards",
    );
    let children = expect_read_ok(
        parent_served
            .container(&collection, "docs", None, B_L1)
            .await,
        "the parent's container L1",
    );
    let parent_l0 = hex(&serde_json::to_vec(&cards).expect("the L0 bytes"));
    let parent_l1 = hex(&serde_json::to_vec(&children).expect("the L1 bytes"));
    let _ = harness.authority().connection.close().await;

    let executable = std::env::current_exe().expect("the test binary");
    let probe = |executable: &std::path::Path| {
        std::process::Command::new(executable)
            .args([
                "--exact",
                "layered_read_byte_probe",
                "--ignored",
                "--nocapture",
            ])
            .env(PROBE_ROOT, root)
            .env(PROBE_COLLECTION, &collection)
            .env(PROBE_MIND, MIND)
            .env(PROBE_PRINCIPAL, READER)
            .output()
            .expect("the child process runs")
    };
    let first = probe(&executable);
    let second = probe(&executable);
    for output in [&first, &second] {
        assert!(
            output.status.success(),
            "the child probe exited with {:?}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    // Only the emitted payloads are compared: the test runner's own lines are not layer output.
    let payload = |stdout: &[u8], prefix: &str| {
        String::from_utf8_lossy(stdout)
            .lines()
            .find_map(|line| line.strip_prefix(prefix))
            .unwrap_or_default()
            .to_owned()
    };
    let l0 = payload(&first.stdout, "L0:");
    let l1 = payload(&first.stdout, "L1:");
    assert!(!l0.is_empty() && !l1.is_empty(), "both layers carry rows");
    assert_eq!(
        l0,
        payload(&second.stdout, "L0:"),
        "two processes serialize byte-identical L0 payloads for the same admitted set"
    );
    assert_eq!(
        l1,
        payload(&second.stdout, "L1:"),
        "two processes serialize byte-identical L1 payloads for the same admitted set"
    );
    assert_eq!(parent_l0, l0, "the child's L0 cards are the parent's");
    assert_eq!(parent_l1, l1, "the child's container L1 is the parent's");
    assert_eq!(cards.len(), 1, "one admitted card");
    assert_eq!(cards[0].entry_id, "spec.rules");
    assert_eq!(cards[0].canonical_path, "docs/spec.rules.md");
    assert_eq!(cards[0].summary, "the alpha revision");
    assert_eq!(cards[0].version, 1);
    assert_eq!(children.children.len(), 1, "one admitted child");
    assert_eq!(children.children[0].entry_id, "spec.rules");
    assert_eq!(children.children[0].canonical_path, "docs/spec.rules.md");
    assert!(!children.truncated && children.continuation.is_none());
    // Neither layer carries body prose: the section body never leaves L2.
    let body = String::from_utf8_lossy(&bytes("spec.rules", "alpha")).to_lowercase();
    let body_line = body
        .lines()
        .find(|line| line.starts_with("keep "))
        .expect("the fixture's body prose");
    for layer in [l0, l1] {
        let decoded = String::from_utf8(
            (0..layer.len())
                .step_by(2)
                .map(|index| u8::from_str_radix(&layer[index..index + 2], 16).expect("hex"))
                .collect(),
        )
        .expect("the layer bytes are text");
        assert!(
            !decoded.to_lowercase().contains(body_line.trim()),
            "a layer must not carry body prose: {decoded}"
        );
    }
}

/// The child half of [`l0_and_l1_bytes_are_identical_across_two_processes`]: open the production
/// served read from the named authority root and print its serialized L0 cards and container L1.
#[tokio::test]
#[ignore = "re-executed by l0_and_l1_bytes_are_identical_across_two_processes"]
async fn layered_read_byte_probe() {
    let Ok(root) = std::env::var(PROBE_ROOT) else {
        return;
    };
    let collection = std::env::var(PROBE_COLLECTION).expect("the probe collection");
    let mind = std::env::var(PROBE_MIND).expect("the probe Mind");
    let principal = std::env::var(PROBE_PRINCIPAL).expect("the probe principal");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(std::path::PathBuf::from(root)).await,
        "the authority root",
    ));
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
    let port = MindKnowledgePort::new(Arc::clone(&authorities), repos, routed.clone(), routed);
    let served = expect_ok(
        port.layered_read(&bound_scope(&principal, &mind)).await,
        "the admitted read",
    );
    let cards = expect_read_ok(served.l0(&collection, None).await, "L0");
    let children = expect_read_ok(
        served.container(&collection, "docs", None, B_L1).await,
        "L1",
    );
    println!(
        "L0:{}",
        hex(&serde_json::to_vec(&cards).expect("the L0 bytes"))
    );
    println!(
        "L1:{}",
        hex(&serde_json::to_vec(&children).expect("the L1 bytes"))
    );
}

/// The bytes of one value as lowercase hex, the probe's wire form.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// AC: ranking and limiting run inside the admitted candidate set. Under `limit = 1`, a hidden
/// document that would sort first must not consume the slot: post-filtering a globally ranked
/// page would lose the visible hit entirely.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hidden_document_that_would_rank_first_takes_no_limit_slot() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness
        .publish(&collection_of(SECOND_MIND), "spec.hidden", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    harness.project(&collection_of(SECOND_MIND)).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted read",
    );
    let hits = expect_read_ok(
        served
            .reader()
            .search(Some(&served.scope(&collection_of(MIND))), "keep", 1)
            .await,
        "the admitted search under limit one",
    );
    assert_eq!(
        hit_addresses(&hits),
        vec![format!("{}/spec.rules#rule", collection_of(MIND))],
        "the admitted child takes the slot the hidden document would otherwise rank into"
    );
}

/// A scope carrying the `mindcore` read carriers beside the admission's own binding: the same
/// scope shape Connect hands the store after its merge.
fn carrier_scope(principal: &str, mind: &str, carrier: Value) -> Scope {
    let mut scope: Scope = serde_json::from_value(json!({
        "scope_id": mind,
        "extensions": { "mindcore": carrier }
    }))
    .expect("scope JSON matches the schema");
    bind_caller(&mut scope, principal, TENANT, SESSION);
    scope
}

/// The `mindcore` payload a list or get wrote onto one entry.
fn carrier_of(entry: &KnowledgeEntry) -> Value {
    let key = spoke_schemas::knowledge_entry::ExtensionKey::try_from("mindcore")
        .expect("the carrier namespace matches the extension pattern");
    Value::Object(
        entry
            .extensions
            .get(&key)
            .cloned()
            .unwrap_or_else(|| panic!("{} carries no carrier payload", entry.entry_id)),
    )
}

/// The entry a list returned for one document id.
fn listed<'a>(entries: &'a [KnowledgeEntry], entry_id: &str) -> &'a KnowledgeEntry {
    entries
        .iter()
        .find(|entry| entry.entry_id == entry_id)
        .unwrap_or_else(|| panic!("{entry_id} is listed"))
}

/// BLAKE3-128 as the compiler spells it: the first 16 bytes of the output, lowercase hex.
fn digest_of(bytes: &[u8]) -> String {
    let mut out = [0u8; 16];
    blake3::Hasher::new()
        .update(bytes)
        .finalize_xof()
        .fill(&mut out);
    hex(&out)
}

/// AC: a list with `view_levels` returns the requested layer only — an L0 card, an L1 outline with a
/// complete handle per section, or both — and a no-hint list keeps today's response.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_list_hint_returns_the_requested_layers_only() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness.publish(&collection, "spec.brief", &["alpha"]).await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();

    let unhinted = expect_ok(
        port.list_scoped_knowledge_entries(&bound_scope(READER, MIND))
            .await,
        "the no-hint list",
    );
    assert!(
        unhinted[0].extensions.is_empty(),
        "a no-hint list keeps today's entry bytes"
    );

    let cards = expect_ok(
        port.list_scoped_knowledge_entries(&carrier_scope(
            READER,
            MIND,
            json!({ "view_levels": ["l0"] }),
        ))
        .await,
        "the l0 list",
    );
    let card = carrier_of(listed(&cards, "spec.brief"));
    assert_eq!(card["layers"], json!(["l0"]));
    assert_eq!(card["card"]["entry_id"], json!("spec.brief"));
    assert_eq!(card["document_ref"]["collection"], json!(collection));
    assert!(card.get("outline").is_none(), "l0 carries no outline");
    assert_eq!(
        listed(&cards, "spec.brief").revision,
        Some(1),
        "the card's version is the entry's revision"
    );

    let outlines = expect_ok(
        port.list_scoped_knowledge_entries(&carrier_scope(
            READER,
            MIND,
            json!({ "view_levels": ["l1"] }),
        ))
        .await,
        "the l1 list",
    );
    let outline = carrier_of(listed(&outlines, "spec.brief"));
    assert_eq!(outline["layers"], json!(["l1"]));
    assert!(outline.get("card").is_none(), "l1 carries no card");
    let sections = outline["outline"]["sections"]
        .as_array()
        .expect("the outline carries its sections");
    assert!(
        !sections.is_empty(),
        "the outline lists the document's sections"
    );
    assert!(
        sections
            .iter()
            .all(|section| section["handle"]["document"]["entry_id"] == json!("spec.brief")),
        "every listed section carries its complete pinned handle"
    );

    let both = expect_ok(
        port.list_scoped_knowledge_entries(&carrier_scope(
            READER,
            MIND,
            json!({ "view_levels": ["l0", "l1"] }),
        ))
        .await,
        "the l0+l1 list",
    );
    let payload = carrier_of(listed(&both, "spec.brief"));
    assert_eq!(payload["layers"], json!(["l0", "l1"]));
    assert!(payload.get("card").is_some() && payload.get("outline").is_some());

    for (label, layers) in [
        ("l2 on a list", json!(["l2"])),
        ("an unknown layer", json!(["l9"])),
    ] {
        match port
            .list_scoped_knowledge_entries(&carrier_scope(
                READER,
                MIND,
                json!({ "view_levels": layers }),
            ))
            .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}");
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason")),
                    Some(&json!("VIEW_LAYER_UNSUPPORTED")),
                    "{label} names the reason"
                );
            }
            SpokeResult::Ok(_) => panic!("{label} must refuse, not be downgraded"),
        }
    }

    // A list serves no span and no single-document ref: an unsupported selection is refused by
    // name rather than silently dropped.
    let handle = handle_of(&collection, "spec.brief", 1, "alpha");
    for (label, carrier) in [
        (
            "a list with span handles",
            json!({ "view_levels": ["l1"], "span_handles": [handle] }),
        ),
        (
            "a list with a document ref",
            json!({ "document_ref": { "collection": collection, "entry_id": "spec.brief" } }),
        ),
    ] {
        match port
            .list_scoped_knowledge_entries(&carrier_scope(READER, MIND, carrier))
            .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}");
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason")),
                    Some(&json!("MEMBER_UNSUPPORTED")),
                    "{label} names the reason"
                );
            }
            SpokeResult::Ok(_) => panic!("{label} must refuse, not be ignored"),
        }
    }
}

/// AC: a get with an L1 outline's handles returns spans whose text hashes to the handle's digest,
/// and a commit between the outline and the hydration leaves the bytes at the pinned version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_get_hydrates_pinned_spans_by_handle() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    // The head is the later version: a handle from the outline of version 1 still reads version 1.
    harness
        .publish(&collection, "spec.rules", &["alpha", "beta"])
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let handle = handle_of(&collection, "spec.rules", 1, "alpha");

    let port = harness.port();
    let entry = expect_ok(
        port.get_scoped_knowledge_entry(
            &carrier_scope(
                READER,
                MIND,
                json!({ "view_levels": ["l2"], "span_handles": [handle] }),
            ),
            "spec.rules",
        )
        .await,
        "the pinned span read",
    );
    let payload = carrier_of(&entry);
    assert_eq!(payload["layers"], json!(["l2"]));
    let span = &payload["spans"][0];
    let text = span["text"].as_str().expect("the span carries text");
    assert!(
        text.contains("alpha"),
        "the pinned version's bytes, not the head's"
    );
    assert_eq!(span["version"], json!(1));
    assert_eq!(
        span["span_digest"].as_str(),
        Some(handle.span_digest.as_str())
    );
    assert_eq!(
        digest_of(text.as_bytes()),
        handle.span_digest,
        "the span's text hashes to the digest it names"
    );

    for (label, carrier, reason) in [
        (
            "l2 without handles",
            json!({ "view_levels": ["l2"] }),
            "SPAN_SELECTION_REQUIRED",
        ),
        (
            "a layer a get does not serve",
            json!({ "view_levels": ["l0"] }),
            "VIEW_LAYER_UNSUPPORTED",
        ),
        (
            "an unknown member",
            json!({ "viewpoint_selector": {} }),
            "MEMBER_UNSUPPORTED",
        ),
    ] {
        match port
            .get_scoped_knowledge_entry(&carrier_scope(READER, MIND, carrier), "spec.rules")
            .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}");
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason")),
                    Some(&json!(reason)),
                    "{label} names the reason"
                );
            }
            SpokeResult::Ok(_) => panic!("{label} must refuse, not be downgraded"),
        }
    }
}

/// AC: `document_ref` makes a shared document reachable from a Mind scope, while an unqualified get
/// still resolves only the primary Mind collection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_qualified_get_resolves_a_shared_document() {
    let harness = Harness::open(&[MIND]).await;
    let primary = collection_of(MIND);
    harness.share(SHARED, MIND).await;
    harness.publish(&primary, "spec.primary", &["alpha"]).await;
    harness.publish(SHARED, "spec.brief", &["alpha"]).await;
    harness.project(&primary).await;
    harness.project(SHARED).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();

    let qualified = carrier_scope(
        READER,
        MIND,
        json!({ "document_ref": { "collection": SHARED, "entry_id": "spec.brief" } }),
    );
    let entry = expect_ok(
        port.get_scoped_knowledge_entry(&qualified, "spec.brief")
            .await,
        "the shared document through its qualified ref",
    );
    assert_eq!(entry.entry_id, "spec.brief");
    assert_eq!(entry.revision, Some(1));

    match port
        .get_scoped_knowledge_entry(&bound_scope(READER, MIND), "spec.brief")
        .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound)
        }
        SpokeResult::Ok(_) => panic!("an unqualified get resolves only the primary collection"),
    }

    let unshared = carrier_scope(
        READER,
        MIND,
        json!({ "document_ref": { "collection": "shared:elsewhere", "entry_id": "spec.brief" } }),
    );
    match port
        .get_scoped_knowledge_entry(&unshared, "spec.brief")
        .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound)
        }
        SpokeResult::Ok(_) => panic!("a collection outside the admitted read set answers absent"),
    }

    let mismatched = carrier_scope(
        READER,
        MIND,
        json!({ "document_ref": { "collection": SHARED, "entry_id": "spec.other" } }),
    );
    match port
        .get_scoped_knowledge_entry(&mismatched, "spec.brief")
        .await
    {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InvalidInput),
        SpokeResult::Ok(_) => panic!("a ref naming another entry is refused, never silently used"),
    }
}

/// AC: `read_container_view` is reachable and bounded: the requested card and child navigation,
/// never a child body, and `l2` refused by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_container_tool_serves_bounded_navigation() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness.publish(&collection, "spec.brief", &["alpha"]).await;
    harness.publish(&collection, "spec.plan", &["alpha"]).await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();

    let both = expect_ok(
        mindcore_runtime::spoke::carrier::read_container_view(
            &port,
            &bound_scope(READER, MIND),
            None,
            "docs",
            &["l0".to_owned(), "l1".to_owned()],
            None,
        )
        .await,
        "the bounded container view",
    );
    assert_eq!(both["layers"], json!(["l0", "l1"]));
    assert_eq!(both["card"]["canonical_path"], json!("docs"));
    assert!(
        both["card"].get("version").is_none(),
        "a container carries no fabricated version"
    );
    let children = both["children"]
        .as_array()
        .expect("the navigation carries its children");
    assert_eq!(
        children
            .iter()
            .map(|child| child["entry_id"].as_str().expect("an id"))
            .collect::<Vec<_>>(),
        vec!["spec.brief", "spec.plan"],
        "direct children only, in canonical order"
    );
    assert!(
        children.iter().all(|child| child.get("body").is_none()),
        "navigation never carries a child body"
    );

    let card_only = expect_ok(
        mindcore_runtime::spoke::carrier::read_container_view(
            &port,
            &bound_scope(READER, MIND),
            None,
            "docs",
            &["l0".to_owned()],
            None,
        )
        .await,
        "the l0-only container view",
    );
    assert_eq!(card_only["layers"], json!(["l0"]));
    assert!(
        card_only.get("children").is_none(),
        "l0 carries no navigation"
    );

    match mindcore_runtime::spoke::carrier::read_container_view(
        &port,
        &bound_scope(READER, MIND),
        None,
        "docs",
        &["l2".to_owned()],
        None,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("reason")),
                Some(&json!("VIEW_LAYER_UNSUPPORTED"))
            );
        }
        SpokeResult::Ok(_) => panic!("a container l2 request is refused by name"),
    }

    let unbound: Scope =
        serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches the schema");
    match mindcore_runtime::spoke::carrier::read_container_view(
        &port,
        &unbound,
        None,
        "docs",
        &["l0".to_owned()],
        None,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
            assert!(reject.details.is_none(), "the refusal names no target");
        }
        SpokeResult::Ok(_) => panic!("a scope without a bound caller is refused"),
    }
}

/// AC: an anchor round-trips — the bytes named by `source_anchor.extensions.mindcore` hydrate and
/// hash to its `span_digest`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_source_anchor_carrier_hydrates_to_its_digest() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness.publish(&collection, "spec.rules", &["alpha"]).await;
    harness.project(&collection).await;
    harness
        .grant(MIND, OWNER, &["knowledge_read", "knowledge_write"])
        .await;
    let handle = handle_of(&collection, "spec.rules", 1, "alpha");
    let anchor = json!({
        "document_ref": { "collection": collection, "entry_id": "spec.rules" },
        "version": handle.version,
        "section_id": handle.section,
        "byte_start": handle.span.start,
        "byte_end": handle.span.end,
        "span_digest": handle.span_digest,
    });
    let entry: KnowledgeEntry = serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": "ke_anchored",
        "entry_type": "note",
        "canonical_name": "the anchored fact",
        "status": "confirmed",
        "body": { "summary": "a fact that names the bytes it came from" },
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": "spec.rules",
            "extensions": { "mindcore": anchor }
        }
    }))
    .expect("the anchored entry matches the wire shape");
    let port = harness.port();
    let scope = bound_scope(OWNER, MIND);
    expect_ok(
        port.put_scoped_knowledge_entry(&scope, entry, None).await,
        "the anchored Fact put",
    );

    let stored = expect_ok(
        port.get_scoped_knowledge_entry(&scope, "ke_anchored").await,
        "the anchored Fact read back",
    );
    let carrier = mindcore_runtime::spoke::carrier::SourceAnchorCarrier::from_entry(&stored)
        .expect("the stored anchor carries the mindcore namespace");
    assert_eq!(carrier.handle().span_digest, handle.span_digest);
    let layered = expect_ok(port.layered_read(&scope).await, "the admitted read");
    let routing = layered.scope(&collection);
    let hydrated = expect_read_ok(
        layered
            .reader()
            .hydrate(Some(&routing), &carrier.handle())
            .await,
        "the anchored bytes",
    );
    assert_eq!(
        digest_of(&hydrated.bytes),
        carrier.span_digest,
        "the anchored bytes hash to the digest the anchor names"
    );
}

/// AC: a hinted list applies the same SPOKE scope predicate to the card and outline it synthesizes
/// as the rows it returns — a document the scope excludes by id or type never gets a card, an
/// outline or an appended document entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_hinted_list_never_hands_out_a_scope_excluded_document() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness.publish(&collection, "spec.brief", &["alpha"]).await;
    harness.publish(&collection, "spec.other", &["alpha"]).await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();
    let hint = json!({ "view_levels": ["l0", "l1"] });

    let mut by_id = carrier_scope(READER, MIND, hint.clone());
    by_id.entry_ids = Some(vec!["spec.brief".to_owned()]);
    let listed = expect_ok(
        port.list_scoped_knowledge_entries(&by_id).await,
        "the entry-id-scoped hinted list",
    );
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["spec.brief"],
        "the excluded document is neither a row nor a synthesized card"
    );
    let payload = carrier_of(&listed[0]);
    assert_eq!(payload["layers"], json!(["l0", "l1"]));
    assert!(
        payload.get("outline").is_some(),
        "the included document keeps its requested outline"
    );

    // The document type is the whole set here: a scope that excludes `spec` excludes every card.
    let mut by_type = carrier_scope(READER, MIND, hint);
    by_type.entry_types = Some(vec!["note".to_owned()]);
    let listed = expect_ok(
        port.list_scoped_knowledge_entries(&by_type).await,
        "the entry-type-scoped hinted list",
    );
    assert!(
        listed
            .iter()
            .all(|entry| entry.entry_id != "spec.brief" && entry.entry_id != "spec.other"),
        "no card or outline survives the type the scope excludes: {:?}",
        listed
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>()
    );
}

/// AC: every span handle must name the document the get reads. A handle for another admitted
/// document — same collection or a shared one — is refused, and its text never travels under the
/// allowed entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_span_handle_must_name_the_get_document() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness.share(SHARED, MIND).await;
    harness
        .publish(&collection, "spec.allowed", &["alpha"])
        .await;
    harness.publish(&collection, "spec.other", &["beta"]).await;
    harness.publish(SHARED, "spec.shared", &["gamma"]).await;
    harness.project(&collection).await;
    harness.project(SHARED).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();

    for (label, handle) in [
        (
            "a sibling document in the same collection",
            handle_of(&collection, "spec.other", 1, "beta"),
        ),
        (
            "a document in another admitted collection",
            handle_of(SHARED, "spec.shared", 1, "gamma"),
        ),
    ] {
        let scope = carrier_scope(READER, MIND, json!({ "span_handles": [handle.clone()] }));
        match port
            .get_scoped_knowledge_entry(&scope, "spec.allowed")
            .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}");
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason")),
                    Some(&json!("SPAN_HANDLE_MISMATCH")),
                    "{label} names the reason"
                );
            }
            SpokeResult::Ok(entry) => panic!(
                "{label} must refuse, not answer another document's text: {:?}",
                entry.extensions
            ),
        }
    }

    // The same document's own handle still serves: the guard is exact, not a blanket refusal.
    let own = handle_of(&collection, "spec.allowed", 1, "alpha");
    let scope = carrier_scope(READER, MIND, json!({ "span_handles": [own] }));
    let entry = expect_ok(
        port.get_scoped_knowledge_entry(&scope, "spec.allowed")
            .await,
        "the document's own pinned span",
    );
    let payload = carrier_of(&entry);
    assert_eq!(
        payload["spans"][0]["document_ref"]["entry_id"],
        json!("spec.allowed")
    );
    assert!(payload["spans"][0]["text"]
        .as_str()
        .expect("span text")
        .contains("alpha"));
}

/// AC: one shared document version resolves through search, hydration, a qualified get and the
/// qualified history read — every endpoint names the same collection, entry and version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_shared_version_resolves_through_search_get_hydration_and_history() {
    let harness = Harness::open(&[MIND]).await;
    let primary = collection_of(MIND);
    harness.share(SHARED, MIND).await;
    harness.publish(&primary, "spec.primary", &["alpha"]).await;
    harness.publish(SHARED, "spec.brief", &["beta"]).await;
    harness.project(&primary).await;
    harness.project(SHARED).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();
    let scope = bound_scope(READER, MIND);

    let layered = expect_ok(port.layered_read(&scope).await, "the layered read");
    let reader = layered.reader();
    let read_scope = layered.scope(SHARED);

    let hits = expect_read_ok(
        reader.search(Some(&read_scope), "beta", 10).await,
        "the shared search",
    );
    let hit = hits
        .iter()
        .find(|hit| hit.handle.document.entry_id == "spec.brief")
        .expect("the shared document ranks");
    assert_eq!(hit.handle.document.collection, SHARED);
    assert_eq!(hit.handle.version, 1, "the search names the pinned version");

    let hydrated = expect_read_ok(
        reader.hydrate(Some(&read_scope), &hit.handle).await,
        "the hydration",
    );
    assert_eq!(hydrated.handle.version, 1);
    assert_eq!(
        digest_of(&hydrated.bytes),
        hit.handle.span_digest,
        "the hydrated bytes hash to the pinned handle"
    );

    let qualified = carrier_scope(
        READER,
        MIND,
        json!({ "document_ref": { "collection": SHARED, "entry_id": "spec.brief" } }),
    );
    let entry = expect_ok(
        port.get_scoped_knowledge_entry(&qualified, "spec.brief")
            .await,
        "the qualified get",
    );
    assert_eq!(entry.revision, Some(1));

    let history = mindcore_runtime::spoke::MindHistoryReads::new(
        Arc::clone(&harness.authorities),
        Arc::clone(&harness.repos),
    );
    let principal: spoke_schemas::Principal = serde_json::from_value(json!({
        "principal_id": READER,
        "extensions": { "mindcore": { "tenant": TENANT } }
    }))
    .expect("principal JSON matches the schema");
    let replayed = expect_ok(
        history
            .history(
                &principal,
                &scope,
                &DocumentRef {
                    collection: SHARED.to_owned(),
                    entry_id: "spec.brief".to_owned(),
                },
                1,
            )
            .await,
        "the qualified history",
    );
    assert_eq!(replayed.version.version, 1);
    assert_eq!(
        digest_of(&replayed.bytes),
        digest_of(&bytes("spec.brief", "beta")),
        "the history replays the same shared version the search and hydration named"
    );

    // The unqualified history stays the primary-Mind path: the shared id is absent there.
    match history
        .history(
            &principal,
            &scope,
            &DocumentRef {
                collection: primary.clone(),
                entry_id: "spec.brief".to_owned(),
            },
            1,
        )
        .await
    {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::NotFound),
        SpokeResult::Ok(_) => {
            panic!("the unqualified history resolves only the primary collection")
        }
    }
}

/// The entry ids a container view returned, in page order.
fn container_children(view: &Value) -> Vec<String> {
    view["children"]
        .as_array()
        .expect("a children array")
        .iter()
        .map(|child| child["entry_id"].as_str().expect("an entry id").to_owned())
        .collect()
}

/// The document outline a list attached to one entry.
fn outline_of(entries: &[KnowledgeEntry], entry_id: &str) -> Value {
    carrier_of(listed(entries, entry_id))
        .get("outline")
        .cloned()
        .unwrap_or_else(|| panic!("{entry_id} carries no outline"))
}

/// QC1-03: a truncated outline's continuation is wire-consumable: the list accepts the cursor
/// bound to the document and its pinned version, and resumes at later handles of that version.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_truncated_outline_resumes_at_the_pinned_version() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    let mut body = String::from(
        "---\ncanonical_path: docs/spec.big.md\nsummary: the big document\n---\n\n# Big\n",
    );
    for index in 0..100 {
        body.push_str(&format!(
            "\n## s{index} {{#s{index} kind=rule}}\n\nkeep {index} days.\n"
        ));
    }
    harness
        .publish_body(&collection, "spec.big", body.as_bytes())
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();

    let first = expect_ok(
        port.list_scoped_knowledge_entries(&carrier_scope(
            READER,
            MIND,
            json!({ "view_levels": ["l1"] }),
        ))
        .await,
        "the first list",
    );
    let outline = outline_of(&first, "spec.big");
    assert_eq!(outline["truncated"], json!(true));
    // The version the server advertises is the one a client continues; the test uses that value,
    // not a hardcoded version.
    let advertised = listed(&first, "spec.big")
        .revision
        .expect("the served item advertises its version");
    let after = outline["continuation"]
        .as_u64()
        .expect("a truncated outline carries a continuation");
    let first_positions: Vec<u64> = outline["sections"]
        .as_array()
        .expect("sections")
        .iter()
        .map(|section| section["position"].as_u64().expect("a position"))
        .collect();
    assert!(!first_positions.is_empty());

    // The head advances between the page and the resume: the cursor must continue the pinned
    // version, never silently answer the new head's first page.
    // The new head renames the document and changes its summary and tags. A resume of the
    // advertised version must describe that version, never the head it no longer is.
    let next_body = "---\ncanonical_path: docs/spec.big.new.md\nsummary: the new head\n\
                     tags: [new]\n---\n\n# Big\n\n## fresh {#fresh kind=policy}\n\nkeep 0 days.\n";
    harness
        .publish_update_bytes(&collection, "spec.big", advertised, next_body.as_bytes())
        .await;
    harness.project(&collection).await;

    let resumed = expect_ok(
        port.list_scoped_knowledge_entries(&carrier_scope(
            READER,
            MIND,
            json!({
                "view_levels": ["l1"],
                "outline_cursor": {
                    "document_ref": { "collection": collection, "entry_id": "spec.big" },
                    "version": advertised,
                    "after": after,
                }
            }),
        ))
        .await,
        "the resumed list",
    );
    let outline = outline_of(&resumed, "spec.big");
    let sections = outline["sections"].as_array().expect("resumed sections");
    assert!(
        !sections.is_empty(),
        "the continuation yields later handles"
    );
    assert_eq!(
        sections[0]["position"].as_u64(),
        Some(after),
        "the resume starts at the continuation position"
    );
    assert!(
        sections
            .iter()
            .all(|section| section["handle"]["version"] == json!(advertised)),
        "every resumed handle stays on the pinned version"
    );
    let resumed_item = listed(&resumed, "spec.big");
    assert_eq!(
        resumed_item.revision,
        Some(advertised),
        "the first continuation's item stays on the pinned version"
    );
    assert_eq!(
        resumed_item.canonical_name.as_str(),
        "docs/spec.big.md",
        "the first continuation names the pinned version, not the head's renamed path"
    );
    assert_eq!(
        resumed_item.body.summary.as_deref(),
        Some("the big document"),
        "the first continuation carries the pinned version's summary"
    );
    assert!(
        resumed_item.body.tags.is_empty(),
        "the first continuation carries the pinned version's tags, not the head's"
    );

    let layered = expect_ok(
        port.layered_read(&bound_scope(READER, MIND)).await,
        "the layered read",
    );
    let handle: mindcore_spi::knowledge::SectionHandle =
        serde_json::from_value(sections[0]["handle"].clone()).expect("the resumed handle");
    let hydrated = expect_read_ok(
        layered
            .reader()
            .hydrate(Some(&layered.scope(&collection)), &handle)
            .await,
        "the resumed hydration",
    );
    assert_eq!(hydrated.handle.version, advertised);
    assert!(
        String::from_utf8_lossy(&hydrated.bytes).contains("keep"),
        "the resumed handle hydrates the pinned section's text"
    );

    // A second continuation keeps the same pinned version and advances again.
    if let Some(next) = outline["continuation"].as_u64() {
        let third = expect_ok(
            port.list_scoped_knowledge_entries(&carrier_scope(
                READER,
                MIND,
                json!({
                    "view_levels": ["l1"],
                    "outline_cursor": {
                        "document_ref": { "collection": collection, "entry_id": "spec.big" },
                        "version": advertised,
                        "after": next,
                    }
                }),
            ))
            .await,
            "the successive continuation",
        );
        let outline = outline_of(&third, "spec.big");
        let sections = outline["sections"].as_array().expect("successive sections");
        assert_eq!(
            sections[0]["position"].as_u64(),
            Some(next),
            "the successive resume starts where the previous page ended"
        );
        assert!(
            sections
                .iter()
                .all(|section| section["handle"]["version"] == json!(advertised)),
            "the successive page stays on the pinned version"
        );
        assert_eq!(listed(&third, "spec.big").revision, Some(advertised));
    }

    // The card describes the head and the outline the pin: one answer cannot carry both.
    let mixed = port
        .list_scoped_knowledge_entries(&carrier_scope(
            READER,
            MIND,
            json!({
                "view_levels": ["l0", "l1"],
                "outline_cursor": {
                    "document_ref": { "collection": collection, "entry_id": "spec.big" },
                    "version": advertised,
                    "after": after,
                }
            }),
        ))
        .await;
    match mixed {
        SpokeResult::Reject(reject) => assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some("OUTLINE_CURSOR_MIXED_SELECTION")
        ),
        SpokeResult::Ok(_) => panic!("a cursor with l0 must refuse the mixed selection"),
    }
}

/// QC1-08: a reprojection between the container's reads never mixes one page's snapshot: every
/// answer is internally consistent (or explicitly stale), never a card from one projection with
/// rows from another.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reprojection_never_mixes_one_container_page() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    for entry in ["spec.a", "spec.b"] {
        harness.publish(&collection, entry, &["one"]).await;
    }
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    let port = harness.port();
    let scope = bound_scope(READER, MIND);

    let writer = async {
        for round in 0..20 {
            harness
                .publish_update(&collection, "spec.a", round + 1, "x")
                .await;
            harness
                .publish_update(&collection, "spec.b", round + 1, "y")
                .await;
            harness.project(&collection).await;
        }
    };
    let reader = async {
        for _ in 0..200 {
            let served = expect_ok(port.layered_read(&scope).await, "the layered read");
            match served.container(&collection, "docs", None, B_L1).await {
                Ok(page) => {
                    assert_eq!(
                        page.children.len() + page.omitted,
                        page.card.children as usize,
                        "children and omitted describe the card's one snapshot"
                    );
                    assert_eq!(
                        page.truncated,
                        page.omitted > 0,
                        "truncation and omission agree"
                    );
                    assert_eq!(
                        page.continuation.is_some(),
                        page.truncated && !page.children.is_empty(),
                        "only a non-empty truncated page carries a cursor"
                    );
                }
                // A projection that moves before the snapshot is explicitly stale, never mixed.
                Err(mindcore_spi::knowledge::KnowledgeError::ViewStale) => {}
                Err(error) => panic!("the container read: {error:?}"),
            }
        }
    };
    tokio::join!(writer, reader);
}
