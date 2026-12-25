use sqlx::Connection as _;

pub(crate) use std::num::NonZeroU64;
pub(crate) use std::sync::Arc;

pub(crate) use serde_json::{json, Value};
pub(crate) use tempfile::TempDir;
pub(crate) use tokio::sync::mpsc::unbounded_channel;

pub(crate) use mindcore_base::boundary::CallerId;
pub(crate) use mindcore_base::ids::MindId;
pub(crate) use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
pub(crate) use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
pub(crate) use mindcore_sqlite::{MindStore, RoutedKnowledgeStore, TenantAuthorities};
pub(crate) use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
pub(crate) use spoke_schemas::{KnowledgeEntry, Principal, Scope};

pub(crate) use crate::spoke::entry::gate::{GateRequest, Target};
pub(crate) use crate::spoke::entry::receipt::Receipt;
pub(crate) use crate::spoke::entry::TenantRepos;
pub(crate) use crate::spoke::served_review::*;
pub(crate) use crate::spoke::{NoGuard, ScopedKnowledgeBoundary};
pub(crate) use async_trait::async_trait;
pub(crate) use mindcore_sqlite::ScopedKnowledgePortInTx;
pub(crate) use spoke_operations::ScopedKnowledgePort;

pub(crate) const TENANT: &str = "acme";
pub(crate) const MIND: &str = "spc_wren";
pub(crate) const OWNER: &str = "p_reviewer";
/// The gate's attribution, and a lease far enough out that no test races it.
pub(crate) const SESSION: &str = "1733020800000000000-1";
pub(crate) const TOOL: &str = "knowledge-port";
pub(crate) const LEASE: &str = "2030-01-01T00:00:00.000000000Z";

/// A request identity no other write in this run holds.
pub(crate) fn request_identity() -> (String, String) {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    (format!("req-{ordinal}"), format!("{ordinal:064x}"))
}

/// The bare composition: a fixture's gate settlements run on the test's own polling.
pub(crate) fn bare_services() -> &'static mindcore_spi::HostServices {
    static SERVICES: std::sync::LazyLock<mindcore_spi::HostServices> =
        std::sync::LazyLock::new(mindcore_spi::HostServices::single_threaded);
    &SERVICES
}

pub(crate) fn bytes(entry_id: &str, alpha: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: Fence fixture\n---\n\n\
             # Fence Fixture\n\n## Alpha {{#alpha kind=note}}\n\n{alpha}\n"
    )
    .into_bytes()
}

pub(crate) struct Fixture {
    pub(crate) _dir: TempDir,
    pub(crate) authorities: Arc<TenantAuthorities>,
    pub(crate) repos: Arc<TenantRepos>,
    pub(crate) connection: mindcore_sqlite::ConnectionHandle,
    pub(crate) store: Arc<GitDocumentStore>,
    pub(crate) collection: String,
}

