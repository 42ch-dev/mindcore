//! The served cold path: history, log and diff keyed by document and version, admitted under the
//! Mind scope's read set and the document's own disclosure record
//! (`2026-11-27-layered-knowledge-retrieval.md` L3, `knowledge-layered-read-contract.md`).
//!
//! The fixture drives the production face over a real tenant authority database and a real bare
//! document repository: documents are published through the store, projected through the tenant
//! walk, and every read goes through [`MindHistoryReads`] — the same entry an in-process caller
//! uses.

use std::sync::Arc;

use mindcore_sqlite::ConnectionHandle;
use serde_json::json;
use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::catchup::catch_up_collection;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{MindHistoryReads, MindKnowledgePort};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion, StageRequest};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{MindStore, RoutedKnowledgeStore, TenantAuthorities};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{KnowledgeEntry, Principal, Scope};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const SECOND_MIND: &str = "spc_ash";
const OWNER: &str = "p_wren";
const READER: &str = "p_reader";
const SHARED: &str = "shared:design";
const NOW: &str = "2026-12-04T09:00:00.000Z";

/// One canonical document whose `marker` revision keeps a token no later revision carries, so a
/// historical blob reaching the ranked surface would be visible in a hit and not only in a count.
fn first_bytes() -> Vec<u8> {
    "---\ncanonical_path: docs/guide.md\nsummary: the first revision\n---\n\n# guide\n\n\
     ## rule {#rule kind=policy}\n\nkeep alphaword days.\n"
        .as_bytes()
        .to_vec()
}

/// The second revision: `alphaword` is gone and one heading is new, so the diff has a delta.
fn second_bytes() -> Vec<u8> {
    "---\ncanonical_path: docs/guide.md\nsummary: the second revision\n---\n\n# guide\n\n\
     ## rule {#rule kind=policy}\n\nkeep betaword days.\n\n\
     ## extra {#extra kind=policy}\n\nan added section.\n"
        .as_bytes()
        .to_vec()
}

/// A document of the same id at the same version, published in another collection.
fn shared_bytes() -> Vec<u8> {
    "---\ncanonical_path: docs/guide.md\nsummary: the shared revision\n---\n\n# guide\n\n\
     ## rule {#rule kind=policy}\n\nkeep omegaword days.\n"
        .as_bytes()
        .to_vec()
}

struct Harness {
    _dir: TempDir,
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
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
        let database = authority.directory.join("authority.sqlite3");
        let mind_store = MindStore::open(&database).await.expect("a migrated store");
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
        }
        Self {
            _dir: dir,
            repos: Arc::new(TenantRepos::new(Arc::clone(&authorities))),
            authorities,
            connection: mind_store.connection(),
            store,
        }
    }

    /// The served cold path over this harness's authority and document caches.
    fn reads(&self) -> MindHistoryReads {
        MindHistoryReads::new(Arc::clone(&self.authorities), Arc::clone(&self.repos))
    }

    /// The served layered read, for the one assertion about the ranked surface.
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
        grant_in(&self.connection, space, principal, capabilities).await;
    }

    async fn share(&self, collection: &str, space: &str) {
        share_in(&self.connection, collection, space).await;
    }

    /// One tenant's document store, from this harness's own repository cache.
    async fn store_of(&self, tenant: &str) -> Arc<GitDocumentStore> {
        expect_ok(self.repos.for_tenant(tenant).await, "a tenant repository")
    }

    /// Publish one document's head from explicit bytes, with the plain disclosure record.
    async fn publish(&self, collection: &str, entry_id: &str, body: &[u8]) {
        publish_body(&self.store, collection, entry_id, body).await;
    }

    /// One live entry row for a document: its disclosure record. `disclosure`/`owner` are `None`
    /// for the ordinary shared declaration.
    async fn seed_entry(
        &self,
        collection: &str,
        entry_id: &str,
        disclosure: Option<&str>,
        owner: Option<&str>,
    ) {
        seed_entry_in(&self.connection, collection, entry_id, disclosure, owner).await;
    }

    async fn project(&self, collection: &str) {
        project_in(&self.connection, &self.store, collection).await;
    }
}

