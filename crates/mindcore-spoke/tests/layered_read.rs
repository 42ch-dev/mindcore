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

use serde_json::json;
use sqlx::SqlitePool;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_knowledge::CanonicalCompiler;
use mindcore_spi::knowledge::{
    AdmittedReadBinding, Compiler, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError,
    ReadBinding, SectionHandle, StageRequest,
};
use mindcore_spoke::entry::catchup::catch_up_collection;
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::{
    MindKnowledgePort, ProjectionReadBinding, ServedLayeredRead, SqliteReadAdmission,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{bind_caller, MindStore, RoutedKnowledgeStore, TenantAuthorities, TenantDb};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Scope;

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const SECOND_MIND: &str = "spc_ash";
const THIRD_MIND: &str = "spc_hollow";
const OWNER: &str = "p_wren";
const READER: &str = "p_reader";
const STRANGER: &str = "p_stranger";
const SHARED: &str = "shared:design";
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
    pool: SqlitePool,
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
        let database = authority.directory.join("authority.sqlite3");
        let mind_store = MindStore::open(&database).await.expect("a migrated store");
        for mind in minds {
            let mut tx = mind_store.pool().begin().await.expect("begin");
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
        }
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        Self {
            _dir: dir,
            authorities,
            repos,
            pool: mind_store.pool(),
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
        .execute(&self.pool)
        .await
        .expect("seed the grant");
    }

    async fn share(&self, collection: &str, space: &str) {
        sqlx::query("INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)")
            .bind(collection)
            .bind(space)
            .execute(&self.pool)
            .await
            .expect("seed the shared read row");
    }

    /// Publish `versions` ascending revisions of one document through the store.
    async fn publish(&self, collection: &str, entry_id: &str, versions: &[&str]) {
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

    async fn project(&self, collection: &str) {
        expect_ok(
            catch_up_collection(&self.pool, self.store.as_ref(), collection).await,
            "the projection walk",
        );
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
    let admission = SqliteReadAdmission::new(harness.pool.clone(), STRANGER);
    let binding = ProjectionReadBinding::new(
        harness.pool.clone(),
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
    .execute(&harness.pool)
    .await
    .expect("seed the other space's grant");
    let refused = expect_refused(
        port.layered_read(&bound_scope(READER, MIND)).await,
        "a grant in another space",
    );
    assert_fixed_refusal(&refused, "no scope is inferred from the grant");
}

/// AC: a revocation between admission and release stops the frame, through the same evaluation the
/// admission ran.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revocation_between_admission_and_release_stops_the_frame() {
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
        .execute(&harness.pool)
        .await
        .expect("revoke the grant");

    match served.release(&frame).await {
        Err(KnowledgeError::CapabilityUnavailable("knowledge_read")) => {}
        other => panic!("the revocation must stop the frame: {other:?}"),
    }
}

/// AC: the same shared container under two Mind scopes returns each scope's admitted child subset,
/// and a missing scope is refused with no default.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_mind_scopes_read_their_own_admitted_subsets_of_one_shared_container() {
    let harness = Harness::open(&[MIND, SECOND_MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.wren", &["alpha"])
        .await;
    harness
        .publish(&collection_of(SECOND_MIND), "spec.ash", &["beta"])
        .await;
    harness.publish(SHARED, "spec.brief", &["gamma"]).await;
    for collection in [
        collection_of(MIND),
        collection_of(SECOND_MIND),
        SHARED.to_owned(),
    ] {
        harness.project(&collection).await;
    }
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    harness
        .grant(SECOND_MIND, READER, &["knowledge_read"])
        .await;
    // Only the first Mind is granted the shared container.
    harness.share(SHARED, MIND).await;
    let port = harness.port();

    let wren = expect_ok(
        port.layered_read(&bound_scope(READER, MIND)).await,
        "the first Mind's read",
    );
    let ash = expect_ok(
        port.layered_read(&bound_scope(READER, SECOND_MIND)).await,
        "the second Mind's read",
    );
    let wren_hits = expect_read_ok(
        wren.reader()
            .search(Some(&wren.scope(&collection_of(MIND))), "keep", 10)
            .await,
        "the first Mind's search",
    );
    assert_eq!(
        hit_addresses(&wren_hits),
        vec![
            format!("{}/spec.wren#rule", collection_of(MIND)),
            format!("{SHARED}/spec.brief#rule"),
        ],
        "the granted Mind reads its own document and the shared child"
    );

    let ash_hits = expect_read_ok(
        ash.reader()
            .search(Some(&ash.scope(&collection_of(SECOND_MIND))), "keep", 10)
            .await,
        "the second Mind's search",
    );
    assert_eq!(
        hit_addresses(&ash_hits),
        vec![format!("{}/spec.ash#rule", collection_of(SECOND_MIND))],
        "the same shared container contributes nothing to a Mind with no row for it"
    );

    let missing = wren
        .reader()
        .search(None, "keep", 10)
        .await
        .expect_err("a missing scope reaches no provider");
    match missing {
        KnowledgeError::InvalidDocument(message) => {
            assert_eq!(message, "missing read scope", "the refusal names the cause")
        }
        other => panic!("a missing scope must be refused with no default: {other:?}"),
    }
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
        .fetch_one(&harness.pool)
        .await
        .expect("the container cache count");
    assert_eq!(cached, 0, "no served read prewarms a container view");
}

/// AC: L0 and L1 bytes are identical across independent reads. Two separately opened store handles
/// and two separate tasks read the same pinned handle; the answer is byte-identical. (A second
/// process or host is not exercised in this unit test.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l0_and_l1_bytes_are_identical_across_two_independent_reads() {
    let harness = Harness::open(&[MIND]).await;
    harness
        .publish(&collection_of(MIND), "spec.rules", &["alpha"])
        .await;
    harness.project(&collection_of(MIND)).await;
    let path = harness.authority().repo_path.clone();
    let handle = handle_of(&collection_of(MIND), "spec.rules", 1, "alpha");

    let first_store = Arc::new(GitDocumentStore::open(&path).expect("the first store handle"));
    let second_store = Arc::new(GitDocumentStore::open(&path).expect("the second store handle"));
    let first = {
        let store = Arc::clone(&first_store);
        let handle = handle.clone();
        tokio::spawn(async move {
            let binding =
                mindcore_spi::knowledge::MemoryReadBinding::new(store, Arc::new(CanonicalCompiler));
            binding
                .hydrate(
                    &mindcore_spi::knowledge::ReadScope {
                        mind: MIND.to_owned(),
                        collection: collection_of(MIND),
                    },
                    &handle,
                )
                .await
        })
    };
    let second = {
        let store = Arc::clone(&second_store);
        let handle = handle.clone();
        tokio::spawn(async move {
            let binding =
                mindcore_spi::knowledge::MemoryReadBinding::new(store, Arc::new(CanonicalCompiler));
            binding
                .hydrate(
                    &mindcore_spi::knowledge::ReadScope {
                        mind: MIND.to_owned(),
                        collection: collection_of(MIND),
                    },
                    &handle,
                )
                .await
        })
    };
    let first = expect_read_ok(
        first.await.expect("the first read"),
        "the first process-local read",
    );
    let second = expect_read_ok(
        second.await.expect("the second read"),
        "the second process-local read",
    );
    assert_eq!(first.bytes, second.bytes, "L0 bytes are identical");
    assert_eq!(
        first.handle, second.handle,
        "the L1 handle is identical for the same pinned version"
    );
    let first_bytes = CanonicalCompiler
        .compile(&bytes("spec.rules", "alpha"))
        .expect("the fixture compiles");
    let second_bytes = CanonicalCompiler
        .compile(&bytes("spec.rules", "alpha"))
        .expect("the fixture compiles again");
    assert_eq!(
        first_bytes.sections, second_bytes.sections,
        "the L1 outline is a deterministic function of the pinned bytes"
    );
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