impl Fixture {
    /// The production order: activate the empty tenant, publish the document's v1 and v2
    /// through the gate, and only then seat the disclosure record review admission reads.
    pub(crate) async fn open() -> Self {
        let fixture = Self::open_tenant().await;
        match crate::spoke::entry::activation::activate(&fixture.connection).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the tenant's activation: {reject:?}"),
        }
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    None,
                    bytes("spec.source", "alpha body"),
                )])
                .await,
            "the document's create",
        );
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    Some(1),
                    bytes("spec.source", "alpha body, revised"),
                )])
                .await,
            "the document's update",
        );
        // The publish itself seats the disclosure record review admission reads.
        fixture
    }

    /// The tenant alone: no document, no disclosure row, not activated.
    pub(crate) async fn open_tenant() -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(dir.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("the authority root: {reject:?}"),
            },
        );
        let authority = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("the tenant: {reject:?}"),
        };
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = match repos.for_tenant(TENANT).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("the repository: {reject:?}"),
        };
        let mind_store = MindStore::from_tenant(&authority, bare_services().clone());
        let mut lease = mind_store
            .connection()
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        match mindcore_sqlite::minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new(MIND)),
                display_name: None,
                owner: CallerId::new(OWNER),
            },
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the Mind: {reject:?}"),
        }
        tx.commit().await.expect("commit the Mind");
        Self {
            _dir: dir,
            authorities,
            repos,
            connection: mind_store.connection(),
            store,
            collection: knowledge_collection_of(&MindId::new(MIND)),
        }
    }

    /// The same directory after a process restart.
    ///
    /// A call cancelled inside its transaction closes the connection it held — its lease is never
    /// served again — so a test that simulates a crash and then retries must build the tenant's
    /// authorities again over the same directory, exactly as a restarted process would. This
    /// fixture's own `connection` is a second open and stays as it is.
    pub(crate) async fn restart(&mut self) {
        let _ = self.connection.close().await;
        let root = self._dir.path().join("root");
        let authorities = Arc::new(match TenantAuthorities::open(root).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("the restarted authority root: {reject:?}"),
        });
        let authority = match authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("the restarted tenant: {reject:?}"),
        };
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        self.connection = authority.connection.clone();
        self.authorities = authorities;
        self.repos = Arc::clone(&repos);
        self.store = match repos.for_tenant(TENANT).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("the restarted repository: {reject:?}"),
        };
    }

    /// The document's own disclosure record: without one the document is not admitted at all.
    pub(crate) async fn seed_document(&self) {
        if let SpokeResult::Reject(reject) = self.try_seed_document("spec.source").await {
            panic!("the disclosure row: {reject:?}");
        }
    }

    /// One candidate metadata row, in the shape the production entry takes.
    pub(crate) fn metadata_entry(&self, entry_id: &str, entry_type: &str) -> KnowledgeEntry {
        KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                .expect("a canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_owned(),
            entry_type: entry_type.to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        }
    }

    /// The same row, through the owned metadata writer, answering its refusal instead of panicking.
    pub(crate) async fn try_seed_document(&self, entry_id: &str) -> SpokeResult<()> {
        crate::spoke::entry::host_fixture::write_document_metadata(
            &self.connection,
            &self.collection,
            self.metadata_entry(entry_id, "spec"),
        )
    }

    /// How many `knowledge_entries` rows one id owns.
    pub(crate) async fn rows_of(&self, entry_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&self.collection)
        .bind(entry_id)
        .fetch_one(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the row count")
    }

    /// One head written straight to the repository, taking no publication fence: the
    /// non-cooperating writer the re-anchor's own head checks defend against.
    pub(crate) async fn publish_unfenced(&self, body: &[u8]) {
        let document = self.document();
        let attempt = self.store.begin_attempt().await.expect("an attempt");
        let head = self
            .store
            .head(&document)
            .await
            .expect("the head")
            .map(|head| head.version);
        let staged = self
            .store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.source",
                bytes: body,
                expected_base: head,
                attempt: &attempt,
            })
            .await
            .expect("a staged document");
        self.store
            .publish(&attempt, &staged)
            .await
            .expect("a published head");
    }

    /// One write through the production gate: the publication fence, the publish and the
    /// settlement are the gate's own.
    pub(crate) async fn gate_publish(
        &self,
        targets: Vec<(&str, Option<u64>, Vec<u8>)>,
    ) -> SpokeResult<Receipt> {
        let (request_id, request_digest) = request_identity();
        self.gate_write(&request_id, &request_digest, targets).await
    }

    /// The same write under a caller-named request, so a test can replay it.
    pub(crate) async fn gate_write(
        &self,
        request_id: &str,
        request_digest: &str,
        targets: Vec<(&str, Option<u64>, Vec<u8>)>,
    ) -> SpokeResult<Receipt> {
        let request = GateRequest {
            principal_id: OWNER,
            session_id: SESSION,
            request_id,
            request_digest,
            tool: TOOL,
            targets: targets
                .into_iter()
                .map(|(entry_id, base, bytes)| Target {
                    collection: self.collection.clone(),
                    entry_id: entry_id.to_owned(),
                    base,
                    bytes,
                })
                .collect(),
            dependencies: None,
            lease_expires_at: LEASE,
        };
        crate::spoke::entry::gate::write(&self.connection, &self.store, &request, bare_services())
            .await
    }

    /// The tenant's root, the identity every park in this fixture is keyed by.
    pub(crate) async fn park_root(&self) -> String {
        match self.authorities.for_tenant(TENANT).await {
            SpokeResult::Ok(db) => db.repo_path.display().to_string(),
            SpokeResult::Reject(reject) => panic!("the tenant's root: {reject:?}"),
        }
    }

    /// The id's claim state, as the tenant authority holds it.
    pub(crate) async fn claim_state(&self, entry_id: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT state FROM knowledge_claims WHERE collection = ? AND entry_id = ?",
        )
        .bind(&self.collection)
        .bind(entry_id)
        .fetch_optional(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the claim row")
    }

    /// The document's head version, as the repository holds it.
    pub(crate) async fn head(&self, entry_id: &str) -> Option<u64> {
        self.store
            .head(&DocumentRef {
                collection: self.collection.clone(),
                entry_id: entry_id.to_owned(),
            })
            .await
            .expect("the document's head")
            .map(|head| head.version)
    }

    pub(crate) fn document(&self) -> DocumentRef {
        DocumentRef {
            collection: self.collection.clone(),
            entry_id: "spec.source".to_owned(),
        }
    }

    pub(crate) fn review(&self) -> MindReviewDecisions {
        MindReviewDecisions::new(Arc::clone(&self.authorities), Arc::clone(&self.repos))
    }

    /// The configured boundary the re-anchor writes through.
    pub(crate) fn port(&self) -> MindKnowledgePort {
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.authorities)));
        MindKnowledgePort::new(
            Arc::clone(&self.authorities),
            Arc::clone(&self.repos),
            routed.clone(),
            routed,
        )
    }

    pub(crate) async fn seed_owner(&self, anchor: Value) {
        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody {
                summary: Some("an anchored owner".to_owned()),
                ..KnowledgeEntryBody::default()
            },
            canonical_name: KnowledgeEntryCanonicalName::try_from("ke_fact name".to_owned())
                .expect("a canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: "ke_fact".to_owned(),
            entry_type: "claim".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": "docs/spec.source",
                    "extensions": {"mindcore": {"document_anchor": anchor}},
                }))
                .expect("the anchor shape parses"),
            ),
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
            .expect("begin the owner row");
        if let SpokeResult::Reject(reject) =
            mindcore_sqlite::write_entry(&mut tx, &self.collection, entry, None).await
        {
            panic!("the owner row: {reject:?}");
        }
        tx.commit().await.expect("commit the owner row");
    }

    pub(crate) async fn grant(&self) {
        self.grant_named(OWNER).await;
    }

    pub(crate) async fn grant_named(&self, principal: &str) {
        sqlx::query(
            "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                  context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{MIND}_{principal}"))
        .bind(MIND)
        .bind(principal)
        .bind(r#"["knowledge_write","knowledge_read"]"#)
        .bind("2026-12-04T09:00:00.000Z")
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

    pub(crate) async fn owner_row(&self, entry_id: &str) -> (Value, i64) {
        let (payload, revision): (String, i64) = sqlx::query_as(
            "SELECT payload, revision FROM knowledge_entries \
                 WHERE collection = ? AND entry_id = ?",
        )
        .bind(&self.collection)
        .bind(entry_id)
        .fetch_one(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the owner row");
        (
            serde_json::from_str(&payload).expect("the stored payload is JSON"),
            revision,
        )
    }

    pub(crate) async fn owner_payload(&self) -> Value {
        self.owner_row("ke_fact").await.0
    }

    /// The stored state and revision of the one operation row, if any.
    pub(crate) async fn operation(&self) -> Option<(String, Option<i64>)> {
        sqlx::query_as(
            "SELECT state, revision FROM finding_reanchor_operations \
                 WHERE owner_entry_id = 'ke_fact'",
        )
        .fetch_optional(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the operation row")
    }

    /// Moves the owner's anchor without the review path: another writer's put.
    pub(crate) async fn move_anchor_by_another_writer(&self, anchor: Value) {
        let (mut payload, _) = self.owner_row("ke_fact").await;
        let object = payload["source_anchor"]["extensions"]["mindcore"]
            .as_object_mut()
            .expect("the anchor bag");
        object.insert("document_anchor".to_owned(), anchor);
        sqlx::query(
            "UPDATE knowledge_entries SET payload = ? \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
        )
        .bind(payload.to_string())
        .bind(&self.collection)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the foreign anchor write");
    }

    /// One cognition record beside its carrier row, anchored to this document: the owner kind a
    /// decision must resolve through `cognition_records`, not through the carrier's own anchor.
    pub(crate) async fn seed_cognition_record(&self, host: &str, record_id: &str, anchor: Value) {
        let carrier = json!({
            "body": {"summary": "a cognition carrier"},
            "canonical_name": format!("{host} name"),
            "entry_id": host,
            "entry_type": "claim",
            "extensions": {},
            "modules": {},
            "schema_version": 1,
            "status": "confirmed",
        });
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
                 updated_at) VALUES (?, ?, 1, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
        )
        .bind(&self.collection)
        .bind(host)
        .bind(carrier.to_string())
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the cognition carrier");
        let record = json!({
            "kind": "belief",
            "record_id": record_id,
            "holder": {"kind": "knowledge_entry", "id": host, "namespace": "mindcore"},
            "extensions": {"mindcore": {"document_anchor": anchor}},
        });
        sqlx::query(
            "INSERT INTO cognition_records (collection, entry_id, append_seq, record_id, payload) \
                 VALUES (?, ?, 1, ?, ?)",
        )
        .bind(&self.collection)
        .bind(host)
        .bind(record_id)
        .bind(record.to_string())
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the cognition record");
    }

    /// The record row removed while its carrier stays.
    pub(crate) async fn remove_cognition_record(&self, record_id: &str) {
        sqlx::query("DELETE FROM cognition_records WHERE collection = ? AND record_id = ?")
            .bind(&self.collection)
            .bind(record_id)
            .execute(
                &mut *self
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the removed record");
    }

    /// The owner row withdrawn through its own revocation marker, still present in storage.
    pub(crate) async fn revoke_owner(&self) {
        sqlx::query(
            "UPDATE knowledge_entries SET revoked_at = '2026-12-04T10:00:00.000Z' \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
        )
        .bind(&self.collection)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the revoked owner");
    }

    /// The owner row superseded by a successor that exists, still present in storage.
    pub(crate) async fn supersede_owner(&self) {
        sqlx::query(
            "INSERT OR IGNORE INTO knowledge_entries \
                 (collection, entry_id, revision, payload, created_at, updated_at) \
                 VALUES (?, 'ke_successor', 1, '{\"entry_type\": \"claim\"}', \
                         '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
        )
        .bind(&self.collection)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the successor row");
        sqlx::query(
            "UPDATE knowledge_entries SET superseded_by = 'ke_successor' \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
        )
        .bind(&self.collection)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the superseded owner");
    }

    /// An ordinary owner repair through the shared row writer: the anchor is put to a new value
    /// under the revision the row carries.
    pub(crate) async fn repair_owner(&self, anchor: Value) {
        let (mut payload, revision) = self.owner_row("ke_fact").await;
        payload["source_anchor"]["extensions"]["mindcore"]["document_anchor"] = anchor;
        let mut entry: KnowledgeEntry = serde_json::from_value(payload).expect("the owner entry");
        entry.revision = None;
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the owner repair");
        if let SpokeResult::Reject(reject) =
            mindcore_sqlite::write_entry(&mut tx, &self.collection, entry, Some(revision as u64))
                .await
        {
            panic!("the owner repair: {reject:?}");
        }
        tx.commit().await.expect("commit the owner repair");
    }

    /// The owner row removed, with its own history: what an orphan's decision outlives.
    pub(crate) async fn remove_owner_row(&self) {
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'ke_fact'")
            .bind(&self.collection)
            .execute(
                &mut *self
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the removed owner row");
        sqlx::query(
            "DELETE FROM knowledge_entry_revisions \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
        )
        .bind(&self.collection)
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the removed owner history");
    }

    /// One operation row as an upgraded authority leaves it: a migrated generation, no fence.
    pub(crate) async fn insert_pending_operation(
        &self,
        key: &FindingKey,
        target: &AnchorTarget,
        generation: &str,
    ) {
        sqlx::query(
            "INSERT INTO finding_reanchor_operations (\
                     collection, owner_kind, owner_identity, document_collection, \
                     document_entry_id, section_id, finding_kind, document_version, reviewer, \
                     owner_collection, owner_entry_id, target_version, target_section, generation, \
                     state, revision, started_at, finished_at\
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'ke_fact', ?, ?, ?, 'pending', \
                           NULL, ?, NULL)",
        )
        .bind(&key.collection)
        .bind(&key.owner_kind)
        .bind(key.owner_identity.to_string())
        .bind(&key.document_collection)
        .bind(&key.document_entry_id)
        .bind(&key.section_id)
        .bind(&key.finding_kind)
        .bind(key.document_version)
        .bind(OWNER)
        .bind(&self.collection)
        .bind(i64::try_from(target.version).expect("a version"))
        .bind(target.stored_section())
        .bind(generation)
        .bind("2026-12-04T09:00:00.000000000Z")
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the migrated operation row");
    }

    /// One operation row as a call that stopped before its write leaves it: opened, no record.
    pub(crate) async fn insert_interrupted_operation(
        &self,
        key: &FindingKey,
        target: &AnchorTarget,
    ) {
        sqlx::query(
                "INSERT INTO finding_reanchor_operations (\
                     collection, owner_kind, owner_identity, document_collection, \
                     document_entry_id, section_id, finding_kind, document_version, reviewer, \
                     owner_collection, owner_entry_id, target_version, target_section, generation, \
                     state, revision, started_at, finished_at\
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'ke_fact', ?, ?, 'rgn_crashed', 'pending', \
                           NULL, ?, NULL)",
            )
            .bind(&key.collection)
            .bind(&key.owner_kind)
            .bind(key.owner_identity.to_string())
            .bind(&key.document_collection)
            .bind(&key.document_entry_id)
            .bind(&key.section_id)
            .bind(&key.finding_kind)
            .bind(key.document_version)
            .bind(OWNER)
            .bind(&self.collection)
            .bind(i64::try_from(target.version).expect("a version"))
            .bind(target.stored_section())
            .bind("2026-12-04T09:00:00.000000000Z")
            .bind("2026-12-04T09:00:00.000000000Z")
            .execute(&mut *self.connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the crashed operation row");
    }

    pub(crate) async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
            .fetch_one(
                &mut *self
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the row count")
    }
}

pub(crate) fn anchor(version: u64) -> Value {
    json!({
        "collection": knowledge_collection_of(&MindId::new(MIND)),
        "entry_id": "spec.source",
        "version": version,
        "section": "alpha",
    })
}

pub(crate) fn principal() -> Principal {
    principal_named(OWNER)
}

/// The same scope with the caller's own tenant binding, which the routed adapter selects from.
pub(crate) fn bound_scope(principal: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches");
    mindcore_sqlite::bind_caller(&mut scope, principal, TENANT, SESSION);
    scope
}

pub(crate) fn principal_named(principal: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": principal,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal JSON matches the schema")
}

pub(crate) fn scope() -> Scope {
    scope_named(OWNER)
}

pub(crate) fn scope_named(principal: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches");
    mindcore_sqlite::bind_caller(&mut scope, principal, TENANT, "1733328000000000000-1");
    scope
}

/// One interleaving test at a time: the fault hooks are process-wide statics, and a parallel test
/// would otherwise steal or release another test's arm. The guard is async because it is held
/// across awaits.
pub(crate) static FAULT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) async fn fault_guard() -> tokio::sync::MutexGuard<'static, ()> {
    FAULT_LOCK.lock().await
}

/// The finding a seeded v1 anchor produces at the head, and the target a re-anchor names.
pub(crate) async fn key_and_target(fixture: &Fixture) -> (FindingKey, AnchorTarget) {
    fixture.seed_owner(anchor(1)).await;
    fixture.grant().await;
    let caller = principal();
    let request_scope = scope();
    let document = fixture.document();
    let findings = fixture
        .review()
        .findings(&caller, &request_scope, &document)
        .await;
    let key = match findings {
        SpokeResult::Ok(findings) => {
            assert_eq!(findings.items.len(), 1, "the drifted anchor is the finding");
            findings.items[0].evidence.key.clone()
        }
        SpokeResult::Reject(reject) => panic!("the findings: {reject:?}"),
    };
    (
        key,
        AnchorTarget {
            version: 2,
            section: Some("alpha".to_owned()),
        },
    )
}

pub(crate) fn reason_of(reject: &spoke_operations::SpokeReject) -> &str {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub(crate) fn expect_refused<T: std::fmt::Debug>(
    result: SpokeResult<T>,
    context: &str,
) -> spoke_operations::SpokeReject {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
        SpokeResult::Reject(reject) => reject,
    }
}

pub(crate) fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

/// How many scoped puts reached one store wrapper.
#[derive(Default)]
pub(crate) struct Seen {
    pub(crate) in_tx: std::sync::atomic::AtomicUsize,
}

/// One store wrapper that counts the writes reaching it through either entry point.
pub(crate) struct Recording {
    pub(crate) inner: Arc<dyn ScopedKnowledgeBoundary>,
    pub(crate) seen: Arc<Seen>,
}

#[async_trait]
impl ScopedKnowledgePort for Recording {
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        self.inner.get_scoped_knowledge_entry(scope, entry_id).await
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        // The wrapper's own ordinary put is the guarded method it implements below.
        self.put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, &mut NoGuard)
            .await
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        self.inner.list_scoped_knowledge_entries(scope).await
    }
}