/// Publish one document's head from explicit bytes through `store`.
async fn publish_body(store: &GitDocumentStore, collection: &str, entry_id: &str, body: &[u8]) {
    let document = DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    };
    let attempt = store.begin_attempt().await.expect("an attempt");
    let head = store.head(&document).await.expect("the document head");
    let staged = store
        .stage(StageRequest {
            document: &document,
            path: &format!("docs/{entry_id}.md"),
            bytes: body,
            expected_base: head.map(|head| head.version),
            attempt: &attempt,
        })
        .await
        .expect("a staged document");
    store
        .publish(&attempt, &staged)
        .await
        .expect("a published head");
}

/// One live entry row in `connection`: the document's disclosure record. `disclosure`/`owner` are `None`
/// for the ordinary shared declaration.
async fn seed_entry_in(
    connection: &ConnectionHandle,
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
    let mut lease = connection.acquire().await.expect("the tenant's connection");
    let mut tx = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the entry row");
    expect_ok(
        mindcore_sqlite::write_entry(&mut tx, collection, entry, None).await,
        "the document's disclosure record",
    );
    tx.commit().await.expect("commit the entry row");
    drop(lease);
}

/// One live grant row in `connection`.
async fn grant_in(
    connection: &ConnectionHandle,
    space: &str,
    principal: &str,
    capabilities: &[&str],
) {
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
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("seed the grant");
}

/// One shared-collection read row in `connection`.
async fn share_in(connection: &ConnectionHandle, collection: &str, space: &str) {
    sqlx::query("INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)")
        .bind(collection)
        .bind(space)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("seed the shared read row");
}

/// Retire one document's disclosure record: the row stays, its liveness marker moves, exactly as a
/// revocation leaves it.
async fn retire_in(connection: &ConnectionHandle, collection: &str, entry_id: &str) {
    sqlx::query(
        "UPDATE knowledge_entries SET revoked_at = ? WHERE collection = ? AND entry_id = ?",
    )
    .bind(NOW)
    .bind(collection)
    .bind(entry_id)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .expect("retire the disclosure record");
}

/// Project one collection through the tenant walk.
async fn project_in(connection: &ConnectionHandle, store: &GitDocumentStore, collection: &str) {
    expect_ok(
        catch_up_collection(connection, store, collection).await,
        "the projection walk",
    );
}

fn collection_of(mind: &str) -> String {
    knowledge_collection_of(&MindId::new(mind))
}

fn scope_of(mind: &str) -> Scope {
    serde_json::from_value(json!({ "scope_id": mind })).expect("scope JSON matches the schema")
}

/// The scope the served layered read is driven with: the caller's binding is what its face admits
/// from, and the history path takes its caller from the `Principal` instead.
fn bound_scope(principal_id: &str, mind: &str) -> Scope {
    let mut scope = scope_of(mind);
    mindcore_sqlite::bind_caller(&mut scope, principal_id, TENANT, "1733328000000000000-1");
    scope
}

fn principal_of(principal_id: &str) -> Principal {
    principal_in(TENANT, principal_id)
}

fn principal_in(tenant: &str, principal_id: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": principal_id,
        "extensions": { "mindcore": { "tenant": tenant } },
    }))
    .expect("principal JSON matches the schema")
}

/// One scope carrying an extra selection the knowledge face does not serve.
fn scope_with(selection: serde_json::Value) -> Scope {
    let mut value = serde_json::to_value(scope_of(MIND)).expect("scope serializes");
    value
        .as_object_mut()
        .expect("scope object")
        .extend(selection.as_object().expect("selection object").clone());
    serde_json::from_value(value).expect("scope JSON matches the schema")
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

fn document(collection: &str, entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    }
}

fn version(document: &DocumentRef, version: u64) -> DocumentVersion {
    DocumentVersion {
        document: document.clone(),
        version,
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn expect_refused<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
        SpokeResult::Reject(reject) => reject,
    }
}

fn assert_absent(reject: &SpokeReject, context: &str) {
    assert_eq!(
        reject.code,
        SpokeRejectCode::NotFound,
        "{context}: the one absence: {reject:?}"
    );
    assert!(
        reject.details.is_none(),
        "{context}: the absence carries no details: {reject:?}"
    );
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
    assert!(
        reject.details.is_none(),
        "{context}: the refusal carries no details: {reject:?}"
    );
}

/// History, log and diff are the cold path: keyed by document and version, replaying a version the
/// ranked surface no longer holds, and never putting a historical blob back into it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_log_and_diff_replay_versions_the_ranked_surface_does_not_hold() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.guide", &first_bytes())
        .await;
    harness
        .publish(&collection, "spec.guide", &second_bytes())
        .await;
    harness
        .seed_entry(&collection, "spec.guide", None, None)
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    // The projection holds the head only: the first revision's own token ranks nowhere.
    let served = expect_ok(
        harness
            .port()
            .layered_read(&bound_scope(READER, MIND))
            .await,
        "the admitted layered read",
    );
    let read_scope = served.scope(&collection);
    let stale = served
        .reader()
        .search(Some(&read_scope), "alphaword", 10)
        .await
        .expect("the admitted search");
    assert!(
        stale.is_empty(),
        "no historical blob takes a rank slot: {stale:?}"
    );
    let current = served
        .reader()
        .search(Some(&read_scope), "betaword", 10)
        .await
        .expect("the admitted search");
    assert_eq!(current.len(), 1, "the head still ranks");

    let reads = harness.reads();
    let principal = principal_of(READER);
    let scope = scope_of(MIND);
    let guide = document(&collection, "spec.guide");

    let first = expect_ok(
        reads.history(&principal, &scope, &guide, 1).await,
        "the first revision",
    );
    assert_eq!(first.version, version(&guide, 1));
    assert!(!first.deleted, "a live revision is not a tombstone");
    assert_eq!(
        String::from_utf8_lossy(&first.bytes),
        String::from_utf8_lossy(&first_bytes()),
        "the history path replays the version the index dropped"
    );

    let log = expect_ok(
        reads
            .log(&principal, &scope, &version(&guide, 1), &version(&guide, 2))
            .await,
        "the version log",
    );
    assert_eq!(
        log.iter().map(|entry| entry.version).collect::<Vec<_>>(),
        vec![1, 2],
        "oldest first, inclusive of the newer endpoint"
    );

    let diff = expect_ok(
        reads
            .diff(&principal, &scope, &version(&guide, 1), &version(&guide, 2))
            .await,
        "the version diff",
    );
    assert_eq!(
        diff.added_sections,
        vec!["extra {#extra kind=policy}".to_owned()],
        "the new heading is the delta"
    );
    assert!(
        diff.removed_sections.is_empty(),
        "nothing was removed: {diff:?}"
    );

    // After the cold reads, the projection and both lexical indexes are exactly what the head
    // wrote: a replay, a log and a diff moved no head and added no row.
    let projected: i64 =
        sqlx::query_scalar("SELECT version FROM documents WHERE collection = ? AND entry_id = ?")
            .bind(&collection)
            .bind("spec.guide")
            .fetch_one(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the projected version");
    assert_eq!(projected, 2, "a cold read moved no head");

    let document_tokens: Vec<String> = sqlx::query_scalar(
        "SELECT tokens FROM document_index WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.guide")
    .fetch_all(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the document index row");
    assert_eq!(
        document_tokens.len(),
        1,
        "the lexical index holds the head only"
    );
    assert!(
        document_tokens[0].contains("second") && !document_tokens[0].contains("alphaword"),
        "the head's front matter is the only document-level lexical input: {}",
        document_tokens[0]
    );

    let section_text: Vec<String> =
        sqlx::query_scalar("SELECT text FROM section_index WHERE collection = ? AND entry_id = ?")
            .bind(&collection)
            .bind("spec.guide")
            .fetch_all(
                &mut *harness
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the section index rows");
    assert_eq!(section_text.len(), 2, "the head's two sections");
    assert!(
        section_text.iter().all(|text| !text.contains("alphaword")),
        "no historical section text is indexed: {section_text:?}"
    );
    assert!(
        section_text.iter().any(|text| text.contains("betaword")),
        "the head's section text is indexed: {section_text:?}"
    );

    // The ranked surface is the same answer it was before the cold reads, for the dropped token
    // and for the head's own.
    let stale_after = served
        .reader()
        .search(Some(&read_scope), "alphaword", 10)
        .await
        .expect("the admitted search after the cold reads");
    assert!(
        stale_after.is_empty(),
        "the cold reads put nothing back into rank: {stale_after:?}"
    );
    let head_after = served
        .reader()
        .search(Some(&read_scope), "betaword", 10)
        .await
        .expect("the admitted search after the cold reads");
    assert_eq!(
        hit_addresses(&head_after),
        hit_addresses(&current),
        "the head's rank is unchanged by the cold reads"
    );
}

/// The qualified read keys on `document_ref`: the same id at the same version in the primary and in
/// a shared collection replays each collection's own history, and a Mind that holds no read row for
/// the shared collection answers the one absence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_id_and_version_in_two_collections_replays_its_own_history() {
    let harness = Harness::open(&[MIND, SECOND_MIND]).await;
    let primary = collection_of(MIND);
    harness
        .publish(&primary, "spec.guide", &first_bytes())
        .await;
    harness.seed_entry(&primary, "spec.guide", None, None).await;
    harness.publish(SHARED, "spec.guide", &shared_bytes()).await;
    harness.seed_entry(SHARED, "spec.guide", None, None).await;
    harness.project(&primary).await;
    harness.project(SHARED).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;
    harness
        .grant(SECOND_MIND, READER, &["knowledge_read"])
        .await;

    let reads = harness.reads();
    let principal = principal_of(READER);
    let own = document(&primary, "spec.guide");
    let shared = document(SHARED, "spec.guide");

    assert_absent(
        &expect_refused(
            reads.history(&principal, &scope_of(MIND), &shared, 1).await,
            "a shared collection outside the read set",
        ),
        "a shared collection outside the read set",
    );
    assert_absent(
        &expect_refused(
            reads
                .history(&principal, &scope_of(SECOND_MIND), &own, 1)
                .await,
            "another Mind's primary collection",
        ),
        "another Mind's primary collection",
    );

    harness.share(SHARED, MIND).await;

    let mine = expect_ok(
        reads.history(&principal, &scope_of(MIND), &own, 1).await,
        "the primary history",
    );
    assert!(
        String::from_utf8_lossy(&mine.bytes).contains("alphaword"),
        "the primary collection replays its own bytes"
    );
    let theirs = expect_ok(
        reads.history(&principal, &scope_of(MIND), &shared, 1).await,
        "the shared history",
    );
    assert!(
        String::from_utf8_lossy(&theirs.bytes).contains("omegaword"),
        "the shared collection replays its own bytes, not the primary's"
    );

    let shared_log = expect_ok(
        reads
            .log(
                &principal,
                &scope_of(MIND),
                &version(&shared, 1),
                &version(&shared, 1),
            )
            .await,
        "the shared log",
    );
    let own_log = expect_ok(
        reads
            .log(
                &principal,
                &scope_of(MIND),
                &version(&own, 1),
                &version(&own, 1),
            )
            .await,
        "the primary log",
    );
    assert_eq!(shared_log.len(), 1);
    assert_eq!(own_log.len(), 1);
    assert_ne!(
        shared_log[0].commit, own_log[0].commit,
        "same id and version, two different histories"
    );

    // A Mind that holds no read row for the shared collection still answers absence.
    assert_absent(
        &expect_refused(
            reads
                .history(&principal, &scope_of(SECOND_MIND), &shared, 1)
                .await,
            "the second Mind's read set",
        ),
        "the second Mind's read set",
    );
}

/// A diff admits both endpoints before either is read: a hidden side answers the one absence
/// rather than disclosing the visible side, and two admitted documents are the caller's input
/// error, never a partial diff.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_diff_requires_both_versions_visible() {
    let harness = Harness::open(&[MIND]).await;
    let primary = collection_of(MIND);
    harness
        .publish(&primary, "spec.guide", &first_bytes())
        .await;
    harness.seed_entry(&primary, "spec.guide", None, None).await;
    harness.publish(SHARED, "spec.guide", &shared_bytes()).await;
    harness.seed_entry(SHARED, "spec.guide", None, None).await;
    harness.project(&primary).await;
    harness.project(SHARED).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    let reads = harness.reads();
    let principal = principal_of(READER);
    let scope = scope_of(MIND);
    let own = version(&document(&primary, "spec.guide"), 1);
    let hidden = version(&document(SHARED, "spec.guide"), 1);

    for (from, to, context) in [
        (&own, &hidden, "a hidden newer side"),
        (&hidden, &own, "a hidden older side"),
    ] {
        assert_absent(
            &expect_refused(reads.diff(&principal, &scope, from, to).await, context),
            context,
        );
        // A log names both endpoints too, so a hidden one is the same absence and never the
        // visible endpoint's version list.
        assert_absent(
            &expect_refused(
                reads.log(&principal, &scope, from, to).await,
                "a log across a hidden endpoint",
            ),
            "a log across a hidden endpoint",
        );
    }

    harness.share(SHARED, MIND).await;

    let crossed = expect_refused(
        reads.diff(&principal, &scope, &own, &hidden).await,
        "two admitted documents",
    );
    assert_eq!(
        crossed.code,
        SpokeRejectCode::InvalidInput,
        "two documents are one diff's invalid input: {crossed:?}"
    );
    let crossed_log = expect_refused(
        reads.log(&principal, &scope, &own, &hidden).await,
        "a log across two admitted documents",
    );
    assert_eq!(
        crossed_log.code,
        SpokeRejectCode::InvalidInput,
        "two documents are one log's invalid input: {crossed_log:?}"
    );

    let same = expect_ok(
        reads.diff(&principal, &scope, &own, &own).await,
        "one version against itself",
    );
    assert!(
        same.added_sections.is_empty() && same.removed_sections.is_empty(),
        "no delta between a version and itself: {same:?}"
    );

    assert_absent(
        &expect_refused(
            reads
                .diff(
                    &principal,
                    &scope,
                    &own,
                    &version(&document(&primary, "spec.guide"), 9),
                )
                .await,
            "a version above the head",
        ),
        "a version above the head",
    );
}