#[async_trait]
impl ScopedKnowledgePortInTx for Recording {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        self.seen
            .in_tx
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.inner
            .put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, guard)
            .await
    }
}

/// One store wrapper whose whole policy lives in the guarded method: it refuses every scoped put
/// and counts the calls, so an ordinary put and a re-anchor meet the same policy once each.
pub(crate) struct Refusing {
    pub(crate) inner: Arc<dyn ScopedKnowledgeBoundary>,
    pub(crate) seen: Arc<Seen>,
}

#[async_trait]
impl ScopedKnowledgePort for Refusing {
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        self.inner.get_scoped_knowledge_entry(scope, entry_id).await
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        self.put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, &mut NoGuard)
            .await
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        self.inner.list_scoped_knowledge_entries(scope).await
    }
}

#[async_trait]
impl ScopedKnowledgePortInTx for Refusing {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        _scope: &Scope,
        _entry: KnowledgeEntry,
        _expected_base_revision: Option<u64>,
        _guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        self.seen
            .in_tx
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        spoke_reject(
            SpokeRejectCode::NotAuthorized,
            "the wrapper's audit refused this put",
            None,
        )
    }
}

/// A store wrapper that answers every scoped put with a raw storage fault.
pub(crate) struct Faulting {
    pub(crate) inner: Arc<dyn ScopedKnowledgeBoundary>,
}