/// A document disclosed to another viewpoint answers the one absence, and the owner still replays
/// it: the disclosure record, not the collection, is the decision.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_owner_private_document_answers_absent_like_to_another_viewpoint() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.secret", &first_bytes())
        .await;
    harness
        .seed_entry(
            &collection,
            "spec.secret",
            Some("owner-private"),
            Some(OWNER),
        )
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    let reads = harness.reads();
    let secret = document(&collection, "spec.secret");
    assert_absent(
        &expect_refused(
            reads
                .history(&principal_of(READER), &scope_of(MIND), &secret, 1)
                .await,
            "another viewpoint's private document",
        ),
        "another viewpoint's private document",
    );
    let owner = expect_ok(
        reads
            .history(&principal_of(OWNER), &scope_of(MIND), &secret, 1)
            .await,
        "the owner's own private document",
    );
    assert!(String::from_utf8_lossy(&owner.bytes).contains("alphaword"));
}

/// The grant and the scope are the face's own guard: a caller without `knowledge_read` and a scope
/// that names no admitted Mind answer the knowledge face's fixed refusal before any chain read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_caller_without_knowledge_read_reaches_no_history() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.guide", &first_bytes())
        .await;
    harness
        .seed_entry(&collection, "spec.guide", None, None)
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["recall"]).await;

    let reads = harness.reads();
    let guide = document(&collection, "spec.guide");
    for (result, context) in [
        (
            expect_refused(
                reads
                    .history(&principal_of(READER), &scope_of(MIND), &guide, 1)
                    .await,
                "a recall-only history",
            ),
            "a recall-only history",
        ),
        (
            expect_refused(
                reads
                    .history(&principal_of(READER), &scope_of("spc_unknown"), &guide, 1)
                    .await,
                "a scope that names no Mind",
            ),
            "a scope that names no Mind",
        ),
    ] {
        assert_fixed_refusal(&result, context);
    }

    // The owner's default grant reaches the chain, so the refusal above is the grant's and not a
    // missing repository.
    let reached = expect_ok(
        reads
            .history(&principal_of(OWNER), &scope_of(MIND), &guide, 1)
            .await,
        "the owner's history",
    );
    assert_eq!(reached.version, version(&guide, 1));
}

/// No default Mind: an empty `scope_id` is refused with the knowledge face's fixed refusal, before
/// any read set, disclosure record or chain read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_scope_id_is_refused_with_no_default_mind() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.guide", &first_bytes())
        .await;
    harness
        .seed_entry(&collection, "spec.guide", None, None)
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    let empty = Scope {
        cognition: None,
        entry_ids: None,
        entry_types: None,
        extensions: None,
        fork_id: None,
        scope_id: String::new(),
        source_id: None,
        timeline_event_ids: None,
        timeline_scale: None,
        viewpoint: None,
    };
    let reads = harness.reads();
    let principal = principal_of(READER);
    let guide = document(&collection, "spec.guide");
    assert_fixed_refusal(
        &expect_refused(
            reads.history(&principal, &empty, &guide, 1).await,
            "an empty scope",
        ),
        "an empty scope",
    );

    // The same caller and document under the admitted scope still read, so the refusal above is
    // the missing scope and not a missing document.
    let reached = expect_ok(
        reads.history(&principal, &scope_of(MIND), &guide, 1).await,
        "the admitted history",
    );
    assert_eq!(reached.version, version(&guide, 1));
}

/// A document with no disclosure record, and one whose record was retired, answer the one absence
/// for every cold read: the record, not the collection, decides, and a missing row is not an
/// implicit grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_missing_or_retired_disclosure_record_answers_absent() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.missing", &first_bytes())
        .await;
    harness
        .publish(&collection, "spec.retired", &shared_bytes())
        .await;
    harness
        .seed_entry(&collection, "spec.retired", None, None)
        .await;
    retire_in(&harness.connection, &collection, "spec.retired").await;
    harness.project(&collection).await;

    let reads = harness.reads();
    // The Mind's creator holds the default grant, so only the disclosure decision can refuse.
    let owner = principal_of(OWNER);
    let scope = scope_of(MIND);

    let missing = document(&collection, "spec.missing");
    assert_absent(
        &expect_refused(
            reads.history(&owner, &scope, &missing, 1).await,
            "a document with no disclosure record",
        ),
        "a document with no disclosure record",
    );

    let retired = document(&collection, "spec.retired");
    assert_absent(
        &expect_refused(
            reads.history(&owner, &scope, &retired, 1).await,
            "a retired disclosure record",
        ),
        "a retired disclosure record",
    );
    assert_absent(
        &expect_refused(
            reads
                .log(&owner, &scope, &version(&retired, 1), &version(&retired, 1))
                .await,
            "a retired record's log",
        ),
        "a retired record's log",
    );
    assert_absent(
        &expect_refused(
            reads
                .diff(&owner, &scope, &version(&retired, 1), &version(&retired, 1))
                .await,
            "a retired record's diff",
        ),
        "a retired record's diff",
    );
}