#[async_trait]
impl ScopedKnowledgePort for Faulting {
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        self.inner.get_scoped_knowledge_entry(scope, entry_id).await
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        self.put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, &mut NoGuard)
            .await
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        self.inner.list_scoped_knowledge_entries(scope).await
    }
}

#[async_trait]
impl ScopedKnowledgePortInTx for Faulting {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        _scope: &Scope,
        _entry: KnowledgeEntry,
        _expected_base_revision: Option<u64>,
        _guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut details = serde_json::Map::new();
        details.insert(
            "sqlite".to_owned(),
            json!("database is locked at /raw/path"),
        );
        spoke_reject(
            SpokeRejectCode::InternalError,
            "raw storage detail",
            Some(details),
        )
    }
}

/// A guard that turns the entry it was handed into a document.
pub(crate) struct Documenting;

#[async_trait]
impl ScopedPutGuard for Documenting {
    async fn before(
        &mut self,
        _transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        entry: &mut KnowledgeEntry,
    ) -> SpokeResult<()> {
        entry.entry_type = "spec".to_owned();
        SpokeResult::Ok(())
    }

    async fn after(
        &mut self,
        _transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        _stored: &KnowledgeEntry,
    ) -> SpokeResult<()> {
        SpokeResult::Ok(())
    }
}