/// A scope carrying a selection the knowledge face does not serve is refused as the caller's input
/// before the read set, the disclosure record or the chain is consulted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_admission_scope_is_refused() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.guide", &first_bytes())
        .await;
    harness
        .seed_entry(&collection, "spec.guide", None, None)
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    let reads = harness.reads();
    let principal = principal_of(READER);
    let guide = document(&collection, "spec.guide");
    for (selection, context) in [
        (
            json!({ "cognition": { "view": "recorded_at", "filter": {} } }),
            "a cognition selection",
        ),
        (
            json!({ "timeline_event_ids": ["tl_one"] }),
            "a timeline selection",
        ),
        (json!({ "timeline_scale": "day" }), "a timeline scale"),
        (json!({ "fork_id": "fork_one" }), "a fork selection"),
        (
            json!({ "extensions": { "toy_world": {} } }),
            "a foreign extension namespace",
        ),
    ] {
        let refused = expect_refused(
            reads
                .history(&principal, &scope_with(selection), &guide, 1)
                .await,
            context,
        );
        assert_eq!(
            refused.code,
            SpokeRejectCode::InvalidInput,
            "{context}: {refused:?}"
        );
    }

    // The same caller and document under the admitted scope still read.
    let reached = expect_ok(
        reads.history(&principal, &scope_of(MIND), &guide, 1).await,
        "the admitted history",
    );
    assert_eq!(reached.version, version(&guide, 1));
}

/// The tenant is part of the address: the same Mind id, document id and version in two tenants
/// replay their own bytes, and a principal of one tenant reaches nothing of the other's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_tenant_never_reads_this_tenants_history() {
    let harness = Harness::open(&[MIND]).await;
    let collection = collection_of(MIND);
    harness
        .publish(&collection, "spec.guide", &first_bytes())
        .await;
    harness
        .seed_entry(&collection, "spec.guide", None, None)
        .await;
    harness.project(&collection).await;
    harness.grant(MIND, READER, &["knowledge_read"]).await;

    // The second tenant holds a Mind of the same id and a document of the same id and version,
    // with its own bytes.
    let globex = expect_ok(harness.authorities.for_tenant("globex").await, "globex");
    let globex_store = MindStore::open(&globex.directory.join("authority.sqlite3"))
        .await
        .expect("a migrated globex store");
    let mut lease = globex_store
        .connection()
        .acquire()
        .await
        .expect("the tenant's connection");
    let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
    expect_ok(
        mindcore_sqlite::minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new(MIND)),
                display_name: None,
                owner: CallerId::new(OWNER),
            },
        )
        .await,
        "globex's Mind registry row",
    );
    tx.commit().await.expect("commit globex's Mind");
    drop(lease);
    let globex_repo = harness.store_of("globex").await;
    publish_body(&globex_repo, &collection, "spec.guide", &shared_bytes()).await;
    seed_entry_in(
        &globex_store.connection(),
        &collection,
        "spec.guide",
        None,
        None,
    )
    .await;
    project_in(&globex_store.connection(), &globex_repo, &collection).await;
    grant_in(
        &globex_store.connection(),
        MIND,
        READER,
        &["knowledge_read"],
    )
    .await;

    let reads = harness.reads();
    let guide = document(&collection, "spec.guide");
    let mine = expect_ok(
        reads
            .history(&principal_in(TENANT, READER), &scope_of(MIND), &guide, 1)
            .await,
        "the acme history",
    );
    let theirs = expect_ok(
        reads
            .history(&principal_in("globex", READER), &scope_of(MIND), &guide, 1)
            .await,
        "the globex history",
    );
    assert!(
        String::from_utf8_lossy(&mine.bytes).contains("alphaword"),
        "the acme tenant replays its own bytes"
    );
    assert!(
        String::from_utf8_lossy(&theirs.bytes).contains("omegaword"),
        "the globex tenant replays its own bytes, not acme's"
    );
    assert_ne!(mine.bytes, theirs.bytes, "same address, two tenants");

    // A globex principal holding no grant reaches neither tenant's chain: the grant is read on the
    // tenant the principal names, so acme's history is not an alternative.
    let stranger = principal_in("globex", "p_foreign");
    assert_fixed_refusal(
        &expect_refused(
            reads.history(&stranger, &scope_of(MIND), &guide, 1).await,
            "a foreign tenant without a grant",
        ),
        "a foreign tenant without a grant",
    );
}
