#![cfg(feature = "serving")]
//! Signed in-process loopback over the composed surface against a real SQLite store.
//!
//! A remote consumer dials a `ConnectResponder` built from [`MindcoreServe::surface`] on a
//! throwaway Ed25519 pair over the in-process transport: signed hellos, a signed session
//! snapshot, a fail-closed allowlist, then the Mind tools. Handlers are installed before the
//! dialer connects, exactly as a host must.
//!
//! The runtime serves a store a production `MindStore::open` produced: the embedded migration
//! installs the protocol schema, and the fixture seeds only rows into it.
//!
//! Advertisement honesty is the negative side: a face the host did not attach advertises nothing
//! and denies its ops on the wire, a family the runtime composes no face for answers
//! `CAPABILITY_PORT_MISSING`, and a tool the runtime does not serve answers `op_unsupported`.
//! Since SPOKE 0.20 a handshake needs one shared capability, so those dialers also claim the
//! always-advertised `recall_context` tool beside the capability they probe for a denial.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use ed25519_dalek::SigningKey;
use serde_json::{json, Map, Number, Value};
use std::future::Future;
// The create face opens its own `BEGIN IMMEDIATE` on the leased connection.
use sha2::{Digest, Sha256};
use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{MindId, SpaceId};
use mindcore_base::ir::MemorySpaceRow;
use mindcore_base::knowledge::{KnowledgeScope, ADOPTION_FAULT, SERVED_REVISION_BOUND};
use mindcore_runtime::knowledge::standard_id::encode as encode_id;
use mindcore_runtime::knowledge::CanonicalCompiler;
use mindcore_runtime::spoke::entry::catchup::catch_up_collection;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{
    CreateAdmission, MemoryAdapter, MemoryStage, ServedMemory, TransferService,
};
use mindcore_runtime::tools::{
    ABSORB, DELIBERATE, READ_COGNITION, READ_CONTAINER_VIEW, RECALL_CONTEXT,
};
use mindcore_runtime::{
    AdoptionRoute, MindProviders, MindcoreServe, MindcoreSurface, ServeFaces, ToolRegistration,
};
use mindcore_spi::knowledge::{Compiler, DocumentRef, DocumentStore, StageRequest};
use mindcore_spi::{
    CognitiveTaskKind, Embedder, EmbeddingIdentity, PolicyDecision, PolicyHook, Reasoner,
    SettlementDraft, SpiError, StructuredReasonRequest,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{
    write_entry, ConnectionHandle, MindStore, ScopedKnowledgeStore, SqliteMemoryRepository,
    TenantAuthorities,
};
use spoke_connect::core::derive_peer_id_from_ed25519_pubkey;
use spoke_connect::remote::{
    connect_remote_adapter, connect_responder, loopback_transport_pair, ConnectResponder,
    ConnectResponderOptions, LoopbackTransport, MemoryAdmission, RemoteAdapter,
    RemoteAdapterOptions, RemoteAdapterState, RemoteIdentity, RemoteMemoryService,
    RemoteServePorts, ToolHandler, Transport, TransportError,
};
use spoke_operations::{
    spoke_ok, spoke_reject, validate_judgment, AdoptionPort, HistoryPort, KnowledgeEntryPort,
    KnowledgeQueryPort, MemoryPort, ScopeQueryPort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::data::knowledge_view::KnowledgeViewEntryLayersItem;
use spoke_schemas::host_capability_manifest::ToolDescriptor;
use spoke_schemas::integers::SCHEMA_VERSION_MAX;
use spoke_schemas::knowledge_entry::{
    KnowledgeEntryBody, KnowledgeEntryCanonicalName, KnowledgeEntryDisclosure,
    KnowledgeEntryModulesKey, KnowledgeEntryModulesValue, KnowledgeEntryOwner,
};
use spoke_schemas::{
    HostCapabilityManifest, HydrationHandle, KnowledgeAdoptRequest, KnowledgeEntry,
    KnowledgeHydrateRequest, KnowledgeHydrateResponse, KnowledgeViewEntry, KnowledgeViewRequest,
    MemoryGrantsListRequest, MemoryGrantsListResponse, MemoryRecallRequest, Principal, Scope,
};

const SCOPE_ID: &str = "spoke-scope-001";
const COLLECTION: &str = "wren";
/// The carrier entry id every Mind is created with; the wire never names it.
const CARRIER: &str = "ke_carrier";
/// The second Mind's own collection.
const COLLECTION_TWO: &str = "mora";
/// The second Mind's carrier entry id: deliberately not the production constant, so this fixture
/// is also the regression that a Mind whose row names a different carrier id settles onto that
/// id — and so the two Minds' knowledge content can never be interchangeable.
const CARRIER_TWO: &str = "ke_carrier_mora";
const SPACE: &str = "spc_loopback";
/// The second Mind's space, admitted to the second peer only.
const SPACE_TWO: &str = "spc_loopback_two";
const SUBJECT: &str = "subj_loopback";
const PRINCIPAL: &str = "prn_loopback";
/// why: a transfer chunk travels back through the typed wire DTOs, which canonicalize a whole
/// second to no fraction and drop a null `kind`; this fixture seeds the shape they carry unchanged.
const NOW: &str = "2026-11-21T00:00:00.500Z";
const UNSERVED_TOOL: &str = "tools.mindcore.unserved";
/// A host-owned tool the runtime serves beside its own three.
const HOST_TOOL: &str = "tools.mindcore.host_tool";
/// The knowledge face's two flags: a session that serves scoped knowledge negotiates them
/// together, exactly as the composed manifest advertises them. `ke-ownership` is deliberately
/// absent — the face advertises no such flag, because the admitted scope never carries a
/// `viewpoint`, so a request naming one is refused rather than served.
const KNOWLEDGE_CAPABILITIES: [&str; 2] = ["spoke-knowledge", "spoke-knowledge-scoped"];

/// The knowledge families plus the wp2 tools: a dialer negotiates the tools it invokes.
const KNOWLEDGE_TOOL_CAPABILITIES: [&str; 8] = [
    "spoke-knowledge",
    "spoke-knowledge-scoped",
    "tools.mindcore.assemble_mind_frame",
    "tools.mindcore.delete_knowledge_document",
    "tools.mindcore.knowledge_batch_identity",
    "tools.mindcore.knowledge_history_get",
    "tools.mindcore.knowledge_publish_batch",
    "tools.mindcore.knowledge_write_receipt",
];

const DIALER_SEED: [u8; 32] = [0x42u8; 32];
const RESPONDER_SEED: [u8; 32] = [0xA7u8; 32];
/// A second peer the host admits to its own principal, never the carrier route's caller.
const PEER_TWO_SEED: [u8; 32] = [0x5Cu8; 32];
const PEER_TWO_PRINCIPAL: &str = "prn_peer_two";
/// A third peer, for the grants that do not cover a whole operation.
const PEER_THREE_SEED: [u8; 32] = [0x6Du8; 32];
const PEER_THREE_PRINCIPAL: &str = "prn_peer_three";

/// The tenant every fixture principal names. The authority root holds this tenant's directory, and
/// the fixture's writer opens that directory's database, so the served faces and the fixture's own
/// rows are one database.
const TENANT: &str = "acme";

/// One store the runtime serves: the protocol memory shape with two retained records, the
/// grants the workflows read, and the knowledge collection the face serves.
struct Fixture {
    dir: TempDir,
    store: MindStore,
    tenants: Arc<TenantAuthorities>,
}

impl Fixture {
    /// Open a throwaway database through the production `MindStore::open` path (its embedded
    /// migration installs the protocol schema), then seed the rows the faces read.
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let tenants = Arc::new(
            match TenantAuthorities::open(tenant_root(dir.path())).await {
                SpokeResult::Ok(tenants) => tenants,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let tenant = match tenants.for_tenant("acme").await {
            SpokeResult::Ok(tenant) => tenant,
            SpokeResult::Reject(reject) => panic!("tenant: {reject:?}"),
        };
        let store =
            MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
        let connection = store.connection();
        let mut lease = connection.acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin");
        let space = MemorySpaceRow {
            space_id: SpaceId::new(SPACE),
            display_name: Some("loopback space".to_string()),
            authority_host_id: "host_1".to_string(),
            authority_generation: 1,
            status: "active".to_string(),
            revision: Number::from(1),
            created_at: NOW.to_string(),
            pending_receipts: 0,
        };
        SqliteMemoryRepository
            .insert_space(&mut tx, &space)
            .await
            .expect("seed space");
        tx.commit().await.expect("commit space");
        drop(lease);
        sqlx::query(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) \
             VALUES (?, ?, 'kind', 'belief', 'active', '[]', 1, ?)",
        )
        .bind(SPACE)
        .bind(SUBJECT)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed subject");
        for (grant_id, capabilities) in [
            ("grt_recall", json!(["recall"])),
            (
                "grt_knowledge",
                json!(["knowledge_read", "knowledge_write"]),
            ),
        ] {
            sqlx::query(
                "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                  context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
            )
            .bind(grant_id)
            .bind(SPACE)
            .bind(PRINCIPAL)
            .bind(capabilities.to_string())
            .bind(NOW)
            .execute(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("seed grant");
        }
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(COLLECTION)
        .bind(CARRIER)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": CARRIER,
                "entry_type": "note",
                "canonical_name": format!("{CARRIER}'s carrier"),
                "status": "confirmed",
                "revision": 1,
                "body": { "summary": "what this holder currently holds" },
                "extensions": {},
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the carrier entry");
        sqlx::query(
            "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
        )
        .bind(SPACE)
        .bind(COLLECTION)
        .bind(CARRIER)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the mind registry row");

        seed_record(&connection, "rec_north_gate", "the north gate is closed").await;
        seed_record(&connection, "rec_market", "the market opens at dawn").await;
        Self {
            dir,
            store,
            tenants,
        }
    }

    /// The second Mind: its own space, subject, records, carrier entry and registry row, ready
    /// for a peer admitted to it alone.
    async fn seed_second_mind(&self) {
        let connection = self.store.connection();
        for statement in [
            format!(
                "INSERT INTO memory_spaces \
                 (space_id, display_name, authority_host_id, authority_generation, status, \
                  revision, created_at) \
                 VALUES ('{SPACE_TWO}', 'second mind', 'host_1', 1, 'active', 1, '{NOW}')"
            ),
            format!(
                "INSERT INTO memory_subjects \
                 (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
                  created_at) \
                 VALUES ('{SPACE_TWO}', '{SUBJECT}', 'kind', 'belief', 'active', '[]', 1, '{NOW}')"
            ),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(statement))
                .execute(&mut *connection.acquire().await.expect("conn"))
                .await
                .expect("seed the second mind");
        }
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(COLLECTION_TWO)
        .bind(CARRIER_TWO)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": CARRIER_TWO,
                "entry_type": "note",
                "canonical_name": "the second mind's carrier",
                "status": "confirmed",
                "revision": 1,
                "body": { "summary": "the knowledge of the second mind, not the first" },
                "extensions": {},
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the second mind's carrier entry");
        sqlx::query(
            "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
        )
        .bind(SPACE_TWO)
        .bind(COLLECTION_TWO)
        .bind(CARRIER_TWO)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the second mind's registry row");
        seed_record_in(
            &connection,
            SPACE_TWO,
            "rec_north_gate_two",
            "the north gate is closed",
        )
        .await;
        seed_record_in(
            &connection,
            SPACE_TWO,
            "rec_market_two",
            "the market opens at dawn",
        )
        .await;
    }

    /// One ordinary live knowledge row in `collection`, distinct from the registered carrier.
    async fn seed_entry(
        &self,
        collection: &str,
        entry_id: &str,
        canonical_name: &str,
        summary: &str,
    ) {
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(collection)
        .bind(entry_id)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": entry_id,
                "entry_type": "note",
                "canonical_name": canonical_name,
                "status": "confirmed",
                "revision": 1,
                "body": { "summary": summary },
                "extensions": {},
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *self.store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed a knowledge entry");
    }

    /// One space-wide grant for `principal` over the second Mind's space.
    async fn grant_in_second(&self, grant_id: &str, principal: &str, capabilities: &[&str]) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(grant_id)
        .bind(SPACE_TWO)
        .bind(principal)
        .bind(json!(capabilities).to_string())
        .bind(NOW)
        .execute(&mut *self.store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed grant");
    }

    /// One space-wide grant for `principal` over this fixture's space.
    async fn grant(&self, grant_id: &str, principal: &str, capabilities: &[&str]) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(grant_id)
        .bind(SPACE)
        .bind(principal)
        .bind(json!(capabilities).to_string())
        .bind(NOW)
        .execute(&mut *self.store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed grant");
    }

    /// One space-wide grant for `principal` over an arbitrary seeded space.
    async fn grant_in(&self, space: &str, grant_id: &str, principal: &str, capabilities: &[&str]) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(grant_id)
        .bind(space)
        .bind(principal)
        .bind(json!(capabilities).to_string())
        .bind(NOW)
        .execute(&mut *self.store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed grant");
    }

    /// Publish one document into a collection and write its disclosure record.
    async fn publish_document(&self, collection: &str, entry_id: &str, body: &str) {
        let repos = TenantRepos::new(Arc::clone(&self.tenants));
        let store = match repos.for_tenant(TENANT).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("tenant repository: {reject:?}"),
        };
        let document = DocumentRef {
            collection: collection.to_owned(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = store.begin_attempt().await.expect("an attempt");
        let staged = store
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}.md"),
                bytes: body.as_bytes(),
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged document");
        store
            .publish(&attempt, &staged)
            .await
            .expect("a published head");
        let connection = self.store.connection();
        let mut lease = connection.acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the row");
        match write_entry(
            &mut tx,
            collection,
            KnowledgeEntry {
                adoption_anchor: None,
                body: Default::default(),
                canonical_name: entry_id.try_into().expect("a non-empty canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: entry_id.to_owned(),
                entry_type: "spec".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: std::num::NonZeroU64::new(1).expect("non-zero schema"),
                source_anchor: None,
                status: "confirmed".to_owned(),
                updated_at: None,
            },
            None,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the disclosure record: {reject:?}"),
        }
        tx.commit().await.expect("commit the disclosure row");
        drop(lease);
        if let SpokeResult::Reject(reject) =
            catch_up_collection(&connection, store.as_ref(), collection).await
        {
            panic!("the projection walk: {reject:?}");
        }
    }

    /// One Mind created through the production registry path, so its carrier keeps
    /// `entry_type "character"` and the create's own default grant admits the fixture principal.
    async fn create_standard_mind(&self, mind: &str) -> MindId {
        let id = MindId::new(mind);
        let mut lease = self.store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the Mind");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut tx,
                &CreateMind {
                    mind_id: Some(id.clone()),
                    display_name: Some("standard".to_string()),
                    owner: CallerId::new(PRINCIPAL),
                },
            )
            .await,
            "the production Mind",
        );
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        id
    }

    /// Seed one extra Mind-shaped space: its registry row, collection, carrier row and read grant.
    async fn seed_extra_mind(&self, space: &str, collection: &str, carrier: &str) {
        let connection = self.store.connection();
        sqlx::query(
            "INSERT INTO memory_spaces \
             (space_id, display_name, authority_host_id, authority_generation, status, \
              revision, created_at) \
             VALUES (?, 'extra mind', 'host_1', 1, 'active', 1, ?)",
        )
        .bind(space)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the extra space");
        sqlx::query(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) \
             VALUES (?, ?, 'kind', 'belief', 'active', '[]', 1, ?)",
        )
        .bind(space)
        .bind(SUBJECT)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the extra subject");
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(collection)
        .bind(carrier)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": carrier,
                "entry_type": "character",
                "canonical_name": "the extra mind's carrier",
                "status": "confirmed",
                "revision": 1,
                "body": { "summary": "the extra mind's carrier" },
                "extensions": {},
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the extra carrier");
        sqlx::query(
            "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
        )
        .bind(space)
        .bind(collection)
        .bind(carrier)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("seed the extra registry row");
        self.grant_in(
            space,
            &format!("grt_extra_{space}"),
            PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    }

    /// Drop one seeded grant, as a host revoking it would.
    async fn revoke(&self, grant_id: &str) {
        sqlx::query("DELETE FROM memory_grants WHERE grant_id = ?")
            .bind(grant_id)
            .execute(&mut *self.store.connection().acquire().await.expect("conn"))
            .await
            .expect("drop the grant");
    }

    /// The database file this fixture opened: a test may reopen the same path.
    fn db_path(&self) -> std::path::PathBuf {
        tenant_database(self.dir.path())
    }

    /// The store and its directory part company: the engine takes the store and the tenant cache,
    /// the caller keeps the directory alive for the session's lifetime.
    fn serve(self) -> (TempDir, MindcoreServe) {
        let Self {
            dir,
            store,
            tenants,
        } = self;
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        (
            dir,
            expect_ok(
                MindcoreServe::new(store, tenants, repos, false, |_targets| Ok(())),
                "the serve assembly",
            ),
        )
    }

    /// The tenant cache this fixture serves from, so a test that reopens the database composes a
    /// second surface over the same authority.
    fn tenants(&self) -> Arc<TenantAuthorities> {
        Arc::clone(&self.tenants)
    }
}

async fn seed_record(connection: &ConnectionHandle, record_id: &str, text: &str) {
    seed_record_in(connection, SPACE, record_id, text).await;
}

async fn seed_record_in(connection: &ConnectionHandle, space: &str, record_id: &str, text: &str) {
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES (?, ?, ?, 'fact', ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
    )
    .bind(record_id)
    .bind(space)
    .bind(SUBJECT)
    .bind(json!({ "text": text }).to_string())
    .bind(
        json!({
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "loopback",
            "captured_at": NOW,
        })
        .to_string(),
    )
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed record");
}

/// Give one seeded record the source anchor a production capture always writes.
///
/// The deliberation proposal gate refuses basis evidence that carries no anchor, while the recall
/// fixtures stay byte-identical for the tests that never install a reasoner.
async fn anchor_record(connection: &ConnectionHandle, record_id: &str) {
    let updated = sqlx::query("UPDATE memory_records SET provenance_json = ? WHERE record_id = ?")
        .bind(
            json!({
                "source_context_ids": [],
                "anchors": [{
                    "schema_version": 1,
                    "source_id": format!("docs/{record_id}"),
                    "extensions": {
                        "mindcore": { "quote_span": { "start": 0, "end": 1 } }
                    }
                }],
                "captured_by": "loopback",
                "captured_at": NOW,
            })
            .to_string(),
        )
        .bind(record_id)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("anchor the record");
    assert_eq!(updated.rows_affected(), 1, "a seeded record anchors");
}

/// One signed hello's manifest with exactly the capabilities its side claims.
fn hello(host_id: &str, capabilities: &[&str]) -> HostCapabilityManifest {
    serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": host_id,
        "roles": ["data-store"],
        "capabilities": capabilities,
        "namespaces": ["toy_world"],
        "extensions": {},
    }))
    .expect("manifest JSON matches the schema")
}

/// The host tool's descriptor, as a host could build one.
fn host_tool_descriptor() -> ToolDescriptor {
    serde_json::from_value(json!({
        "schema_version": 1,
        "capability_id": HOST_TOOL,
        "op": HOST_TOOL,
        "description": "The host's own tool.",
        "input": { "type": "object" },
        "output": { "type": "object" },
    }))
    .expect("tool descriptor JSON matches the schema")
}

fn capabilities(surface: &MindcoreSurface) -> Vec<&str> {
    surface
        .manifest
        .capabilities
        .iter()
        .map(|capability| capability.as_str())
        .collect()
}

fn scope_of(scope_id: &str) -> Scope {
    serde_json::from_value(json!({ "scope_id": scope_id })).expect("scope JSON matches the schema")
}

fn principal_for(principal_id: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": principal_id,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal JSON matches the schema")
}

fn principal() -> Principal {
    principal_for(PRINCIPAL)
}

fn peer_id(seed: &[u8; 32]) -> String {
    derive_peer_id_from_ed25519_pubkey(&SigningKey::from_bytes(seed).verifying_key().to_bytes())
}

fn dialer_peer_id() -> String {
    peer_id(&DIALER_SEED)
}

/// The authority root the fixture's tenant cache serves from.
fn tenant_root(dir: &std::path::Path) -> std::path::PathBuf {
    dir.join("authority")
}

/// The tenant directory the fixture's writer opens: `<root>/tenants/<tenant>/authority.sqlite3`.
/// The directory is created here, so the writer and the served faces name one file.
fn tenant_database(dir: &std::path::Path) -> std::path::PathBuf {
    let directory = tenant_root(dir).join("tenants").join(TENANT);
    std::fs::create_dir_all(&directory).expect("create the tenant directory");
    directory.join("authority.sqlite3")
}

/// A host admission mapping two authenticated peers to their own principals: the carrier route's
/// caller and a second peer that holds only its own grants.
fn two_principal_admission() -> MemoryAdmission {
    let dialer = dialer_peer_id();
    let second = peer_id(&PEER_TWO_SEED);
    Arc::new(move |peer: &str| {
        let principal_id = if peer == dialer {
            PRINCIPAL
        } else if peer == second {
            PEER_TWO_PRINCIPAL
        } else {
            return spoke_reject(
                SpokeRejectCode::NotAuthorized,
                format!("peer {peer} holds no workflow admission"),
                None,
            );
        };
        spoke_ok(principal_for(principal_id))
    })
}

/// The two-peer mapping plus a third authenticated peer holding only `knowledge_write`: the grant
/// split the per-operation matrix needs.
fn three_principal_admission() -> MemoryAdmission {
    let dialer = dialer_peer_id();
    let second = peer_id(&PEER_TWO_SEED);
    let third = peer_id(&PEER_THREE_SEED);
    Arc::new(move |peer: &str| {
        let principal_id = if peer == dialer {
            PRINCIPAL
        } else if peer == second {
            PEER_TWO_PRINCIPAL
        } else if peer == third {
            PEER_THREE_PRINCIPAL
        } else {
            return spoke_reject(
                SpokeRejectCode::NotAuthorized,
                format!("peer {peer} holds no workflow admission"),
                None,
            );
        };
        spoke_ok(principal_for(principal_id))
    })
}

/// Both host admissions admit the dialer's authenticated peer id and nothing else, so a served
/// call proves the responder took the peer from its session rather than from the arguments.
fn principal_admission() -> MemoryAdmission {
    let peer_id = dialer_peer_id();
    Arc::new(move |peered: &str| match peered == peer_id {
        true => spoke_ok(principal()),
        false => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peered} holds no workflow admission"),
            None,
        ),
    })
}

/// The host's memory family service; a test attaches it only where it means to serve it.
struct MemoryFace;

#[async_trait]
impl RemoteMemoryService for MemoryFace {
    async fn invoke(&self, peer_id: &str, op: &str, _payload: Value) -> SpokeResult<Value> {
        if peer_id != dialer_peer_id() {
            return spoke_reject(
                SpokeRejectCode::NotAuthorized,
                format!("peer {peer_id} holds no memory admission"),
                None,
            );
        }
        if op != "memory.recall" {
            return spoke_reject(
                SpokeRejectCode::CapabilityPortMissing,
                format!("the fixture memory face does not serve {op}"),
                None,
            );
        }
        spoke_ok(json!({
            "engine_policy_version": "loopback-memory-face",
            "records": [],
            "total_authorized": 7,
            "truncated": false,
        }))
    }
}

impl ServedMemory for MemoryFace {}

/// The host's reasoner: one `none` verdict over the evidence the deliberation supplied.
struct NoChangeReasoner;

#[async_trait]
impl Reasoner for NoChangeReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, CognitiveTaskKind::Deliberate);
        let payload: Value =
            serde_json::from_str(request.user_payload).expect("the deliberation payload is JSON");
        assert_eq!(payload["evidence"][0]["evidence_id"], "ev_gate");
        assert!(
            payload["records"]
                .as_array()
                .is_some_and(|records| records.iter().any(|record| record["record_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("rec_north_gate")))),
            "the authorized memory page reached the reasoner: {}",
            request.user_payload
        );
        Ok(json!({
            "recommendation": { "kind": "none" },
            "rationale": "the evidence carries nothing the carrier does not already hold",
            "evidence_ids": ["ev_gate"],
            "record_ids": ["rec_north_gate"],
        }))
    }
}

/// The rationale the settling reasoner states, so a test can restate the verdict without
/// changing the branch.
const SETTLING_RATIONALE: &str = "the cited record carries the north gate state";

/// The host's reasoner when a deliberation must write: one promotion over the evidence, so the
/// settlement policy's `AutoSettle` appends a cognition record to the routed carrier.
struct SettlingReasoner(&'static str);

#[async_trait]
impl Reasoner for SettlingReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        assert_eq!(request.task_kind, CognitiveTaskKind::Deliberate);
        let payload: Value =
            serde_json::from_str(request.user_payload).expect("the deliberation payload is JSON");
        assert!(
            payload["records"]
                .as_array()
                .is_some_and(|records| records.iter().any(|record| record["record_id"]
                    .as_str()
                    .is_some_and(|id| id.starts_with("rec_north_gate")))),
            "the authorized memory page reached the reasoner: {}",
            request.user_payload
        );
        let gate_record = payload["records"]
            .as_array()
            .and_then(|records| {
                records.iter().find(|record| {
                    record["record_id"]
                        .as_str()
                        .is_some_and(|id| id.starts_with("rec_north_gate"))
                })
            })
            .and_then(|record| record["record_id"].as_str())
            .expect("the page carries the north-gate record")
            .to_string();
        Ok(json!({
            "recommendation": { "kind": "promote", "target_kind": "belief" },
            "rationale": self.0,
            "evidence_ids": ["ev_gate"],
            "record_ids": [gate_record],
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
                    "kind": "evidence",
                    "evidence": [
                        { "kind": "memory_record", "namespace": "mindcore", "id": gate_record }
                    ]
                }
            }
        }))
    }
}

/// The host's settlement policy: settle every validated draft, so a promotion reaches the carrier.
struct AutoPolicy;

#[async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

/// The host's settlement policy that holds every valid draft: a promotion reaches `needs_review`
/// and writes nothing.
struct HoldingPolicy;

#[async_trait]
impl PolicyHook for HoldingPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::RequireHumanReview {
            reason: "the host withholds automatic settlement".to_string(),
        })
    }
}

/// The host's side of the surface.
fn faces(
    manifest: HostCapabilityManifest,
    memory: Option<Arc<dyn ServedMemory>>,
    providers: MindProviders,
) -> ServeFaces {
    ServeFaces {
        manifest,
        memory,
        knowledge: false,
        history: false,
        adoption: None,
        principals: principal_admission(),
        principal_tenants: Arc::new(
            [
                (PRINCIPAL.to_string(), TENANT.to_string()),
                (PEER_TWO_PRINCIPAL.to_string(), TENANT.to_string()),
                (PEER_THREE_PRINCIPAL.to_string(), TENANT.to_string()),
            ]
            .into_iter()
            .collect(),
        ),
        providers,
        tools: Vec::new(),
    }
}

async fn surface(serve: &MindcoreServe, faces: ServeFaces) -> MindcoreSurface {
    expect_ok(serve.surface(faces).await, "assemble the served surface")
}

struct Session {
    adapter: Arc<RemoteAdapter>,
    responder: Arc<ConnectResponder>,
    /// Every envelope the responder sent back on this session, verbatim.
    wire: Arc<WireLog>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.adapter.close();
        self.responder.close();
    }
}

/// The raw envelopes of one session, in order: what the responder sent back, and what the dialer
/// put on the wire.
///
/// A typed response is not the wire: `invoke_mapped` decodes into the op's DTO, so a member the
/// DTO does not declare is gone before a test can see it. These are the bytes. The sent side is
/// here for the one thing only the request carries: a value the dialer built and transmitted.
#[derive(Default)]
struct WireLog {
    frames: Mutex<Vec<String>>,
    sent: Mutex<Vec<String>>,
}

impl WireLog {
    fn drain(&self) -> Vec<String> {
        std::mem::take(&mut *self.frames.lock().expect("wire log lock"))
    }

    /// Every envelope the dialer sent since the last call.
    fn drain_sent(&self) -> Vec<String> {
        std::mem::take(&mut *self.sent.lock().expect("wire log lock"))
    }
}

/// The dialer end of the loopback, recording every envelope it receives.
struct RecordingTransport {
    inner: LoopbackTransport,
    log: Arc<WireLog>,
}

#[async_trait]
impl Transport for RecordingTransport {
    async fn send(&self, envelope: &[u8]) -> Result<(), TransportError> {
        self.log
            .sent
            .lock()
            .expect("wire log lock")
            .push(String::from_utf8_lossy(envelope).into_owned());
        self.inner.send(envelope).await
    }

    async fn recv(&self) -> Result<Vec<u8>, TransportError> {
        let frame = self.inner.recv().await?;
        self.log
            .frames
            .lock()
            .expect("wire log lock")
            .push(String::from_utf8_lossy(&frame).into_owned());
        Ok(frame)
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.inner.close().await
    }
}

/// One step into a decoded frame: an object member by its literal key, or an array element by its
/// index. A key that happens to contain a dot stays one step, so it can never be read as two
/// nesting levels.
#[derive(Clone, Copy)]
enum Step<'a> {
    Key(&'a str),
    Index(usize),
}

/// Render a path for a failure message. Every key is quoted, so a key that contains a dot reads as
/// the one member it is rather than as a path.
fn rendered(path: &[Step<'_>]) -> String {
    let mut out = String::from("$");
    for step in path {
        match step {
            Step::Key(key) => out.push_str(&format!("[\"{key}\"]")),
            Step::Index(index) => out.push_str(&format!("[{index}]")),
        }
    }
    out
}

/// Whether `path` is an object this suite's answers put a receipt body at: the response `payload`
/// itself, and `payload.receipt` for `memory.receipts.get`.
///
/// The comparison is segment by segment, so a member whose literal key is `payload.receipt` is one
/// key at one level and is not this path.
fn is_receipt_path(path: &[Step<'_>]) -> bool {
    matches!(
        path,
        [Step::Key("payload")] | [Step::Key("payload"), Step::Key("receipt")]
    )
}

/// Whether the answer under inspection may carry a receipt at all.
///
/// The receipt exception is a property of the answer's context, not of its shape: the same body
/// that is a committed receipt on a create is a disclosure on a refusal that staged nothing.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ExpectsReceipt {
    /// A create, its replay, the fresh-key repeat, or `memory.receipts.get`: the answer is a
    /// receipt body, or holds one at `payload.receipt`.
    Yes,
    /// A refusal that staged nothing — the terminal refusals this suite asserts, which answer no
    /// `details` at all. No receipt body and no attribution may appear.
    ///
    /// not this class: an `OUTCOME_UNCERTAIN` answer. It is a refusal too, but it names the staged
    /// receipt in `details.receipt_id` so the caller can resolve the outcome through
    /// `memory.receipts.get`; that receipt is real and is not a leak. No call site applies this
    /// walk to an uncertain answer.
    No,
}

/// Every occurrence of a caller in one decoded wire frame that must not be there, as
/// `path: needle`; empty when the frame carries it only in a receipt's own attribution.
///
/// `principals` are the principal ids the session must not disclose — every caller the answer
/// could name, not only this session's own, because a response that echoed a request value would
/// carry the other peer's id.
///
/// This walks the raw frame rather than the typed response, because `invoke_mapped` decodes into
/// the op's DTO and drops every member the DTO does not declare: a leak under an unmodelled key
/// is invisible after decoding but present here. Object keys are walked too: a principal used as
/// a key discloses it as surely as a value does.
fn caller_leaks<'a>(
    value: &'a Value,
    principals: &[&str],
    expects: ExpectsReceipt,
    path: &mut Vec<Step<'a>>,
) -> Vec<String> {
    let mut leaks = Vec::new();
    match value {
        Value::Object(members) => {
            for (key, member) in members {
                path.push(Step::Key(key.as_str()));
                if key.contains("mindcore_caller")
                    || principals.iter().any(|principal| key.contains(principal))
                {
                    leaks.push(format!("{}: the caller as a key", rendered(path)));
                    path.pop();
                    continue;
                }
                if key == "receipt_id" && expects == ExpectsReceipt::No {
                    leaks.push(format!("{}: a refusal carries a receipt", rendered(path)));
                    path.pop();
                    continue;
                }
                if key == "requester_principal_id" {
                    let attributed = expects == ExpectsReceipt::Yes
                        && is_receipt_path(&path[..path.len() - 1])
                        && members.contains_key("receipt_id")
                        && member
                            .as_str()
                            .is_some_and(|value| principals.contains(&value));
                    if !attributed {
                        leaks.push(format!(
                            "{}: the caller outside a receipt's attribution",
                            rendered(path)
                        ));
                    }
                    path.pop();
                    continue;
                }
                leaks.extend(caller_leaks(member, principals, expects, path));
                path.pop();
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                path.push(Step::Index(index));
                leaks.extend(caller_leaks(item, principals, expects, path));
                path.pop();
            }
        }
        Value::String(text) => {
            for needle in std::iter::once(&"mindcore_caller").chain(principals) {
                if text.contains(needle) {
                    leaks.push(format!("{}: {needle}", rendered(path)));
                }
            }
        }
        _ => {}
    }
    leaks
}

/// Assert that every frame the responder answered since the last drain carries the caller
/// nowhere, and that the call was answered at all. `expects` says whether the answer may hold a
/// receipt; a refusal passes [`ExpectsReceipt::No`], so the attribution exception cannot excuse
/// one. A frame that is not JSON fails: nothing this suite's own faces send is anything else.
fn assert_caller_absent(session: &Session, context: &str, expects: ExpectsReceipt) {
    assert_caller_absent_for(session, &[PRINCIPAL], context, expects);
}

/// [`assert_caller_absent`] over a caller set the session must not name: the knowledge loopbacks
/// serve two principals and assert every answer against both.
fn assert_caller_absent_for(
    session: &Session,
    principals: &[&str],
    context: &str,
    expects: ExpectsReceipt,
) {
    let frames = session.wire.drain();
    assert!(!frames.is_empty(), "{context}: the call was answered");
    for frame in &frames {
        let parsed: Value = serde_json::from_str(frame)
            .unwrap_or_else(|error| panic!("{context}: the wire frame is JSON ({error}): {frame}"));
        let leaks = caller_leaks(&parsed, principals, expects, &mut Vec::new());
        assert!(
            leaks.is_empty(),
            "{context}: the answer carries the caller: {leaks:?}"
        );
    }
}

/// Assert that exactly one request envelope the dialer sent carries `scope` at the op's payload
/// path, that its `extensions.mindcore_caller.principal` is `principal`, and return the frames so
/// the caller can keep them for a later failure message.
///
/// Read from the request bytes rather than from the typed call: a dialer that stopped copying
/// `scope.extensions` onto its payload would send a scope without the forged namespace, and the
/// store-side refusal would then prove nothing about Connect's merge.
fn assert_sent_forgery(frames: &[String], op: &str, entry: &str, principal: &str) {
    let request = frames
        .iter()
        .filter_map(|frame| serde_json::from_str::<Value>(frame).ok())
        .find(|frame| frame.get("op").and_then(Value::as_str) == Some(op))
        .unwrap_or_else(|| panic!("{op} reached the wire: {frames:?}"));
    if !entry.is_empty() {
        assert_eq!(
            request
                .pointer("/payload/entry_id")
                .or_else(|| request.pointer("/payload/entry/entry_id"))
                .and_then(Value::as_str),
            Some(entry),
            "{op} carried the entry: {request}"
        );
    }
    assert_eq!(
        request
            .pointer("/payload/scope/extensions/mindcore_caller/principal")
            .and_then(Value::as_str),
        Some(principal),
        "{op} carried the forged caller at the scope path: {request}"
    );
    assert_eq!(
        request
            .pointer("/payload/scope/scope_id")
            .and_then(Value::as_str),
        Some(SPACE),
        "{op} named the admitted Mind, not the forged caller: {request}"
    );
}

/// The host admission for the raw-wire sessions: `raw_wire`'s own dialer key, mapped to the
/// fixture's principal. The admission decides the peer, so a raw handshake with any other key is
/// refused before the gates this suite asserts.
fn raw_wire_admission() -> MemoryAdmission {
    let peer_id = raw_wire::dialer_peer_id();
    Arc::new(move |peer: &str| match peer == peer_id {
        true => spoke_ok(principal()),
        false => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peer} holds no workflow admission"),
            None,
        ),
    })
}

/// Establish a real signed loopback session over `surface`, the dialer claiming exactly
/// `dialer_capabilities` in its hello. Handlers are installed before the dialer connects.
async fn connect(surface: &MindcoreSurface, dialer_capabilities: &[&str]) -> Session {
    connect_as(surface, &DIALER_SEED, dialer_capabilities).await
}

/// As [`connect`], with the dialer's identity chosen by `seed`: the host's admissions decide
/// whether the resulting peer is served, not the transport.
async fn connect_as(
    surface: &MindcoreSurface,
    seed: &[u8; 32],
    dialer_capabilities: &[&str],
) -> Session {
    let pair = loopback_transport_pair();
    let wire = Arc::new(WireLog::default());
    let dialer = peer_id(seed);
    let responder_pubkey = SigningKey::from_bytes(&RESPONDER_SEED)
        .verifying_key()
        .to_bytes();
    let responder_peer_id = derive_peer_id_from_ed25519_pubkey(&responder_pubkey);

    let ports = surface.ports_for_session("1733020800000000000-1").await;
    let negotiation = Arc::clone(ports.negotiation());
    let responder = connect_responder(ConnectResponderOptions {
        transport: Arc::new(pair.server),
        identity: RemoteIdentity {
            seed: RESPONDER_SEED,
        },
        manifest: surface.manifest.clone(),
        allowlist: vec![dialer.clone()],
        peer_keys: HashMap::from([(
            dialer.clone(),
            SigningKey::from_bytes(seed).verifying_key().to_bytes(),
        )]),
        ports: Some(Arc::new(ports)),
        assemble_view_policy: Some(mindcore_runtime::assemble_view_policy()),
        invoke_timeout_ms: Some(10_000),
    })
    .await;
    negotiation.bind(&responder);
    expect_ok(surface.register(&responder), "install the served handlers");

    let adapter = connect_remote_adapter(RemoteAdapterOptions {
        transport: Arc::new(RecordingTransport {
            inner: pair.client,
            log: Arc::clone(&wire),
        }),
        local_identity: RemoteIdentity { seed: *seed },
        local_manifest: hello("loopback-dialer", dialer_capabilities),
        remote_pubkey: responder_pubkey,
        allowlist: vec![responder_peer_id.clone()],
        invoke_timeout_ms: Some(10_000),
        capability_token: None,
    })
    .await
    .expect("signed loopback handshake must succeed");

    assert_eq!(adapter.state(), RemoteAdapterState::Established);
    assert_eq!(
        adapter.remote_peer_id().as_deref(),
        Some(responder_peer_id.as_str())
    );
    assert_eq!(
        responder.remote_peer_id().as_deref(),
        Some(dialer.as_str()),
        "the responder serves the authenticated peer, not a claimed one"
    );
    Session {
        adapter,
        responder,
        wire,
    }
}

fn recall_arguments() -> Value {
    recall_arguments_in(SPACE)
}

fn recall_arguments_in(space: &str) -> Value {
    json!({
        "request": {
            "space_id": space,
            "subject_id": SUBJECT,
            "selection": { "mode": "subject_all" },
            "budget": { "max_items": 10 },
        },
        "max_tokens": 1_000,
    })
}

fn recall_request() -> MemoryRecallRequest {
    serde_json::from_value(json!({
        "space_id": SPACE,
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "budget": { "max_items": 10 },
    }))
    .expect("recall request JSON matches the schema")
}

fn deliberate_arguments() -> Value {
    deliberate_arguments_in(SPACE)
}

/// The same deliberation inside `space`: the wire never names a carrier — the Mind's registry row
/// decides it — so only the target reference varies per Mind.
fn deliberate_arguments_in(space: &str) -> Value {
    json!({
        "space_id": space,
        "subject_id": SUBJECT,
        "target": {
            "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": CARRIER },
            "target_id": "prop_north_gate",
            "kind": "proposition",
        },
        "evidence": [{ "id": "ev_gate", "text": "the north gate is closed at dusk" }],
        "timeout_ms": 5_000,
    })
}

/// One served capture inside `space`: the freeze-gated write the frozen-Mind case needs.
fn absorb_arguments_in(space: &str) -> Value {
    json!({
        "request": {
            "space_id": space,
            "subject_id": SUBJECT,
            "capture_scope": { "visibility": "shared" },
            "extensions": { "mindcore": { "source_id": "test-source", "quote_span": { "start": 0, "end": 1 } } },
            "content": { "text": "a capture into the Mind" },
            "idempotency_key": "cap_loopback",
        }
    })
}

/// The cognition read's arguments: the Mind id alone, the same id its memory requests carry.
fn cognition_arguments(space: &str) -> Value {
    json!({ "space_id": space })
}

/// The record ids one recall pack carries, sorted: the pack promises no order of its own.
fn packed_record_ids(result: &Value) -> Vec<&str> {
    let mut ids: Vec<&str> = result["records"]
        .as_array()
        .expect("the pack carries a records array")
        .iter()
        .map(|record| {
            record["record_id"]
                .as_str()
                .expect("a packed record carries its id")
        })
        .collect();
    ids.sort_unstable();
    ids
}

/// The knowledge entry ids one recall pack carries, in pack order.
fn packed_knowledge_ids(result: &Value) -> Vec<&str> {
    result["knowledge"]
        .as_array()
        .expect("the pack carries a knowledge array")
        .iter()
        .map(|entry| {
            entry["entry_id"]
                .as_str()
                .expect("a knowledge entry carries its id")
        })
        .collect()
}

/// The stored revision of one carrier entry, wherever its collection lives.
async fn carrier_revision(connection: &ConnectionHandle, collection: &str, entry_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the carrier revision")
}

/// The assessor ids of one carrier's committed cognition rows, in append order.
async fn carrier_assessors(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> Vec<String> {
    let payloads: Vec<String> = sqlx::query_scalar(
        "SELECT payload FROM cognition_records \
         WHERE collection = ? AND entry_id = ? ORDER BY append_seq ASC",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the carrier's cognition rows");
    payloads
        .iter()
        .map(|payload| {
            let record: Value = serde_json::from_str(payload).expect("cognition row payload");
            record["assessor"]["id"]
                .as_str()
                .expect("a cognition record names its assessor")
                .to_string()
        })
        .collect()
}

/// One collection's observable state: its entry and cognition row counts, plus one named carrier's
/// revision and update stamp.
#[derive(Debug, PartialEq, Eq)]
struct CollectionState {
    entries: i64,
    cognition: i64,
    revision: i64,
    updated_at: String,
}

async fn collection_state(
    connection: &ConnectionHandle,
    collection: &str,
    carrier: &str,
) -> CollectionState {
    let entries: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE collection = ?")
            .bind(collection)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count the collection's entries");
    let cognition: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM cognition_records WHERE collection = ?")
            .bind(collection)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count the collection's cognition rows");
    let (revision, updated_at): (i64, String) = sqlx::query_as(
        "SELECT revision, updated_at FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(carrier)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the carrier's revision and update stamp");
    CollectionState {
        entries,
        cognition,
        revision,
        updated_at,
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
        SpokeResult::Reject(reject) => reject,
    }
}

/// The dispatch-deny branch: the client sees `CapabilityPortMissing` and the pinned raw wire code.
fn assert_wire_deny<T: std::fmt::Debug>(result: SpokeResult<T>, op: &str, wire_code: &str) {
    let reject = expect_reject(result, op);
    assert_eq!(
        reject.code,
        SpokeRejectCode::CapabilityPortMissing,
        "{op} must answer the dispatch-deny row: {reject:?}"
    );
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("wire_code"))
            .and_then(Value::as_str),
        Some(wire_code),
        "pinned raw reject code for {op}"
    );
    assert!(
        reject.message.contains(op),
        "reject message names the refused op: {}",
        reject.message
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tenantless_principal_uses_existing_tools_without_opening_frame_repository() {
    let fixture = Fixture::open().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate").await;
    sqlx::query("UPDATE memory_grants SET capabilities_json = '[\"recall\",\"capture\"]', shared_access = 1 WHERE grant_id = 'grt_recall'")
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn")).await.unwrap();
    let (dir, serve) = fixture.serve();
    let repo = tenant_root(dir.path())
        .join("tenants")
        .join(TENANT)
        .join("knowledge.git");
    assert!(!repo.exists());
    let mut options = faces(
        hello("runtime", &["spoke-baseline"]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(NoChangeReasoner)),
            ..Default::default()
        },
    );
    let peer = dialer_peer_id();
    options.principals = Arc::new(move |id| {
        if id == peer {
            spoke_ok(
                serde_json::from_value(json!({"principal_id": PRINCIPAL, "extensions": {}}))
                    .unwrap(),
            )
        } else {
            spoke_reject(SpokeRejectCode::NotAuthorized, "unknown peer", None)
        }
    });
    let surface = surface(&serve, options).await;
    let session = connect(
        &surface,
        &[RECALL_CONTEXT, ABSORB, DELIBERATE, READ_COGNITION],
    )
    .await;
    for (tool, args) in [
        (RECALL_CONTEXT, recall_arguments()),
        (DELIBERATE, deliberate_arguments()),
        (READ_COGNITION, cognition_arguments(SPACE)),
        (ABSORB, absorb_arguments_in(SPACE)),
    ] {
        let result = session.adapter.invoke_tool(tool, args).await;
        if tool == ABSORB {
            assert!(matches!(
                result,
                SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::NotFound,
                    ..
                })
            ));
        } else {
            expect_ok(result, tool);
        }
        assert!(!repo.exists(), "{tool} opened the frame repository");
    }
}

/// A remote consumer reaches the store: `recall_context` runs the real workflow over the fixture's
/// protocol memory tables, admitted from the responder's authenticated peer, and the manifest
/// advertises exactly the tools it installs.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_consumer_recalls_context_through_the_composed_surface() {
    let fixture = Fixture::open().await;
    fixture
        .seed_entry(
            COLLECTION,
            "ke_gate",
            "the gate fact",
            "what this holder currently holds",
        )
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-baseline"]),
            None,
            MindProviders::default(),
        ),
    )
    .await;

    assert_eq!(
        capabilities(&surface),
        [RECALL_CONTEXT, ABSORB, READ_COGNITION],
        "the manifest advertises the workflow tools a reasoner-free surface installs"
    );
    assert_eq!(
        surface
            .manifest
            .tools
            .iter()
            .map(|tool| tool.capability_id.as_str())
            .collect::<Vec<_>>(),
        [RECALL_CONTEXT, ABSORB, READ_COGNITION],
        "no reasoner is installed, so deliberate and its judgment family are not advertised"
    );

    let session = connect(&surface, &[RECALL_CONTEXT]).await;
    let result = expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, recall_arguments())
            .await,
        "the served recall_context tool",
    );

    assert_eq!(packed_record_ids(&result), ["rec_market"]);
    assert!(
        result["tokens_used"]
            .as_u64()
            .is_some_and(|tokens| tokens > 0),
        "the pack reports the tokens it used: {result}"
    );
    let knowledge = result["knowledge"]
        .as_array()
        .expect("the pack carries a knowledge array");
    assert_eq!(
        knowledge.len(),
        1,
        "the slot packs the ordinary fact and excludes the registered carrier: {result}"
    );
    assert_eq!(
        knowledge[0]["entry_id"], "ke_gate",
        "the pack includes the Mind's ordinary fact entry: {result}"
    );
    assert!(
        knowledge.iter().all(|entry| entry["entry_id"] != CARRIER),
        "the registered carrier is never packed: {result}"
    );
}

/// The knowledge slot keys to the Mind the request names: a second admitted peer recalling its own
/// Mind's space reads that Mind's collection entries under its own grant, never the first Mind's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_admitted_mind_recalls_its_own_knowledge_slot() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .seed_entry(
            COLLECTION_TWO,
            "ke_second_fact",
            "the second mind's fact",
            "the knowledge of the second mind, not the first",
        )
        .await;
    fixture
        .grant_in_second("grt_recall_peer_two", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    fixture
        .grant_in_second(
            "grt_knowledge_peer_two",
            PEER_TWO_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(hello("runtime", &[]), None, MindProviders::default());
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect_as(&surface, &PEER_TWO_SEED, &[RECALL_CONTEXT]).await;
    let mut arguments = recall_arguments_in(SPACE_TWO);
    arguments["max_tokens"] = json!(4_000);
    let result = expect_ok(
        session.adapter.invoke_tool(RECALL_CONTEXT, arguments).await,
        "recall by a peer admitted to the second Mind",
    );

    assert_eq!(
        packed_record_ids(&result),
        ["rec_market_two", "rec_north_gate_two"]
    );
    assert_eq!(
        packed_knowledge_ids(&result),
        ["ke_second_fact"],
        "the peer's own knowledge_read grant fills the slot from its own Mind, never its carrier: {result}"
    );
    assert_eq!(
        result["knowledge"][0]["canonical_name"], "the second mind's fact",
        "the slot carries the second Mind's own content: {result}"
    );
    assert_eq!(
        result["knowledge"][0]["body"]["summary"],
        "the knowledge of the second mind, not the first",
        "the slot carries the second Mind's own summary: {result}"
    );
}

/// A configured route never narrows recall's authorization: the route's caller keeps the memory
/// grant but loses `knowledge_read`, and still reads its records — the slot is best effort and
/// degrades to empty exactly as it does with no collection bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_route_caller_without_knowledge_read_recalls_with_an_empty_slot() {
    let fixture = Fixture::open().await;
    fixture.revoke("grt_knowledge").await;
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(hello("runtime", &[]), None, MindProviders::default()),
    )
    .await;
    assert!(
        capabilities(&surface).contains(&RECALL_CONTEXT),
        "recall is advertised: {:?}",
        capabilities(&surface)
    );

    let session = connect(&surface, &[RECALL_CONTEXT]).await;
    let result = expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, recall_arguments())
            .await,
        "recall by the route's caller without a knowledge grant",
    );

    assert_eq!(
        packed_record_ids(&result),
        ["rec_market", "rec_north_gate"],
        "the caller's memory records are served: {result}"
    );
    assert_eq!(
        result["knowledge"],
        json!([]),
        "a caller without knowledge_read gets an empty slot, never a refused recall"
    );
}

/// A remote consumer reaches the carrier: `deliberate` reads the real memory page and the real
/// carrier entry through the composed surface and returns the reasoner's validated verdict beside
/// a judgment the released validator accepts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_consumer_deliberates_through_the_composed_surface() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    anchor_record(&connection, "rec_north_gate").await;
    let (_dir, serve) = fixture.serve();
    let providers = MindProviders {
        reasoner: Some(Arc::new(NoChangeReasoner)),
        ..MindProviders::default()
    };
    let surface = surface(&serve, faces(hello("runtime", &[]), None, providers)).await;
    assert!(
        capabilities(&surface).contains(&DELIBERATE),
        "a wired deliberation route is advertised: {:?}",
        capabilities(&surface)
    );

    let session = connect(&surface, &[DELIBERATE]).await;
    let result = expect_ok(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the served deliberate tool",
    );

    assert_eq!(result["status"], "no_change");
    assert_eq!(
        result["verdict"]["rationale"],
        "the evidence carries nothing the carrier does not already hold"
    );
    assert_eq!(result["verdict"]["record_ids"], json!(["rec_north_gate"]));
    assert_judgment(&result, "mindcore:no_change");
    let revision: i64 = sqlx::query_scalar(
        "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind(CARRIER)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the carrier revision");
    assert_eq!(
        revision, 1,
        "a no_change verdict leaves the carrier untouched"
    );
}

/// A judgment's identity as the served response carries it.
fn judgment_id(response: &Value) -> &str {
    response["judgment"]["judgment_id"]
        .as_str()
        .expect("the served judgment carries its id")
}

/// One signed session serving `deliberate` over a fresh fixture: the seeded rows give every call
/// the same attempt content, so the calls differ only in what the host's policy does.
async fn deliberation_session(
    rationale: &'static str,
    policy: Arc<dyn PolicyHook>,
) -> (TempDir, MindcoreServe, Session) {
    let fixture = Fixture::open().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate").await;
    let (dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &[]),
            None,
            MindProviders {
                reasoner: Some(Arc::new(SettlingReasoner(rationale))),
                policy_hook: Some(policy),
                ..MindProviders::default()
            },
        ),
    )
    .await;
    let session = connect(&surface, &[DELIBERATE]).await;
    (dir, serve, session)
}

/// The judgment identity is the attempt content, not the clock: equal content answers an equal id
/// on a repeated call, while another verdict or another branch answers another id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_deliberation_judgment_identity_follows_the_attempt_content() {
    let (_held_dir, _held_serve, held) =
        deliberation_session(SETTLING_RATIONALE, Arc::new(HoldingPolicy)).await;
    let first = expect_ok(
        held.adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the first served deliberation",
    );
    let again = expect_ok(
        held.adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the same served deliberation again",
    );
    assert_eq!(first["status"], "needs_review");
    assert_eq!(again["status"], "needs_review");
    assert_eq!(
        judgment_id(&first),
        judgment_id(&again),
        "equal attempt content answers the same judgment identity: {first} / {again}"
    );

    let (_peer_dir, _peer_serve, peer) =
        deliberation_session(SETTLING_RATIONALE, Arc::new(HoldingPolicy)).await;
    let peer = expect_ok(
        peer.adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the same deliberation over another store",
    );
    assert_eq!(peer["status"], "needs_review");
    assert_eq!(
        judgment_id(&peer),
        judgment_id(&first),
        "equal attempt content answers the same identity over another store: {peer} / {first}"
    );

    let (_settled_dir, _settled_serve, settled) =
        deliberation_session(SETTLING_RATIONALE, Arc::new(AutoPolicy)).await;
    let settled = expect_ok(
        settled
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the settling served deliberation",
    );
    assert_eq!(settled["status"], "settled");
    assert_ne!(
        judgment_id(&settled),
        judgment_id(&first),
        "the same verdict on another branch answers another identity: {settled} / {first}"
    );

    let (_restated_dir, _restated_serve, restated) = deliberation_session(
        "the cited record leaves the north gate undecided",
        Arc::new(HoldingPolicy),
    )
    .await;
    let restated = expect_ok(
        restated
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the restated served deliberation",
    );
    assert_eq!(restated["status"], "needs_review");
    assert_ne!(
        judgment_id(&restated),
        judgment_id(&first),
        "another verdict on the same branch answers another identity: {restated} / {first}"
    );
}

/// The `needs_review` branch over a signed session: the host's holding policy keeps the promotion
/// as a draft, so the response carries `draft` and writes nothing, beside the same valid judgment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_consumer_holds_a_deliberation_with_a_valid_judgment() {
    let fixture = Fixture::open().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate").await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let providers = MindProviders {
        reasoner: Some(Arc::new(SettlingReasoner(SETTLING_RATIONALE))),
        policy_hook: Some(Arc::new(HoldingPolicy)),
        ..MindProviders::default()
    };
    let surface = surface(&serve, faces(hello("runtime", &[]), None, providers)).await;

    let session = connect(&surface, &[DELIBERATE]).await;
    let result = expect_ok(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the served deliberate tool under a holding policy",
    );

    assert_eq!(result["status"], "needs_review");
    assert_eq!(
        result["verdict"]["recommendation"],
        json!({ "kind": "promote", "target_kind": "belief" }),
        "the held verdict keeps the reasoner's recommendation: {result}"
    );
    assert_eq!(result["verdict"]["rationale"], SETTLING_RATIONALE);
    assert_eq!(result["verdict"]["evidence_ids"], json!(["ev_gate"]));
    assert_eq!(result["verdict"]["record_ids"], json!(["rec_north_gate"]));
    assert_eq!(result["draft"]["kind"], "belief");
    assert!(
        result.get("record").is_none(),
        "a held draft settles nothing: {result}"
    );
    assert_judgment(&result, "mindcore:needs_review");
    assert_eq!(
        carrier_revision(&connection, COLLECTION, CARRIER).await,
        1,
        "a needs_review verdict writes no cognition record"
    );
}

/// The `settled` branch over a signed session: the host's policy settles the promotion, so the
/// response carries `record` and `mind_state_version` beside the same valid judgment.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_consumer_settles_a_deliberation_with_a_valid_judgment() {
    let fixture = Fixture::open().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate").await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let providers = MindProviders {
        reasoner: Some(Arc::new(SettlingReasoner(SETTLING_RATIONALE))),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    };
    let surface = surface(&serve, faces(hello("runtime", &[]), None, providers)).await;

    let session = connect(&surface, &[DELIBERATE]).await;
    let result = expect_ok(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the served deliberate tool under an automatic policy",
    );

    assert_eq!(result["status"], "settled");
    assert_eq!(
        result["verdict"]["recommendation"],
        json!({ "kind": "promote", "target_kind": "belief" }),
        "the settled verdict keeps the reasoner's recommendation: {result}"
    );
    assert_eq!(result["verdict"]["rationale"], SETTLING_RATIONALE);
    assert_eq!(result["verdict"]["evidence_ids"], json!(["ev_gate"]));
    assert_eq!(result["verdict"]["record_ids"], json!(["rec_north_gate"]));
    assert_eq!(result["record"]["assessor"]["id"], PRINCIPAL);
    assert_eq!(result["mind_state_version"], 2);
    assert_judgment(&result, "mindcore:settled");
    assert_eq!(
        carrier_revision(&connection, COLLECTION, CARRIER).await,
        2,
        "the settled branch commits the cognition record"
    );
}

/// The served cognition read over a signed session: a Mind that has judged nothing answers
/// `records: []` and a null `mind_state`; after a settlement the same Mind answers the committed
/// record and its derived `MindState`; a Mind the caller holds no grant in answers exactly the
/// refusal a space that is no Mind at all answers; and a caller admitted to a Mind without
/// `knowledge_read` answers the distinct capability-coverage refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_cognition_serves_the_judgment_and_refuses_an_unadmitted_mind() {
    let fixture = Fixture::open().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate").await;
    fixture.seed_second_mind().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate_two").await;
    fixture
        .grant_in_second("grt_recall_only", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    let (_dir, serve) = fixture.serve();
    let providers = MindProviders {
        reasoner: Some(Arc::new(SettlingReasoner(SETTLING_RATIONALE))),
        policy_hook: Some(Arc::new(AutoPolicy)),
        ..MindProviders::default()
    };
    let mut faces = faces(hello("runtime", &[]), None, providers);
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect(&surface, &[DELIBERATE, READ_COGNITION]).await;

    let fresh = expect_ok(
        session
            .adapter
            .invoke_tool(READ_COGNITION, cognition_arguments(SPACE))
            .await,
        "the cognition read before any judgment",
    );
    assert_eq!(fresh["carrier_revision"], 1);
    assert_eq!(fresh["records"], json!([]));
    assert_eq!(
        fresh["mind_state"],
        Value::Null,
        "a Mind with no judgment answers a null state: {fresh}"
    );

    let settled = expect_ok(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "the settling deliberation",
    );
    assert_eq!(settled["status"], "settled");

    let read = expect_ok(
        session
            .adapter
            .invoke_tool(READ_COGNITION, cognition_arguments(SPACE))
            .await,
        "the cognition read after a judgment",
    );
    assert_eq!(
        read["carrier_revision"], 2,
        "the read serves the revision the settlement wrote: {read}"
    );
    let records = read["records"]
        .as_array()
        .expect("the read serves a records array");
    assert_eq!(records.len(), 1, "one committed judgment is served: {read}");
    assert_eq!(records[0]["record_id"], settled["record"]["record_id"]);
    assert_eq!(records[0]["assessor"]["id"], PRINCIPAL);
    assert_eq!(records[0]["holder"]["id"], CARRIER);
    assert!(
        read["mind_state"].is_object(),
        "the derived MindState is served beside the record: {read}"
    );
    assert_eq!(read["mind_state"]["mind_state_id"], SPACE);
    assert_eq!(read["mind_state"]["holder_entry_id"], CARRIER);

    let unadmitted = expect_reject(
        session
            .adapter
            .invoke_tool(READ_COGNITION, cognition_arguments(SPACE_TWO))
            .await,
        "the cognition read of a Mind the caller holds no grant in",
    );
    let absent = expect_reject(
        session
            .adapter
            .invoke_tool(READ_COGNITION, cognition_arguments("spc_no_such_mind"))
            .await,
        "the cognition read of a space that is no Mind at all",
    );
    assert_eq!(unadmitted.code, SpokeRejectCode::NotAuthorized);
    assert!(
        unadmitted.details.is_none(),
        "the refusal carries no details: {unadmitted:?}"
    );
    assert_eq!(
        unadmitted, absent,
        "an unadmitted Mind and an absent Mind must be the byte-same refusal"
    );

    let peer = connect_as(&surface, &PEER_TWO_SEED, &[READ_COGNITION]).await;
    let uncovered = expect_reject(
        peer.adapter
            .invoke_tool(READ_COGNITION, cognition_arguments(SPACE_TWO))
            .await,
        "the cognition read of a Mind the caller is admitted to without knowledge_read",
    );
    assert_eq!(uncovered.code, SpokeRejectCode::NotAuthorized);
    assert!(
        uncovered.message.contains("knowledge_read"),
        "the coverage refusal names the capability the caller lacks: {uncovered:?}"
    );
    assert!(
        uncovered
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str)
            == Some("terminal"),
        "a coverage gap cannot be retried away: {uncovered:?}"
    );
    assert_ne!(
        uncovered, unadmitted,
        "an admitted caller short of one capability is not an unadmitted caller"
    );
    let peer_absent = expect_reject(
        peer.adapter
            .invoke_tool(READ_COGNITION, cognition_arguments("spc_no_such_mind"))
            .await,
        "the second peer reading a space that is no Mind at all",
    );
    assert_eq!(
        peer_absent, unadmitted,
        "every unadmitted caller answers the same target-free refusal"
    );
}

/// One deliberation response's judgment, held to the additive contract on every branch: the
/// released validator accepts the wire value, it carries the request target and the cited record's
/// stored revision, its outcome follows the response branch and its basis is the verdict rationale.
fn assert_judgment(response: &Value, outcome: &str) {
    let judgment = &response["judgment"];
    expect_ok(
        validate_judgment(judgment),
        "the released validator accepts the served judgment",
    );
    assert!(
        judgment["judgment_id"]
            .as_str()
            .is_some_and(|id| id.starts_with("jd_")),
        "the judgment carries its deterministic identity: {judgment}"
    );
    assert_eq!(judgment["judgment_kind"], "mindcore:deliberate");
    assert_eq!(
        judgment["target"],
        json!({ "kind": "proposition", "id": "prop_north_gate", "namespace": "mindcore" }),
        "the judgment carries the request target and no revision: {judgment}"
    );
    assert_eq!(
        judgment["evidence"],
        json!([{
            "kind": "memory_record",
            "namespace": "mindcore",
            "id": "rec_north_gate",
            "revision": 1,
        }]),
        "the evidence pins the cited record's stored revision: {judgment}"
    );
    assert_eq!(
        judgment["verdict"]["outcome"], outcome,
        "the outcome follows the response branch: {judgment}"
    );
    assert!(
        judgment["verdict"].get("confidence").is_none(),
        "no confidence is invented: {judgment}"
    );
    assert_eq!(
        judgment["basis"], response["verdict"]["rationale"],
        "the basis is the verdict's rationale: {judgment}"
    );
    assert!(
        judgment["created_at"]
            .as_str()
            .is_some_and(|stamp| stamp.len() >= 20 && stamp.ends_with('Z')),
        "created_at is a UTC RFC 3339 instant: {judgment}"
    );
}

/// One surface, two admitted Minds: each peer's call names its own space id and settles the
/// cognition onto its own carrier entry, and neither call writes the other Mind's carrier. The
/// `space_id` the request carries decides the collection, so the registry row is the only route.
/// The second Mind's row names `ke_carrier_mora` — deliberately not the production constant — so
/// settling onto it is also the regression that the carrier id comes from the registry row.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_minds_settle_onto_their_own_carriers() {
    let fixture = Fixture::open().await;
    anchor_record(&fixture.store.connection(), "rec_north_gate").await;
    fixture.seed_second_mind().await;
    fixture
        .seed_entry(
            COLLECTION,
            "ke_first_fact",
            "the first mind's fact",
            "the knowledge of the first mind",
        )
        .await;
    fixture
        .seed_entry(
            COLLECTION_TWO,
            "ke_second_fact",
            "the second mind's fact",
            "the knowledge of the second mind, not the first",
        )
        .await;
    anchor_record(&fixture.store.connection(), "rec_north_gate_two").await;
    fixture
        .grant_in_second(
            "grt_settle_peer_two",
            PEER_TWO_PRINCIPAL,
            &["recall", "knowledge_read", "knowledge_write"],
        )
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(SettlingReasoner(SETTLING_RATIONALE))),
            policy_hook: Some(Arc::new(AutoPolicy)),
            ..MindProviders::default()
        },
    );
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let first = connect(&surface, &[DELIBERATE, RECALL_CONTEXT]).await;
    let untouched = collection_state(&connection, COLLECTION_TWO, CARRIER_TWO).await;
    let settled = expect_ok(
        first
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate by the first principal",
    );
    assert_eq!(settled["status"], "settled");
    assert_eq!(settled["record"]["holder"]["id"], CARRIER);
    assert_eq!(settled["record"]["assessor"]["id"], PRINCIPAL);
    assert_eq!(
        settled["mind_state_version"], 2,
        "the write descends from its own carrier"
    );
    assert_eq!(carrier_revision(&connection, COLLECTION, CARRIER).await, 2);
    assert_eq!(
        carrier_revision(&connection, COLLECTION_TWO, CARRIER_TWO).await,
        1,
        "the second principal's carrier keeps its seeded revision"
    );
    assert_eq!(
        carrier_assessors(&connection, COLLECTION, CARRIER).await,
        [PRINCIPAL]
    );
    assert!(
        carrier_assessors(&connection, COLLECTION_TWO, CARRIER_TWO)
            .await
            .is_empty(),
        "the second collection carries no assessment"
    );
    assert_eq!(
        collection_state(&connection, COLLECTION_TWO, CARRIER_TWO).await,
        untouched,
        "the first call leaves the second collection's rows, carrier revision and update stamp unchanged"
    );

    let second = connect_as(&surface, &PEER_TWO_SEED, &[DELIBERATE, RECALL_CONTEXT]).await;
    let untouched = collection_state(&connection, COLLECTION, CARRIER).await;
    let settled = expect_ok(
        second
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments_in(SPACE_TWO))
            .await,
        "deliberate by the second principal",
    );
    assert_eq!(settled["status"], "settled");
    assert_eq!(settled["record"]["holder"]["id"], CARRIER_TWO);
    assert_eq!(settled["record"]["assessor"]["id"], PEER_TWO_PRINCIPAL);
    assert_eq!(
        settled["mind_state_version"], 2,
        "the second write descends from its own carrier, never the first's"
    );
    assert_eq!(
        carrier_revision(&connection, COLLECTION_TWO, CARRIER_TWO).await,
        2
    );
    assert_eq!(
        carrier_revision(&connection, COLLECTION, CARRIER).await,
        2,
        "the first principal's carrier keeps the revision its own call left"
    );
    assert_eq!(
        carrier_assessors(&connection, COLLECTION_TWO, CARRIER_TWO).await,
        [PEER_TWO_PRINCIPAL]
    );
    assert_eq!(
        carrier_assessors(&connection, COLLECTION, CARRIER).await,
        [PRINCIPAL],
        "no second assessment landed on the first principal's carrier"
    );
    assert_eq!(
        collection_state(&connection, COLLECTION, CARRIER).await,
        untouched,
        "the second call leaves the first collection's rows, carrier revision and update stamp unchanged"
    );

    let mut recall = recall_arguments();
    recall["max_tokens"] = json!(4_000);
    let first_pack = expect_ok(
        first
            .adapter
            .invoke_tool(RECALL_CONTEXT, recall.clone())
            .await,
        "recall by the first principal",
    );
    assert_eq!(
        packed_record_ids(&first_pack),
        ["rec_market", "rec_north_gate"],
        "the first principal's memory page is served: {first_pack}"
    );
    assert_eq!(
        packed_knowledge_ids(&first_pack),
        ["ke_first_fact"],
        "the first principal's slot lists only its own routed collection, excluding its carrier: {first_pack}"
    );
    assert_eq!(
        first_pack["knowledge"][0]["canonical_name"], "the first mind's fact",
        "the first slot is the first Mind's entry: {first_pack}"
    );
    let mut second_recall = recall_arguments_in(SPACE_TWO);
    second_recall["max_tokens"] = json!(4_000);
    let second_pack = expect_ok(
        second
            .adapter
            .invoke_tool(RECALL_CONTEXT, second_recall)
            .await,
        "recall by the second principal",
    );
    assert_eq!(
        packed_record_ids(&second_pack),
        ["rec_market_two", "rec_north_gate_two"],
        "the second principal's memory page is served: {second_pack}"
    );
    assert_eq!(
        packed_knowledge_ids(&second_pack),
        ["ke_second_fact"],
        "the second Mind's slot lists its own collection and excludes its registered carrier: {second_pack}"
    );
    assert_eq!(
        second_pack["knowledge"][0]["canonical_name"], "the second mind's fact",
        "the second slot carries the second Mind's entry, never the first's: {second_pack}"
    );
    assert_eq!(
        second_pack["knowledge"][0]["body"]["summary"],
        "the knowledge of the second mind, not the first",
        "the content distinguishes the two Minds: {second_pack}"
    );
    let contamination: Vec<&str> = first_pack["knowledge"]
        .as_array()
        .expect("first knowledge")
        .iter()
        .filter_map(|entry| entry["entry_id"].as_str())
        .filter(|id| *id == "ke_second_fact")
        .collect();
    assert!(
        contamination.is_empty(),
        "the first Mind's recall never carries the second Mind's entry: {first_pack}"
    );

    let first_before = collection_state(&connection, COLLECTION, CARRIER).await;
    let second_before = collection_state(&connection, COLLECTION_TWO, CARRIER_TWO).await;
    let mut with_holder = deliberate_arguments();
    with_holder["holder"] =
        json!({ "kind": "knowledge_entry", "namespace": "mindcore", "id": CARRIER });
    let reject = expect_reject(
        first.adapter.invoke_tool(DELIBERATE, with_holder).await,
        "deliberate still naming the retired holder member",
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InvalidInput,
        "a retired holder member is the closed object's unknown-field refusal: {reject:?}"
    );
    assert_eq!(
        collection_state(&connection, COLLECTION, CARRIER).await,
        first_before,
        "a refused write settles nothing in either collection"
    );
    assert_eq!(
        collection_state(&connection, COLLECTION_TWO, CARRIER_TWO).await,
        second_before,
    );
}

/// A space that is no Mind — grants live, no registry row — reaches no carrier: a peer holding
/// `recall` and both knowledge grants in it is still refused, target-free, and nothing is written;
/// the same peer still recalls its memory there, with an empty knowledge slot.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_space_with_no_registry_row_reaches_no_carrier() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    sqlx::query("DELETE FROM minds WHERE space_id = ?")
        .bind(SPACE_TWO)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("drop the registry row");
    fixture
        .grant_in_second(
            "grt_route_peer_two",
            PEER_TWO_PRINCIPAL,
            &["recall", "knowledge_read", "knowledge_write"],
        )
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(NoChangeReasoner)),
            ..MindProviders::default()
        },
    );
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect_as(&surface, &PEER_TWO_SEED, &[DELIBERATE, RECALL_CONTEXT]).await;
    let reject = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments_in(SPACE_TWO))
            .await,
        "deliberate by a peer in a space with no registry row",
    );
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    assert!(
        reject
            .message
            .contains("the caller is not admitted to the named mind"),
        "the refusal is the admission rule: {reject:?}"
    );
    let refusal = format!("{reject:?}");
    assert!(
        !refusal.contains(COLLECTION),
        "the refusal names no collection: {refusal}"
    );
    let revision: i64 = sqlx::query_scalar(
        "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind(CARRIER)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the carrier revision");
    assert_eq!(
        revision, 1,
        "a refused carrier write leaves the entry untouched"
    );

    let mut arguments = recall_arguments_in(SPACE_TWO);
    arguments["max_tokens"] = json!(4_000);
    let recalled = expect_ok(
        session.adapter.invoke_tool(RECALL_CONTEXT, arguments).await,
        "recall by a peer in a space with no registry row",
    );
    assert_eq!(
        packed_record_ids(&recalled),
        ["rec_market_two", "rec_north_gate_two"]
    );
    assert_eq!(
        recalled["knowledge"],
        json!([]),
        "a space with no registry row reads its memory with an empty knowledge slot"
    );
}

/// A frozen Mind, through the composed surface: a granted caller is served every operation that
/// is not freeze-gated — its recall and the cognition read — while a freeze-gated one outside
/// SPOKE's maintenance allowlist answers `SpaceFrozen`, having passed admission and coverage, and
/// stages nothing. The freeze check follows admission, so only a granted caller ever reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_frozen_mind_serves_reads_and_refuses_a_freeze_gated_write() {
    let fixture = Fixture::open().await;
    fixture.grant("grt_capture", PRINCIPAL, &["capture"]).await;
    let connection = fixture.store.connection();
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(SPACE)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("freeze the Mind");
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(hello("runtime", &[]), None, MindProviders::default()),
    )
    .await;
    let session = connect(&surface, &[RECALL_CONTEXT, ABSORB, READ_COGNITION]).await;

    let mut recall = recall_arguments();
    recall["max_tokens"] = json!(4_000);
    let pack = expect_ok(
        session.adapter.invoke_tool(RECALL_CONTEXT, recall).await,
        "recall in a frozen Mind",
    );
    assert_eq!(
        packed_record_ids(&pack),
        ["rec_market", "rec_north_gate"],
        "a frozen Mind still serves its granted caller's recall: {pack}"
    );
    assert_eq!(
        packed_knowledge_ids(&pack),
        Vec::<&str>::new(),
        "the frozen Mind's slot serves no carrier and this fixture seeds no fact rows: {pack}"
    );

    let read = expect_ok(
        session
            .adapter
            .invoke_tool(READ_COGNITION, cognition_arguments(SPACE))
            .await,
        "the cognition read in a frozen Mind",
    );
    assert_eq!(read["carrier_revision"], 1);
    assert_eq!(read["records"], json!([]));

    let rejection = expect_reject(
        session
            .adapter
            .invoke_tool(ABSORB, absorb_arguments_in(SPACE))
            .await,
        "a capture into a frozen Mind",
    );
    assert_eq!(
        rejection.code,
        SpokeRejectCode::SpaceFrozen,
        "a freeze-gated operation outside the allowlist is the frozen refusal: {rejection:?}"
    );
    let staged: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count the candidates");
    assert_eq!(staged, 0, "a frozen Mind stages nothing");
}

/// Existence privacy: a peer admitted to nothing — no grant in either space — cannot tell an
/// existing Mind from an absent one. Both `space_id` variations are answered with the same
/// refusal, byte-equal, and neither call reaches the reasoner: it is installed so the tool is
/// advertised, and its evidence assertions would fail if the admission gate let a call through.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deliberate_cannot_distinguish_an_absent_mind_from_an_ungranted_one() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(NoChangeReasoner)),
            ..MindProviders::default()
        },
    );
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect_as(&surface, &PEER_TWO_SEED, &[DELIBERATE]).await;
    let existing = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments_in(SPACE_TWO))
            .await,
        "deliberate into an existing Mind the peer holds no grant in",
    );
    let absent = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments_in("spc_no_such_mind"))
            .await,
        "deliberate into a space that is no Mind at all",
    );
    assert_eq!(existing.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(
        existing, absent,
        "an ungranted Mind and an absent Mind must be the byte-same refusal"
    );
    assert!(
        existing.details.is_none(),
        "the refusal carries no details either way: {existing:?}"
    );
}

/// Pre-authorization reads only the caller's own rows: another principal's malformed grant row
/// in an existing Mind must not leak the space's existence through a storage error. The peer
/// holds no grants anywhere; the malformed row belongs to a stranger in `SPACE_TWO`, and the
/// answer for that space and for a space that is no Mind at all are byte-equal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_strangers_malformed_grant_row_cannot_leak_the_minds_existence() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, \
          context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_malformed_stranger', ?, NULL, 'prn_stranger', 'not-json', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(SPACE_TWO)
    .bind(NOW)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("seed the stranger's malformed grant");
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(NoChangeReasoner)),
            ..MindProviders::default()
        },
    );
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect_as(&surface, &PEER_TWO_SEED, &[DELIBERATE]).await;
    let poisoned = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments_in(SPACE_TWO))
            .await,
        "deliberate into a Mind carrying a stranger's malformed row",
    );
    let absent = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments_in("spc_no_such_mind"))
            .await,
        "deliberate into a space that is no Mind at all",
    );
    assert_eq!(
        poisoned, absent,
        "a stranger's malformed row and an absent Mind must be the byte-same refusal"
    );
    assert!(
        poisoned.details.is_none(),
        "the refusal carries no details either way: {poisoned:?}"
    );
}

/// Liveness is the adapter's one grant rule: an expiry that does not parse fails closed, so a
/// dead row covers nothing. With the caller's `recall` grant still live the Mind admits it and
/// the dead `knowledge_read` grant is the coverage gap that answers; once every row is dead the
/// answer is the one target-free admission refusal, and no carrier is read either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_with_an_unparseable_expiry_is_dead_to_deliberate() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    sqlx::query(
        "UPDATE memory_grants SET expires_at = 'not-a-time' WHERE grant_id = 'grt_knowledge'",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("corrupt the expiry");
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(NoChangeReasoner)),
            ..MindProviders::default()
        },
    );
    faces.principals = principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect(&surface, &[DELIBERATE]).await;
    let uncovered = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate with a dead knowledge_read grant",
    );
    assert_eq!(uncovered.code, SpokeRejectCode::NotAuthorized);
    assert!(
        uncovered.message.contains("knowledge_read"),
        "the dead row covers nothing, so the coverage refusal answers: {uncovered:?}"
    );
    assert_eq!(
        uncovered
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str),
        Some("terminal"),
        "a dead grant cannot be retried away: {uncovered:?}"
    );

    sqlx::query("UPDATE memory_grants SET expires_at = 'not-a-time' WHERE grant_id = 'grt_recall'")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("corrupt the recall expiry");
    let rejected = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate with every grant dead",
    );
    assert_eq!(rejected.code, SpokeRejectCode::NotAuthorized);
    assert!(
        rejected.details.is_none(),
        "an unparseable expiry fails closed as the plain admission refusal: {rejected:?}"
    );
}

/// Revocation is final at call time, and the refusal split is the plan's: the admission reads its
/// state once, on its own transaction, and never a cached yes. A revoked `knowledge_read` grant
/// on a caller the Mind still admits is the coverage gap; with every grant revoked the answer is
/// the one target-free admission refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_revoked_before_the_call_refuses_deliberate() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        None,
        MindProviders {
            reasoner: Some(Arc::new(NoChangeReasoner)),
            ..MindProviders::default()
        },
    );
    faces.principals = principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect(&surface, &[DELIBERATE]).await;
    sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2026-11-21T01:00:00Z' WHERE grant_id = 'grt_knowledge'",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("revoke the grant");
    let uncovered = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate after the knowledge grant is revoked",
    );
    assert_eq!(
        uncovered.code,
        SpokeRejectCode::NotAuthorized,
        "the revoked knowledge grant is the coverage answer: {uncovered:?}"
    );

    sqlx::query(
        "UPDATE memory_grants SET revoked_at = '2026-11-21T01:00:00Z' WHERE grant_id = 'grt_recall'",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("revoke the recall grant");
    let reject = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate after every grant is revoked",
    );
    assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    assert!(
        reject.details.is_none(),
        "a revoked grant is the plain admission refusal: {reject:?}"
    );
}

/// The plan's refusal order on the served `deliberate`: admission, then the workflow's subject
/// page and its revalidation, and only then the `knowledge_read` coverage. A caller whose recall
/// grant does not cover the named subject answers that refusal even though it also lacks
/// `knowledge_read`; once the subject is covered, the capability gap answers. No reasoner is
/// configured, so any path that reached the engine would answer differently again, and nothing is
/// written either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn deliberate_refuses_the_subject_before_the_knowledge_coverage() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    fixture.revoke("grt_recall").await;
    fixture.revoke("grt_knowledge").await;
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_recall_elsewhere', ?, 'subj_elsewhere', ?, '[\"recall\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(SPACE)
    .bind(PRINCIPAL)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the elsewhere recall grant");
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &[]),
            None,
            MindProviders {
                reasoner: Some(Arc::new(NoChangeReasoner)),
                ..MindProviders::default()
            },
        ),
    )
    .await;
    let session = connect(&surface, &[DELIBERATE]).await;

    let subject_first = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate whose recall grant covers another subject",
    );
    assert_eq!(
        subject_first.code,
        SpokeRejectCode::NotAuthorized,
        "the subject refusal answers: {subject_first:?}"
    );
    assert!(
        subject_first.message.contains("recall"),
        "the subject page's own refusal answers first: {subject_first:?}"
    );
    assert!(
        !subject_first.message.contains("knowledge_read"),
        "the capability gap must not pre-empt the subject refusal: {subject_first:?}"
    );

    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grt_recall_subject', ?, ?, ?, '[\"recall\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(SPACE)
    .bind(SUBJECT)
    .bind(PRINCIPAL)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the subject recall grant");
    let coverage = expect_reject(
        session
            .adapter
            .invoke_tool(DELIBERATE, deliberate_arguments())
            .await,
        "deliberate whose subject is covered but whose knowledge_read is missing",
    );
    assert_eq!(coverage.code, SpokeRejectCode::NotAuthorized);
    assert!(
        coverage.message.contains("knowledge_read"),
        "the coverage refusal answers once the subject is admitted: {coverage:?}"
    );
    assert_ne!(
        coverage, subject_first,
        "the two refusals are different answers in the plan's order"
    );
    assert_eq!(
        carrier_revision(&connection, COLLECTION, CARRIER).await,
        1,
        "neither refusal writes a judgment"
    );
}

/// One principal admitted to both Minds: each recall names its own `space_id` and answers that
/// Mind's content — entry id, canonical name and body summary — never the other's. Two different
/// principals would not pin this: a route keyed to the principal would pass either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_principal_recalls_each_mind_by_its_own_space_id() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant_in_second("grt_shared_peer", PRINCIPAL, &["recall", "knowledge_read"])
        .await;
    fixture
        .seed_entry(
            COLLECTION,
            "ke_first_fact",
            "the first mind's fact",
            "what the first mind currently holds",
        )
        .await;
    fixture
        .seed_entry(
            COLLECTION_TWO,
            "ke_second_fact",
            "the second mind's fact",
            "the knowledge of the second mind, not the first",
        )
        .await;
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(hello("runtime", &[]), None, MindProviders::default());
    faces.principals = principal_admission();
    let surface = surface(&serve, faces).await;

    let session = connect(&surface, &[RECALL_CONTEXT]).await;
    for (space, entry_id, name, summary) in [
        (
            SPACE,
            "ke_first_fact",
            "the first mind's fact",
            "what the first mind currently holds",
        ),
        (
            SPACE_TWO,
            "ke_second_fact",
            "the second mind's fact",
            "the knowledge of the second mind, not the first",
        ),
    ] {
        let mut arguments = recall_arguments_in(space);
        arguments["max_tokens"] = json!(4_000);
        let pack = expect_ok(
            session.adapter.invoke_tool(RECALL_CONTEXT, arguments).await,
            &format!("recall {space} by the shared principal"),
        );
        assert_eq!(
            packed_knowledge_ids(&pack),
            [entry_id],
            "{space}: the slot names this Mind's fact and excludes its carrier"
        );
        assert_eq!(
            pack["knowledge"][0]["canonical_name"], name,
            "{space}: the slot is this Mind's canonical name"
        );
        assert_eq!(
            pack["knowledge"][0]["body"]["summary"], summary,
            "{space}: the slot is this Mind's content"
        );
    }
    let first_pack = {
        let mut arguments = recall_arguments_in(SPACE);
        arguments["max_tokens"] = json!(4_000);
        expect_ok(
            session.adapter.invoke_tool(RECALL_CONTEXT, arguments).await,
            "recall the first Mind",
        )
    };
    assert!(
        !first_pack["knowledge"]
            .as_array()
            .expect("first knowledge")
            .iter()
            .any(|entry| entry["entry_id"] == "ke_second_fact"),
        "the first Mind's recall never carries the second Mind's entry: {first_pack}"
    );
}

/// Advertisement honesty for the optional face: the dialer claims `spoke-memory` in both
/// sessions, yet the op is denied while the host attaches no memory service and served verbatim
/// once it does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn memory_ops_are_served_only_when_the_host_attaches_the_face() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let absent = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory"]),
            None,
            MindProviders::default(),
        ),
    )
    .await;
    assert!(
        !capabilities(&absent).contains(&"spoke-memory"),
        "an unattached memory face is never advertised: {:?}",
        capabilities(&absent)
    );

    let session = connect(&absent, &["spoke-memory", RECALL_CONTEXT]).await;
    assert_wire_deny(
        MemoryPort::recall(&*session.adapter, &principal(), recall_request()).await,
        "memory.recall",
        "capability_missing",
    );
    drop(session);

    let attached = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory"]),
            Some(Arc::new(MemoryFace)),
            MindProviders::default(),
        ),
    )
    .await;
    assert!(
        capabilities(&attached).contains(&"spoke-memory"),
        "an attached memory face is advertised: {:?}",
        capabilities(&attached)
    );
    assert!(
        !capabilities(&attached).contains(&"spoke-memory-transfer"),
        "a bare service reports no operation and cannot claim the family: {:?}",
        capabilities(&attached)
    );
    let session = connect(&attached, &["spoke-memory"]).await;
    let body = expect_ok(
        MemoryPort::recall(&*session.adapter, &principal(), recall_request()).await,
        "the attached memory face",
    );
    let body = serde_json::to_value(body).expect("the memory response serializes");
    assert_eq!(
        body["engine_policy_version"], "loopback-memory-face",
        "the host's memory service answered the authenticated peer"
    );
    assert_eq!(body["total_authorized"], 7);
}

/// A host memory service that serves `memory.grants.list` through the adapter over one connection, so
/// the admin view of the listing can be driven on a signed session.
struct GrantsListFace {
    connection: ConnectionHandle,
    admission: MemoryAdmission,
}

#[async_trait]
impl RemoteMemoryService for GrantsListFace {
    async fn invoke(&self, peer_id: &str, op: &str, payload: Value) -> SpokeResult<Value> {
        if op != "memory.grants.list" {
            return spoke_reject(
                SpokeRejectCode::CapabilityPortMissing,
                format!("the fixture grants face does not serve {op}"),
                None,
            );
        }
        let principal = match (self.admission)(peer_id) {
            SpokeResult::Ok(principal) => principal,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the fixture grants face could not begin: {error}"),
                    None,
                )
            }
        };
        let mut tx = match lease.transaction().await {
            Ok(tx) => tx,
            Err(error) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the fixture grants face could not begin: {error}"),
                    None,
                )
            }
        };
        let stage = MemoryAdapter::new(true)
            .list_grants(&mut tx, &principal, payload)
            .await;
        let _ = tx.rollback().await;
        drop(lease);
        match stage {
            SpokeResult::Ok(MemoryStage::Ready(body)) => SpokeResult::Ok(body),
            SpokeResult::Ok(_) => spoke_reject(
                SpokeRejectCode::InternalError,
                "grants.list staged an outcome the fixture face cannot finish",
                None,
            ),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}

impl ServedMemory for GrantsListFace {}

/// The admin view of `memory.grants.list` over a signed session: an admin naming another principal
/// receives that principal's grant rows (not an empty page), the same admin naming none receives
/// the whole space's decodable set, a non-admin naming another principal still receives only its
/// own rows, and another principal's grant change moves the cursor marker an admin's page is
/// checked against.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_admin_grant_view_reads_the_space_and_moves_its_marker() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    fixture.grant("grt_admin_view", PRINCIPAL, &["admin"]).await;
    fixture
        .grant("grt_peer_two_recall", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    fixture
        .grant("grt_peer_two_capture", PEER_TWO_PRINCIPAL, &["capture"])
        .await;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES ('grant_a_bad', '{SPACE}', NULL, 'prn_stranger', CAST(X'80' AS TEXT), '[]', 0, \
          NULL, NULL, 1, '{NOW}')"
    )))
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the undecodable row");
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(
        hello("runtime", &[]),
        Some(Arc::new(GrantsListFace {
            connection: connection.clone(),
            admission: two_principal_admission(),
        })),
        MindProviders::default(),
    );
    faces.principals = two_principal_admission();
    let surface = surface(&serve, faces).await;

    let request = |payload: Value| -> MemoryGrantsListRequest {
        serde_json::from_value(payload).expect("the grants list request JSON matches the schema")
    };
    let granted = |result: SpokeResult<MemoryGrantsListResponse>| -> (Vec<String>, Value) {
        let response = expect_ok(result, "grants.list");
        let value = serde_json::to_value(response).expect("the grants list response serializes");
        let ids = value["grants"]
            .as_array()
            .expect("a grants array")
            .iter()
            .map(|grant| {
                grant["grant_id"]
                    .as_str()
                    .expect("every served grant names its id")
                    .to_string()
            })
            .collect();
        (ids, value["next_cursor"].clone())
    };

    let admin_session = connect(&surface, &["spoke-memory"]).await;
    let (named, _) = granted(
        MemoryPort::list_grants(
            &*admin_session.adapter,
            &principal(),
            request(json!({ "space_id": SPACE, "principal_id": PEER_TWO_PRINCIPAL })),
        )
        .await,
    );
    assert_eq!(
        named,
        ["grt_peer_two_capture", "grt_peer_two_recall"],
        "an admin naming another principal receives that principal's rows, not an empty page"
    );

    let (all, _) = granted(
        MemoryPort::list_grants(
            &*admin_session.adapter,
            &principal(),
            request(json!({ "space_id": SPACE })),
        )
        .await,
    );
    assert_eq!(
        all,
        [
            "grt_admin_view",
            "grt_knowledge",
            "grt_peer_two_capture",
            "grt_peer_two_recall",
            "grt_recall",
        ],
        "an admin naming no principal receives the whole space's decodable set: {all:?}"
    );
    assert!(
        !all.contains(&"grant_a_bad".to_string()),
        "the undecodable row is invisible to the admin page: {all:?}"
    );

    let peer_session = connect_as(&surface, &PEER_TWO_SEED, &["spoke-memory"]).await;
    let (own, _) = granted(
        MemoryPort::list_grants(
            &*peer_session.adapter,
            &principal_for(PEER_TWO_PRINCIPAL),
            request(json!({ "space_id": SPACE, "principal_id": PRINCIPAL })),
        )
        .await,
    );
    assert_eq!(
        own,
        ["grt_peer_two_capture", "grt_peer_two_recall"],
        "a non-admin naming another principal still receives only its own rows"
    );

    let (page, cursor) = granted(
        MemoryPort::list_grants(
            &*admin_session.adapter,
            &principal(),
            request(json!({ "space_id": SPACE, "limit": 1 })),
        )
        .await,
    );
    assert_eq!(page.len(), 1);
    let cursor = cursor
        .as_str()
        .unwrap_or_else(|| panic!("a bounded page advances: {cursor}"))
        .to_string();
    sqlx::query(
        "UPDATE memory_grants SET revision = 2, capabilities_json = '[\"recall\",\"capture\"]' \
         WHERE grant_id = 'grt_peer_two_recall'",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("change another principal's grant");
    let stale = expect_reject(
        MemoryPort::list_grants(
            &*admin_session.adapter,
            &principal(),
            request(json!({ "space_id": SPACE, "cursor": cursor })),
        )
        .await,
        "an admin cursor issued before another principal's grant changed",
    );
    assert_eq!(
        stale.code,
        SpokeRejectCode::CursorInvalid,
        "another principal's grant change moves the admin's marker: {stale:?}"
    );
}

/// The five §7.29–§7.33 operations over the real store. A service that reports all five earns
/// `spoke-memory-transfer`, and every op reaches the adapter through the signed session. The
/// service owns each op's transaction, so the export one create commits is the artifact the
/// later page, stage and activation read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn transfer_is_advertised_and_served_when_the_service_reports_all_five() {
    let fixture = Fixture::open().await;
    fixture
        .grant("grt_transfer", PRINCIPAL, &["transfer", "admin"])
        .await;
    let service = Arc::new(TransferService::new(
        fixture.store.connection(),
        principal_admission(),
    ));
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory", "spoke-memory-transfer"]),
            Some(service),
            MindProviders::default(),
        ),
    )
    .await;
    assert!(
        capabilities(&surface).contains(&"spoke-memory-transfer"),
        "a service that reports the whole family earns it: {:?}",
        capabilities(&surface)
    );
    let session = connect(&surface, &["spoke-memory", "spoke-memory-transfer"]).await;

    let created = wire(expect_ok(
        MemoryPort::create_export(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "idempotency_key": "t7-export" })),
        )
        .await,
        "memory.exports.create",
    ));
    assert_eq!(created["status"], "committed");
    let export_id = created["result"]["export_id"]
        .as_str()
        .expect("export id")
        .to_string();
    assert_eq!(
        created["result"]["chunk_count"],
        json!(1),
        "the loopback space exports as one chunk"
    );

    let page = wire(expect_ok(
        MemoryPort::get_export(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "export_id": export_id, "chunk_ordinal": 0 })),
        )
        .await,
        "memory.exports.get",
    ));
    let chunk = page["chunk"].clone();
    assert_eq!(chunk["export_id"], json!(export_id));

    let staged = wire(expect_ok(
        MemoryPort::stage_import(
            &*session.adapter,
            &principal(),
            typed(json!({
                "space_id": SPACE,
                "chunk": chunk.clone(),
                "conflict_policy": "rename_subject",
                "idempotency_key": "t7-stage",
            })),
        )
        .await,
        "memory.imports.stage",
    ));
    assert_eq!(staged["result"]["chunks_received"], json!(1));
    let import_id = staged["result"]["import_id"]
        .as_str()
        .expect("import id")
        .to_string();

    let discarded = wire(expect_ok(
        MemoryPort::discard_import(
            &*session.adapter,
            &principal(),
            typed(json!({
                "space_id": SPACE,
                "import_id": &import_id,
                "idempotency_key": "t7-discard",
            })),
        )
        .await,
        "memory.imports.discard",
    ));
    assert_eq!(discarded["result"]["discarded"], json!(true));

    let restaged = wire(expect_ok(
        MemoryPort::stage_import(
            &*session.adapter,
            &principal(),
            typed(json!({
                "space_id": SPACE,
                "chunk": chunk,
                "conflict_policy": "rename_subject",
                "idempotency_key": "t7-stage-again",
            })),
        )
        .await,
        "memory.imports.stage",
    ));
    let activated = wire(expect_ok(
        MemoryPort::activate_import(
            &*session.adapter,
            &principal(),
            typed(json!({
                "space_id": SPACE,
                "import_id": restaged["result"]["import_id"].as_str().expect("import id"),
                "idempotency_key": "t7-activate",
            })),
        )
        .await,
        "memory.imports.activate",
    ));
    assert_eq!(activated["status"], "committed");
}

/// The receipt a transfer commit returns is pollable on the same signed session: an
/// `OUTCOME_UNCERTAIN` outcome resolves through `memory.receipts.get`, which the service
/// reports beside the five transfer operations and dispatches over the same store.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_transfer_receipt_is_polled_on_the_same_signed_session() {
    let fixture = Fixture::open().await;
    fixture
        .grant("grt_transfer", PRINCIPAL, &["transfer", "admin"])
        .await;
    let service = Arc::new(TransferService::new(
        fixture.store.connection(),
        principal_admission(),
    ));
    assert!(
        service.operations().contains(&"memory.receipts.get"),
        "the service reports the op an uncertain commit is resolved through: {:?}",
        service.operations()
    );
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory", "spoke-memory-transfer"]),
            Some(service),
            MindProviders::default(),
        ),
    )
    .await;
    let session = connect(&surface, &["spoke-memory", "spoke-memory-transfer"]).await;
    session.wire.drain();

    let created = wire(expect_ok(
        MemoryPort::create_export(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "idempotency_key": "t7-poll-export" })),
        )
        .await,
        "memory.exports.create",
    ));
    let receipt_id = created["receipt_id"]
        .as_str()
        .expect("receipt id")
        .to_string();

    let polled = wire(expect_ok(
        MemoryPort::get_receipt(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "receipt_id": receipt_id })),
        )
        .await,
        "memory.receipts.get",
    ));
    assert_caller_absent(&session, "the receipt poll answer", ExpectsReceipt::Yes);
    assert_eq!(polled["receipt"]["op"], json!("memory.exports.create"));
    assert_eq!(polled["receipt"]["status"], json!("committed"));
    assert_eq!(polled["receipt"]["receipt_id"], json!(receipt_id));
    assert_eq!(
        polled["receipt"]["requester_principal_id"],
        json!(PRINCIPAL),
        "the poll answers the caller's own attribution of the request it made"
    );
}

fn typed<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("the request JSON matches its schema")
}

fn wire(value: impl serde::Serialize) -> Value {
    serde_json::to_value(value).expect("the response serializes")
}

/// The baseline face is never composed: the dialer claims `spoke-baseline`, the responder still
/// advertises none, and a real baseline op answers `op_unsupported`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_baseline_face_is_never_composed_or_advertised() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-baseline"]),
            None,
            MindProviders::default(),
        ),
    )
    .await;
    assert!(
        !capabilities(&surface).contains(&"spoke-baseline"),
        "no baseline provider is composed: {:?}",
        capabilities(&surface)
    );

    let session = connect(&surface, &["spoke-baseline", RECALL_CONTEXT]).await;
    assert_wire_deny(
        ScopeQueryPort::list_timeline_events(&*session.adapter, &scope_of(SCOPE_ID)).await,
        "port.scope.list_timeline_events",
        "op_unsupported",
    );
}

/// A tool the runtime does not serve: the dialer claims the id, the responder advertises neither
/// the capability nor a handler, and the invoke answers `op_unsupported`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unserved_tool_answers_op_unsupported() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(hello("runtime", &[]), None, MindProviders::default()),
    )
    .await;
    assert!(!capabilities(&surface).contains(&UNSERVED_TOOL));

    let session = connect(&surface, &[UNSERVED_TOOL, RECALL_CONTEXT]).await;
    assert_wire_deny(
        session.adapter.invoke_tool(UNSERVED_TOOL, json!({})).await,
        UNSERVED_TOOL,
        "op_unsupported",
    );
}

/// A family the host did not attach leaves composition and advertisement together: the manifest
/// names none of it, no face is composed, and a dialer that claims it is served a missing port.
///
/// The knowledge and history halves of the Stage 1 assertion moved to the composed-face tests: each
/// face is served when its `ServeFaces` flag asks for it, and absent — unadvertised and unserved —
/// when it does not. The adoption half moved there too once the face became per-Mind: what this
/// test still proves is the negative case, a surface that configured no source, whose adoption
/// answer is Connect's `capability_missing` rather than any Mind's refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_un_routed_face_answers_a_missing_port() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let claimed = ["spoke-knowledge-adoption"];
    let surface = surface(
        &serve,
        faces(hello("runtime", &claimed), None, MindProviders::default()),
    )
    .await;
    for capability in claimed {
        assert!(
            !capabilities(&surface).contains(&capability),
            "the un-routed face {capability} is not advertised: {:?}",
            capabilities(&surface)
        );
    }
    assert!(surface
        .ports_for_session("1733020800000000000-1")
        .await
        .as_knowledge()
        .is_none());
    assert!(surface
        .ports_for_session("1733020800000000000-1")
        .await
        .as_scoped_knowledge()
        .is_none());
    assert!(surface
        .ports_for_session("1733020800000000000-1")
        .await
        .as_history()
        .is_none());
    assert!(surface
        .ports_for_session("1733020800000000000-1")
        .await
        .as_adoption()
        .is_none());

    let session = connect(&surface, &[claimed[0], RECALL_CONTEXT]).await;
    let dialer = &*session.adapter;
    let adopt: KnowledgeAdoptRequest = serde_json::from_value(json!({
        "source_scope_id": SCOPE_ID,
        "source_entry_id": "ke_absent",
        "source_revision": 1,
        "destination_scope_id": SCOPE_ID,
        "idempotency_key": "un-routed",
    }))
    .expect("request JSON matches the schema");
    assert_wire_deny(
        AdoptionPort::adopt_knowledge_entry(dialer, &principal(), &scope_of(SCOPE_ID), &adopt)
            .await,
        "knowledge.adopt",
        "capability_missing",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_registration_reaches_its_handler_over_the_signed_session() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let mut faces = faces(hello("runtime", &[]), None, MindProviders::default());
    faces.tools = vec![ToolRegistration::new(
        host_tool_descriptor(),
        |_responder| {
            let handler: ToolHandler = Arc::new(|arguments: Value| {
                Box::pin(async move {
                    spoke_ok(json!({ "answered_by": HOST_TOOL, "arguments": arguments }))
                })
            });
            handler
        },
    )];
    let surface = surface(&serve, faces).await;
    assert!(
        capabilities(&surface).contains(&HOST_TOOL),
        "the host registration is advertised: {:?}",
        capabilities(&surface)
    );

    let session = connect(&surface, &[HOST_TOOL]).await;
    let result = expect_ok(
        session
            .adapter
            .invoke_tool(HOST_TOOL, json!({ "probe": 1 }))
            .await,
        "the host's own tool",
    );
    assert_eq!(
        result["answered_by"], HOST_TOOL,
        "the installed host handler answered: {result}"
    );
    assert_eq!(result["arguments"], json!({ "probe": 1 }));
}

/// An embedder whose serving identity the test rotates: it records every text it embeds, so a
/// recall's provider cost is a count rather than an inference.
struct RotatingEmbedder {
    first: EmbeddingIdentity,
    second: EmbeddingIdentity,
    second_active: AtomicBool,
    embedded: Mutex<Vec<String>>,
}

impl RotatingEmbedder {
    fn new(first: EmbeddingIdentity, second: EmbeddingIdentity) -> Self {
        Self {
            first,
            second,
            second_active: AtomicBool::new(false),
            embedded: Mutex::new(Vec::new()),
        }
    }

    /// The host rotating its embedder to the other serving identity.
    fn rotate(&self) {
        let active = self.second_active.load(Ordering::SeqCst);
        self.second_active.store(!active, Ordering::SeqCst);
    }

    fn embedded(&self) -> Vec<String> {
        self.embedded.lock().expect("embedded texts").clone()
    }
}

#[async_trait]
impl Embedder for RotatingEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(match self.second_active.load(Ordering::SeqCst) {
            true => &self.second,
            false => &self.first,
        })
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.embedded
            .lock()
            .expect("embedded texts")
            .extend(texts.iter().cloned());
        Ok(texts
            .iter()
            .map(|text| match text.contains("market") {
                true => vec![0.0, 1.0],
                false => vec![1.0, 0.0],
            })
            .collect())
    }
}

/// A serving identity over the same model, distinguished only by its version pin.
fn axes_identity(model_version: &str) -> EmbeddingIdentity {
    EmbeddingIdentity {
        provider_id: "local".to_string(),
        model_id: "axes".to_string(),
        model_version: model_version.to_string(),
        dim: 2,
    }
}

/// How many stored vectors one identity's partitions hold across memory records, document sections
/// and knowledge entries.
async fn vector_rows(connection: &ConnectionHandle, model_version: &str) -> i64 {
    let hash = expect_ok(
        mindcore_sqlite::vectors::identity_hash("local", "axes", model_version, 2),
        "hash the serving identity",
    );
    let memory: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_embedding_vectors WHERE identity_hash = ?")
            .bind(&hash)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count memory vectors");
    let sections: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM vectors WHERE identity_hash = ?")
        .bind(&hash)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count document vectors");
    let knowledge: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_vectors WHERE identity_hash = ?")
            .bind(&hash)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count knowledge vectors");
    memory + sections + knowledge
}

/// Seed both live records' vectors under `identity` through the vector write primitive the
/// runtime's write paths use. Queried recall and frame reads are read-pure and never write vectors.
async fn seed_memory_vectors(connection: &ConnectionHandle, identity: &EmbeddingIdentity) {
    let hash = expect_ok(
        mindcore_sqlite::vectors::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ),
        "hash the seeded identity",
    );
    let mut lease = connection.acquire().await.expect("conn");
    for (record_id, vector) in [
        ("rec_north_gate", [1.0f32, 0.0]),
        ("rec_market", [0.0f32, 1.0]),
    ] {
        expect_ok(
            mindcore_sqlite::vectors::upsert_record_vector(
                &mut *lease,
                record_id,
                &hash,
                1,
                &vector,
            )
            .await,
            "seed a memory record vector",
        );
    }
}

/// Seed one document-section vector and one knowledge-entry vector under `identity` so retirement
/// is proven against all three partitions.
async fn seed_document_and_knowledge_vectors(
    connection: &ConnectionHandle,
    identity: &EmbeddingIdentity,
) {
    let mut lease = connection.acquire().await.expect("conn");
    expect_ok(
        mindcore_sqlite::vectors::upsert_document_vector(
            &mut *lease,
            "collection",
            "doc",
            "section",
            "11111111111111111111111111111111",
            identity,
            &[1.0, 0.0],
        )
        .await,
        "seed document vector",
    );
    expect_ok(
        mindcore_sqlite::vectors::upsert_knowledge_vector(
            &mut *lease,
            "collection",
            "entry",
            1,
            identity,
            &[0.0, 1.0],
        )
        .await,
        "seed knowledge vector",
    );
}

/// The fixture recall with a query: only the query path writes a query slot and record vectors.
fn query_recall_arguments() -> Value {
    let mut arguments = recall_arguments();
    arguments["request"]["query"] = json!("north gate");
    arguments
}

/// Identity rotation has one supported host entry: retiring through the surface clears that
/// identity's query slot and deletes its stored partition, leaving another identity's slot and
/// rows warm and making a later recall under the retired identity recompute.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retiring_an_identity_clears_its_slot_and_partition() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let embedder = Arc::new(RotatingEmbedder::new(
        axes_identity("1"),
        axes_identity("2"),
    ));
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &[]),
            None,
            MindProviders {
                embedder: Some(embedder.clone()),
                ..MindProviders::default()
            },
        ),
    )
    .await;
    let session = connect(&surface, &[RECALL_CONTEXT]).await;

    // Vectors are seeded through the write primitive the runtime write paths use; the queried
    // recall below is read-pure and must not write any vector row.
    seed_memory_vectors(&connection, &axes_identity("1")).await;
    assert_eq!(
        vector_rows(&connection, "1").await,
        2,
        "identity 1 holds one vector per live record"
    );
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under identity 1",
    );
    assert_eq!(
        vector_rows(&connection, "1").await,
        2,
        "a queried recall under identity 1 writes no vectors"
    );

    embedder.rotate();
    seed_memory_vectors(&connection, &axes_identity("2")).await;
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under identity 2",
    );
    assert_eq!(
        vector_rows(&connection, "2").await,
        2,
        "identity 2 holds one vector per live record"
    );
    seed_document_and_knowledge_vectors(&connection, &axes_identity("1")).await;
    seed_document_and_knowledge_vectors(&connection, &axes_identity("2")).await;
    assert_eq!(
        vector_rows(&connection, "1").await,
        4,
        "identity 1 holds memory, document and knowledge rows"
    );
    assert_eq!(
        vector_rows(&connection, "2").await,
        4,
        "identity 2 holds memory, document and knowledge rows"
    );

    let deleted = expect_ok(
        surface.retire_embedding_identity(&axes_identity("1")).await,
        "retire identity 1 through the surface",
    );
    assert_eq!(
        deleted, 4,
        "retirement reports the rows deleted from all three partitions"
    );
    assert_eq!(
        vector_rows(&connection, "1").await,
        0,
        "the retired memory, document and knowledge partitions are empty"
    );
    assert_eq!(
        vector_rows(&connection, "2").await,
        4,
        "another identity's three partitions survive"
    );

    let before = embedder.embedded().len();
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under identity 2 after the retirement",
    );
    assert_eq!(
        embedder.embedded().len(),
        before,
        "another identity's query slot survives the retirement"
    );

    embedder.rotate();
    let before = embedder.embedded().len();
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under the retired identity",
    );
    let mut reembedded = embedder.embedded()[before..].to_vec();
    reembedded.sort();
    assert_eq!(
        reembedded,
        [
            "north gate",
            "the market opens at dawn",
            "the north gate is closed",
        ],
        "the retired identity re-embeds its query and its rows"
    );
    assert_eq!(
        vector_rows(&connection, "1").await,
        0,
        "queried recall writes no vectors into the retired identity's partition"
    );
}

/// Retiring the identity whose query slot is warm clears that slot: the next recall under it
/// re-embeds its query instead of reusing a vector its deleted rows no longer back. A different
/// identity's warm slot outlives a retirement that names another identity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn retiring_a_warm_identity_forces_its_next_query_embed() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let embedder = Arc::new(RotatingEmbedder::new(
        axes_identity("1"),
        axes_identity("2"),
    ));
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &[]),
            None,
            MindProviders {
                embedder: Some(embedder.clone()),
                ..MindProviders::default()
            },
        ),
    )
    .await;
    let session = connect(&surface, &[RECALL_CONTEXT]).await;

    seed_memory_vectors(&connection, &axes_identity("1")).await;
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under identity 1",
    );
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "second recall under identity 1",
    );
    let warm = embedder.embedded().len();
    assert_eq!(
        vector_rows(&connection, "1").await,
        2,
        "identity 1 holds one vector per live record"
    );

    let deleted = expect_ok(
        surface.retire_embedding_identity(&axes_identity("1")).await,
        "retire the warm identity 1",
    );
    assert_eq!(deleted, 2, "retirement reports the rows it deleted");
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under the retired identity 1",
    );
    let mut reembedded = embedder.embedded()[warm..].to_vec();
    reembedded.sort();
    assert_eq!(
        reembedded,
        [
            "north gate",
            "the market opens at dawn",
            "the north gate is closed",
        ],
        "the retired identity re-embeds its query instead of reusing the cleared slot"
    );
    assert_eq!(
        vector_rows(&connection, "1").await,
        0,
        "queried recall writes no vectors into the retired identity's partition"
    );

    embedder.rotate();
    seed_memory_vectors(&connection, &axes_identity("2")).await;
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under identity 2",
    );
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "second recall under identity 2",
    );
    // Refill identity 1 through the explicit write primitive while identity 2's slot is warm.
    seed_memory_vectors(&connection, &axes_identity("1")).await;
    let warm = embedder.embedded().len();
    let deleted = expect_ok(
        surface.retire_embedding_identity(&axes_identity("1")).await,
        "retire identity 1 while identity 2's slot is warm",
    );
    assert_eq!(
        deleted, 2,
        "the refilled identity 1 partition is retired again"
    );
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall under identity 2 after retiring identity 1",
    );
    assert_eq!(
        embedder.embedded().len(),
        warm,
        "another identity's query slot survives the retirement"
    );
    assert_eq!(
        vector_rows(&connection, "2").await,
        2,
        "another identity's rows survive the retirement"
    );
}

/// A host memory service that routes `memory.spaces.create` to the adapter over one connection, so a
/// peer creates a Mind on a signed session. The service is the caller of the transaction, as
/// `TransferService` is: `BEGIN IMMEDIATE`, the adapter, then commit only after `Ready`.
struct CreateSpaceFace {
    connection: ConnectionHandle,
    admission: MemoryAdmission,
    create_admission: CreateAdmission,
}

/// The create face's lost-acknowledgement answer: the commit was not confirmed, so the caller
/// cannot know whether the Mind was written — only the receipt names which outcome to resolve.
///
/// The receipt id comes from the `Ready` body the adapter staged, which is the committed receipt
/// the transaction wrote; the answer claims no commit outcome either way.
fn create_commit_uncertain(body: &Value, error: impl std::fmt::Display) -> SpokeReject {
    let mut details = Map::new();
    details.insert("retry_class".to_string(), json!("uncertain"));
    if let Some(receipt_id) = body.get("receipt_id").cloned() {
        details.insert("receipt_id".to_string(), receipt_id);
    }
    SpokeReject {
        code: SpokeRejectCode::OutcomeUncertain,
        message: format!("memory.spaces.create commit was not confirmed: {error}"),
        details: Some(details),
    }
}

/// A lost commit acknowledgement names the receipt and claims no outcome: the caller resolves it
/// through `memory.receipts.get` rather than reading the answer as a create or a refusal.
#[test]
fn a_lost_create_commit_names_the_receipt_and_claims_no_outcome() {
    let body = json!({
        "schema_version": 1,
        "receipt_id": "rct_create",
        "status": "committed",
        "result": { "space_id": "spc_wire", "created": true, "status": "active", "revision": 1 },
    });
    let reject = create_commit_uncertain(&body, "the connection went away");
    assert_eq!(reject.code, SpokeRejectCode::OutcomeUncertain);
    let details = reject
        .details
        .expect("the uncertain answer carries details");
    assert_eq!(details["receipt_id"], json!("rct_create"));
    assert_eq!(details["retry_class"], json!("uncertain"));
    assert!(
        !reject.message.contains("committed") && !reject.message.contains("not committed"),
        "the answer claims no commit outcome: {}",
        reject.message
    );
}

#[async_trait]
impl RemoteMemoryService for CreateSpaceFace {
    async fn invoke(&self, peer_id: &str, op: &str, payload: Value) -> SpokeResult<Value> {
        if op != "memory.spaces.create" {
            return spoke_reject(
                SpokeRejectCode::CapabilityPortMissing,
                format!("the fixture create face does not serve {op}"),
                None,
            );
        }
        let principal = match (self.admission)(peer_id) {
            SpokeResult::Ok(principal) => principal,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the fixture create face could not begin: {error}"),
                    None,
                )
            }
        };
        let mut tx = match lease.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(error) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the fixture create face could not begin: {error}"),
                    None,
                )
            }
        };
        let stage = MemoryAdapter::new(false)
            .with_create_admission(self.create_admission.clone())
            .create_space(&mut tx, &principal, payload)
            .await;
        match stage {
            SpokeResult::Ok(MemoryStage::Ready(body)) => match tx.commit().await {
                Ok(()) => SpokeResult::Ok(body),
                Err(error) => SpokeResult::Reject(create_commit_uncertain(&body, error)),
            },
            SpokeResult::Ok(_) => spoke_reject(
                SpokeRejectCode::InternalError,
                "create staged an outcome the fixture face cannot finish",
                None,
            ),
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                drop(lease);
                SpokeResult::Reject(reject)
            }
        }
    }
}

impl ServedMemory for CreateSpaceFace {}

/// The signed create path: a peer creates a Mind over the wire, replays under the same key, and
/// repeats under a fresh key. The create writes one default grant row carrying the seven
/// capabilities; the replay writes nothing; the repeat changes no space, grant or revision. No
/// answer carries the caller binding the served knowledge port reads from a scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_creates_a_mind_through_the_signed_loopback() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory"]),
            Some(Arc::new(CreateSpaceFace {
                connection: connection.clone(),
                admission: principal_admission(),
                create_admission: CreateAdmission::policy(|caller, space| {
                    caller == PRINCIPAL && space == "spc_wire"
                }),
            })),
            MindProviders::default(),
        ),
    )
    .await;
    assert!(
        capabilities(&surface).contains(&"spoke-memory"),
        "the attached create face advertises the memory family: {:?}",
        capabilities(&surface)
    );
    let session = connect(&surface, &["spoke-memory"]).await;
    session.wire.drain();

    let grants = |connection: ConnectionHandle, space: &'static str| async move {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_grants WHERE space_id = ?")
            .bind(space)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count the grants")
    };
    let receipts = |connection: ConnectionHandle, space: &'static str| async move {
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_receipts WHERE space_id = ?")
            .bind(space)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count the receipts")
    };
    let mind_rows = |connection: ConnectionHandle, space: &'static str| async move {
        let space_row = sqlx::query_scalar::<_, String>(
            "SELECT json_object('space_id', space_id, 'display_name', display_name, \
             'authority_host_id', authority_host_id, 'authority_generation', \
             authority_generation, 'status', status, 'revision', revision, \
             'created_at', created_at) FROM memory_spaces WHERE space_id = ?",
        )
        .bind(space)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the space row");
        let registry = sqlx::query_scalar::<_, String>(
            "SELECT json_object('space_id', space_id, 'knowledge_collection', \
             knowledge_collection, 'carrier_entry_id', carrier_entry_id) \
             FROM minds WHERE space_id = ?",
        )
        .bind(space)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the registry row");
        let carrier = sqlx::query_scalar::<_, String>(
            "SELECT json_object('entry_id', entry_id, 'revision', revision, 'payload', payload, \
             'history_floor_revision', history_floor_revision, \
             'cognition_head_seq', cognition_head_seq, 'superseded_by', superseded_by, \
             'created_at', created_at, 'updated_at', updated_at) \
             FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(format!("mind:{space}"))
        .bind(CARRIER)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the carrier entry");
        let grants: Vec<String> = sqlx::query_scalar(
            "SELECT json_object('grant_id', grant_id, 'principal_id', principal_id, \
             'subject_id', subject_id, 'capabilities_json', capabilities_json, \
             'context_ids_json', context_ids_json, 'shared_access', shared_access, \
             'expires_at', expires_at, 'revoked_at', revoked_at, 'revision', revision, \
             'created_at', created_at) \
             FROM memory_grants WHERE space_id = ? ORDER BY grant_id",
        )
        .bind(space)
        .fetch_all(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the grant rows");
        let row = |json: String| serde_json::from_str::<Value>(&json).expect("the row's json");
        (
            row(space_row),
            row(registry),
            row(carrier),
            grants
                .iter()
                .map(|grant| row(grant.clone()))
                .collect::<Vec<Value>>(),
        )
    };

    let created = wire(expect_ok(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": "spc_wire", "idempotency_key": "create-wire-1" })),
        )
        .await,
        "memory.spaces.create",
    ));
    assert_caller_absent(&session, "the create answer", ExpectsReceipt::Yes);
    assert_eq!(created["result"]["space_id"], json!("spc_wire"));
    assert_eq!(created["result"]["created"], json!(true));
    assert_eq!(created["result"]["status"], json!("active"));
    assert_eq!(created["result"]["revision"], json!(1));
    let first_receipt = created["receipt_id"].clone();
    let grants_after_create = grants(connection.clone(), "spc_wire").await;
    assert_eq!(
        grants_after_create, 1,
        "a create writes one default grant row"
    );
    assert_eq!(
        receipts(connection.clone(), "spc_wire").await,
        1,
        "a create records one committed receipt"
    );

    let (granted, grantee, subject, contexts, expires): (
        String,
        String,
        Option<String>,
        String,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT capabilities_json, principal_id, subject_id, context_ids_json, expires_at \
         FROM memory_grants WHERE space_id = 'spc_wire'",
    )
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the creator's grant row");
    assert_eq!(
        serde_json::from_str::<Value>(&granted).expect("capabilities json"),
        json!([
            "recall",
            "capture",
            "review",
            "records_write",
            "knowledge_read",
            "knowledge_write",
            "admin"
        ]),
        "the served create writes the same default grant set as the library"
    );
    assert_eq!(
        grantee, PRINCIPAL,
        "the default grant is issued to the creating principal"
    );
    assert_eq!(subject, None, "the default grant is space-wide");
    assert_eq!(contexts, "[]", "the default grant restricts no context");
    assert_eq!(expires, None, "the default grant never expires");

    let mind_before = mind_rows(connection.clone(), "spc_wire").await;
    assert_eq!(
        mind_before.1,
        json!({
            "space_id": "spc_wire",
            "knowledge_collection": "mind:spc_wire",
            "carrier_entry_id": CARRIER,
        }),
        "the create's registry row names the Mind's own collection and carrier"
    );
    assert_eq!(
        mind_before.3.len(),
        1,
        "the served create wrote exactly one grant: {:?}",
        mind_before.3
    );
    assert_eq!(mind_before.3[0]["principal_id"], json!(PRINCIPAL));
    assert_eq!(mind_before.3[0]["subject_id"], Value::Null);
    assert_eq!(mind_before.3[0]["context_ids_json"], json!("[]"));
    assert_eq!(mind_before.3[0]["expires_at"], Value::Null);
    assert_eq!(
        mind_before.3[0]["capabilities_json"],
        json!(granted),
        "the snapshot holds the same default capability set the query above pins"
    );

    let replay = wire(expect_ok(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": "spc_wire", "idempotency_key": "create-wire-1" })),
        )
        .await,
        "the replay of a create",
    ));
    assert_caller_absent(&session, "the replay answer", ExpectsReceipt::Yes);
    assert_eq!(replay["receipt_id"], first_receipt);
    assert_eq!(replay["result"], created["result"]);
    assert_eq!(
        grants(connection.clone(), "spc_wire").await,
        1,
        "a replay writes nothing"
    );
    assert_eq!(
        receipts(connection.clone(), "spc_wire").await,
        1,
        "a replay records no second receipt"
    );

    let repeat = wire(expect_ok(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": "spc_wire", "idempotency_key": "create-wire-2" })),
        )
        .await,
        "a repeat create under a fresh key",
    ));
    assert_caller_absent(&session, "the fresh-key repeat answer", ExpectsReceipt::Yes);
    assert_ne!(repeat["receipt_id"], first_receipt);
    assert_eq!(repeat["result"]["created"], json!(false));
    assert_eq!(
        repeat["result"]["revision"],
        json!(1),
        "the revision did not move"
    );
    assert_eq!(
        receipts(connection.clone(), "spc_wire").await,
        2,
        "a fresh key records its own receipt"
    );
    assert_eq!(
        grants(connection.clone(), "spc_wire").await,
        1,
        "a repeat writes no second grant row"
    );
    assert_eq!(
        mind_rows(connection.clone(), "spc_wire").await,
        mind_before,
        "a repeat writes nothing but its receipt"
    );
    let (status, revision): (String, i64) =
        sqlx::query_as("SELECT status, revision FROM memory_spaces WHERE space_id = ?")
            .bind("spc_wire")
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("the space row");
    assert_eq!(status, "active");
    assert_eq!(revision, 1, "a repeat changes no space");
    assert_eq!(
        session.adapter.state(),
        RemoteAdapterState::Established,
        "every call stayed on the one signed session"
    );
}

/// Under the default fail-closed `CreateAdmission::DenyAll`, a signed peer calling
/// `memory.spaces.create` receives the exact same undetailed `NOT_AUTHORIZED` for both an existing
/// Mind and a free id, with zero receipts or spaces created.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_create_under_default_policy_denies_existing_and_free_ids_identically() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory"]),
            Some(Arc::new(CreateSpaceFace {
                connection: connection.clone(),
                admission: principal_admission(),
                create_admission: CreateAdmission::DenyAll,
            })),
            MindProviders::default(),
        ),
    )
    .await;
    let session = connect(&surface, &["spoke-memory"]).await;
    session.wire.drain();

    let existing = expect_reject(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "idempotency_key": "wire-deny-existing" })),
        )
        .await,
        "default deny on existing Mind",
    );
    assert_caller_absent(
        &session,
        "the existing default-deny refusal",
        ExpectsReceipt::No,
    );
    let free = expect_reject(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": "spc_unclaimed", "idempotency_key": "wire-deny-free" })),
        )
        .await,
        "default deny on free Mind id",
    );
    assert_caller_absent(
        &session,
        "the free default-deny refusal",
        ExpectsReceipt::No,
    );

    assert_eq!(existing.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(existing.code, free.code);
    assert_eq!(existing.message, free.message);
    assert!(existing.details.is_none());
    assert_eq!(existing.details, free.details);

    let spaces: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_spaces WHERE space_id = 'spc_unclaimed'")
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count spaces");
    let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts")
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count receipts");
    assert_eq!(spaces, 0, "denied create must write no space");
    assert_eq!(receipts, 0, "denied create must stage no receipt");
}

/// A peer permitted by the host's create-admission policy but without space-wide `admin` on an
/// existing Mind cannot create over it, and the answer is the fixed admission refusal — never the
/// library's `MIND_ALREADY_EXISTS`, which names the id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_create_of_an_existing_mind_without_admin_learns_nothing() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory"]),
            Some(Arc::new(CreateSpaceFace {
                connection: connection.clone(),
                admission: principal_admission(),
                create_admission: CreateAdmission::policy(|caller, space| {
                    caller == PRINCIPAL && space == SPACE
                }),
            })),
            MindProviders::default(),
        ),
    )
    .await;
    let session = connect(&surface, &["spoke-memory"]).await;
    session.wire.drain();

    let refusal = expect_reject(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "idempotency_key": "create-wire-no-admin" })),
        )
        .await,
        "an existing-Mind create without admin",
    );
    assert_caller_absent(&session, "the no-admin refusal", ExpectsReceipt::No);
    assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
    assert!(
        refusal.details.is_none(),
        "the create refusal carries no details: {refusal:?}"
    );
    for needle in [PRINCIPAL, SPACE] {
        assert!(
            !refusal.message.contains(needle),
            "the create refusal names neither the caller nor the space ({needle}): {refusal:?}"
        );
    }
    assert!(
        !refusal.message.contains("already exists"),
        "the answer is never the taken-id refusal: {refusal:?}"
    );
    let receipts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts WHERE space_id = ?")
            .bind(SPACE)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count the receipts");
    assert_eq!(receipts, 0, "a refused create stages no receipt");
}

/// A frozen Mind under its admin answers `SPACE_FROZEN` on the wire, and writes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_create_of_a_frozen_mind_answers_space_frozen() {
    let fixture = Fixture::open().await;
    fixture.grant("grt_admin", PRINCIPAL, &["admin"]).await;
    let connection = fixture.store.connection();
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(SPACE)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("freeze the Mind");
    let (_dir, serve) = fixture.serve();
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &["spoke-memory"]),
            Some(Arc::new(CreateSpaceFace {
                connection: connection.clone(),
                admission: principal_admission(),
                create_admission: CreateAdmission::policy(|caller, space| {
                    caller == PRINCIPAL && space == SPACE
                }),
            })),
            MindProviders::default(),
        ),
    )
    .await;
    let session = connect(&surface, &["spoke-memory"]).await;
    session.wire.drain();

    let refusal = expect_reject(
        MemoryPort::create_space(
            &*session.adapter,
            &principal(),
            typed(json!({ "space_id": SPACE, "idempotency_key": "create-wire-frozen" })),
        )
        .await,
        "a create into a frozen Mind",
    );
    assert_caller_absent(&session, "the frozen refusal", ExpectsReceipt::No);
    assert_eq!(
        refusal.code,
        SpokeRejectCode::SpaceFrozen,
        "a frozen Mind answers the frozen refusal: {refusal:?}"
    );
    let receipts: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts WHERE space_id = ?")
            .bind(SPACE)
            .fetch_one(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("count the receipts");
    assert_eq!(receipts, 0, "a frozen Mind stages no receipt");
}

/// The absence walk is not vacuous, and its one permitted occurrence is narrow: a receipt's own
/// `requester_principal_id`, at a receipt's own path, holding the expected scalar, on an answer
/// that expects a receipt. Everything else — another key, another path, a nested value, a
/// different principal, a principal used as an object key, a key that merely spells a receipt
/// path, or any receipt on a refusal — is a leak.
#[test]
fn the_caller_absence_walk_catches_a_leak_under_any_key() {
    let frame =
        |body: &str| -> Value { serde_json::from_str(body).expect("the fixture frame is JSON") };
    let leaks = |body: &str, expects| -> Vec<String> {
        caller_leaks(&frame(body), &[PRINCIPAL], expects, &mut Vec::new())
    };
    for clean in [
        r#"{"payload":{"receipt_id":"rct_1","requester_principal_id":"prn_loopback"}}"#,
        r#"{"payload":{"receipt":{"receipt_id":"rct_1","requester_principal_id":"prn_loopback"}}}"#,
    ] {
        assert_eq!(
            leaks(clean, ExpectsReceipt::Yes),
            Vec::<String>::new(),
            "the walk accepts the receipt's own attribution: {clean}"
        );
    }

    for leak in [
        r#"{"payload":{"result":{"space":"prn_loopback"}}}"#,
        r#"{"extensions":{"mindcore_caller":{"principal":"p"}}}"#,
        r#"{"payload":{"items":["ok","mindcore_caller"]}}"#,
        r#"{"payload":{"result":{"requester_principal_id":"prn_loopback"}}}"#,
        r#"{"payload":{"receipt_id":"rct_1","requester_principal_id":{"mindcore_caller":{"principal":"prn_loopback"}}}}"#,
        r#"{"payload":{"prn_loopback":"value"}}"#,
        r#"{"payload":{"receipt_id":"rct_1","requester_principal_id":"prn_other"}}"#,
        r#"{"payload":{"receipt":{"receipt_id":"rct_1","requester_principal_id":["prn_loopback"]}}}"#,
        r#"{"payload.receipt":{"receipt_id":"rct_1","requester_principal_id":"prn_other"}}"#,
        r#"{"payload.receipt":{"receipt_id":"rct_1","requester_principal_id":"prn_loopback"}}"#,
    ] {
        assert_eq!(
            leaks(leak, ExpectsReceipt::Yes).len(),
            1,
            "the walk names the leak in: {leak}"
        );
    }

    for refusal in [
        r#"{"error":{"details":{"receipt_id":"rct_1","requester_principal_id":"prn_loopback"}}}"#,
        r#"{"payload":{"receipt_id":"rct_1","requester_principal_id":"prn_loopback"}}"#,
        r#"{"payload":{"receipt":{"receipt_id":"rct_1","requester_principal_id":"prn_loopback"}}}"#,
    ] {
        assert_eq!(
            leaks(refusal, ExpectsReceipt::No).len(),
            2,
            "a refusal carrying receipt attribution is two leaks — the receipt and the caller: \
             {refusal}"
        );
    }
}

/// One plain entry a served put creates: no cognition module, so the store validates only its
/// own write bookkeeping.
fn served_entry(entry_id: &str, summary: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some(summary.to_string()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} name"))
            .expect("non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: "note".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: None,
        schema_version: std::num::NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            }))
            .expect("a valid Fact source anchor"),
        ),
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

/// One entry carrying a current-view cognition record whose holder is the entry itself: the
/// shape a served put appends through, so the cognition append is a served write and not removed.
fn served_entry_with_cognition(entry_id: &str, record_id: &str) -> KnowledgeEntry {
    let mut entry = served_entry(entry_id, "a carrier with one belief");
    let mut modules = HashMap::new();
    modules.insert(
        KnowledgeEntryModulesKey::try_from("cognition").expect("valid module key"),
        KnowledgeEntryModulesValue::from(
            json!({
                "records": [{
                    "kind": "belief",
                    "order": 1,
                    "record_id": record_id,
                    "holder": {
                        "kind": "knowledge_entry",
                        "id": entry_id,
                        "namespace": "mindcore",
                    },
                    "target": {
                        "carrier": {
                            "kind": "knowledge_entry",
                            "id": CARRIER,
                            "namespace": "mindcore",
                        },
                        "target_id": "prop_north_gate_closed",
                        "kind": "proposition",
                    },
                    "assessor": {
                        "kind": "knowledge_entry",
                        "id": entry_id,
                        "namespace": "mindcore",
                    },
                    "assessor_role": "holder_self_report",
                    "basis": {
                        "kind": "evidence",
                        "evidence": [{
                            "kind": "memory_record",
                            "id": "rec_north_gate",
                            "namespace": "mindcore",
                        }],
                    },
                    "assessment_context": {"context_id": "ctx_dusk_at_the_gate"},
                    "effective_at": "2026-11-19T18:00:00Z",
                    "assessed_at": "2026-11-19T18:05:00Z",
                    "view": "current",
                    "q": {
                        "value": 0.4,
                        "assertion": "belief_attribution",
                        "method": "single_self_report",
                        "calibration": "uncalibrated",
                    },
                    "extensions": {},
                }],
                "world_facts": [],
                "extensions": {},
            })
            .as_object()
            .expect("cognition module is an object")
            .clone(),
        ),
    );
    entry.modules = modules;
    entry
}

/// The scope a request declares: an admitted Mind, and any extension namespace the caller sends.
fn request_scope(scope_id: &str, extensions: Option<Value>) -> Scope {
    let mut scope = json!({ "scope_id": scope_id });
    if let Some(extensions) = extensions {
        scope["extensions"] = extensions;
    }
    serde_json::from_value(scope).expect("scope JSON matches the schema")
}

/// Every served operation answers the one knowledge-scope refusal: no existence detail, no
/// admission detail, and nothing about the caller.
fn assert_scope_refusal<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    let reject = expect_reject(result, context);
    assert_eq!(
        reject.code,
        SpokeRejectCode::NotAuthorized,
        "{context}: the fixed knowledge-scope refusal: {reject:?}"
    );
    assert_eq!(
        reject.message, "knowledge scope not authorized",
        "{context}: Connect's own admission-deny words"
    );
    assert!(
        reject.details.is_none(),
        "{context}: the refusal carries no details: {reject:?}"
    );
    reject
}

/// A surface whose knowledge face is composed, over the fixture's Mind.
async fn knowledge_surface(serve: &MindcoreServe, principals: MemoryAdmission) -> MindcoreSurface {
    let mut faces = faces(
        hello("runtime", &KNOWLEDGE_CAPABILITIES),
        None,
        MindProviders::default(),
    );
    faces.knowledge = true;
    faces.principals = principals;
    surface(serve, faces).await
}

/// The three peer-boundary clauses of the tenant-selection acceptance, driven the way a caller
/// reaches the face: a real signed hello, the connection's `ports_for_session`, and the wire ops.
mod tenant_boundary {
    use std::collections::BTreeMap;

    use super::*;
    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_sqlite::minds::CreateMind;
    use mindcore_sqlite::TenantAuthorities;

    /// The peer table the admission and the dedup selection share: peer → (principal, tenant).
    fn peer_rows(rows: &[(&str, &str, &str)]) -> (MemoryAdmission, Arc<BTreeMap<String, String>>) {
        let mut by_peer = BTreeMap::new();
        let mut by_principal = BTreeMap::new();
        for (peer, principal, tenant) in rows {
            by_peer.insert(
                peer.to_string(),
                (principal.to_string(), tenant.to_string()),
            );
            by_principal.insert(principal.to_string(), tenant.to_string());
        }
        let admission: MemoryAdmission = Arc::new(move |peer: &str| match by_peer.get(peer) {
            Some((principal_id, tenant)) => spoke_ok(
                serde_json::from_value(json!({
                    "principal_id": principal_id,
                    "extensions": { "mindcore": { "tenant": tenant } },
                }))
                .expect("principal JSON matches the schema"),
            ),
            None => spoke_reject(
                SpokeRejectCode::NotAuthorized,
                format!("peer {peer} holds no admission"),
                None,
            ),
        });
        (admission, Arc::new(by_principal))
    }

    /// An authority root with `tenants` created, and `acme`'s database opened through the production
    /// path so its schema exists.
    async fn root_with(tenants: &[&str]) -> TempDir {
        let dir = TempDir::new().expect("authority root");
        for tenant in tenants {
            std::fs::create_dir_all(dir.path().join("tenants").join(tenant))
                .expect("create the tenant directory");
            MindStore::open(
                &dir.path()
                    .join("tenants")
                    .join(tenant)
                    .join("authority.sqlite3"),
            )
            .await
            .expect("open the tenant's authority")
            .close()
            .await;
        }
        dir
    }

    /// One Mind id, one collection and one entry id in `tenant`, with `owner`'s Mind and an
    /// optional extra grant for `reader`.
    async fn seed_tenant(
        root: &std::path::Path,
        tenant: &str,
        owner: &str,
        reader: Option<&str>,
        entry: Option<(&str, &str)>,
    ) -> MindStore {
        let store = MindStore::open(&root.join("tenants").join(tenant).join("authority.sqlite3"))
            .await
            .expect("open the tenant's authority");
        let mut lease = store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut tx,
                &CreateMind {
                    mind_id: Some(MindId::new(SPACE)),
                    display_name: None,
                    owner: CallerId::new(owner),
                },
            )
            .await,
            "create the Mind in the tenant",
        );
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        if let Some(reader) = reader {
            sqlx::query(
                "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                  context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
            )
            .bind(format!("grt_{tenant}_reader"))
            .bind(SPACE)
            .bind(reader)
            .bind(json!(["knowledge_read"]).to_string())
            .bind(NOW)
            .execute(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("seed the reader's grant");
        }
        if let Some((entry_id, summary)) = entry {
            let collection = mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(SPACE));
            let scoped =
                store.knowledge(mindcore_base::knowledge::KnowledgeScope::new(&collection));
            expect_ok(
                scoped
                    .put_knowledge_entry(served_entry(entry_id, summary), None)
                    .await,
                "seed the tenant's entry",
            );
        }
        store
    }

    /// A surface over `root`, serving `tenant`'s authority via `TenantAuthorities` so the surface
    /// and tenant cache share one connection and one owner claim.
    async fn surface_over(
        root: &std::path::Path,
        tenant: &str,
        rows: &[(&str, &str, &str)],
        with: fn(&mut ServeFaces),
    ) -> (MindcoreSurface, TempDir) {
        let tenants = Arc::new(match TenantAuthorities::open(root.to_path_buf()).await {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        });
        let tenant_db = expect_ok(tenants.for_tenant(tenant).await, tenant);
        let store = MindStore::from_tenant(
            &tenant_db,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let (principals, principal_tenants) = peer_rows(rows);
        let mut faces = super::faces(
            super::hello("runtime", &KNOWLEDGE_CAPABILITIES),
            None,
            MindProviders::default(),
        );
        faces.knowledge = true;
        faces.principals = principals;
        faces.principal_tenants = principal_tenants;
        with(&mut faces);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        let host = TempDir::new().expect("journal directory");
        let serve = expect_ok(
            MindcoreServe::new(
                store,
                tenants,
                repos,
                false,
                mindcore_runtime::journal_dir(host.path().to_path_buf()),
            ),
            "the serve assembly",
        );
        let surface = expect_ok(serve.surface(faces).await, "assemble the surface");
        (surface, host)
    }

    /// [`surface_over`] that also returns the served connection, so a caller can read through the
    /// one owner instead of opening the file again.
    async fn surface_over_owned(
        root: &std::path::Path,
        database: &std::path::Path,
        rows: &[(&str, &str, &str)],
        with: fn(&mut ServeFaces),
    ) -> (MindcoreSurface, TempDir, crate::ConnectionHandle) {
        let store = MindStore::open(database)
            .await
            .expect("open the serving database");
        surface_over_store(store, root, rows, with).await
    }

    /// [`surface_over_owned`] serving a store the caller already opened: the caller keeps the
    /// returned handle, so one owner serves the file and answers its reads.
    async fn surface_over_store(
        store: MindStore,
        root: &std::path::Path,
        rows: &[(&str, &str, &str)],
        with: fn(&mut ServeFaces),
    ) -> (MindcoreSurface, TempDir, crate::ConnectionHandle) {
        let tenants = Arc::new(match TenantAuthorities::open(root.to_path_buf()).await {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        });
        let connection = store.connection();
        let (principals, principal_tenants) = peer_rows(rows);
        let mut faces = super::faces(
            super::hello("runtime", &KNOWLEDGE_CAPABILITIES),
            None,
            MindProviders::default(),
        );
        faces.principals = principals;
        faces.principal_tenants = principal_tenants;
        with(&mut faces);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        let serve = expect_ok(
            MindcoreServe::new(store, tenants, repos, false, |_targets: &[Value]| Ok(())),
            "the serve assembly",
        );
        let surface = expect_ok(serve.surface(faces).await, "assemble the surface");
        let host = TempDir::new().expect("host database");
        (surface, host, connection)
    }

    fn knowledge_only(faces: &mut ServeFaces) {
        faces.knowledge = true;
    }

    /// AC: `read_container_view` is advertised on the composed knowledge face and served through
    /// the manifest's tool path: the peer's principal, its tenant and the Mind registry row admit
    /// the call, and the answer is the bounded container view rather than `op_unsupported`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_container_view_tool_is_advertised_and_served() {
        let root = root_with(&["acme"]).await;
        let store = seed_tenant(root.path(), "acme", "p_wren", Some("p_wren"), None).await;
        store.close().await;

        let dialer = dialer_peer_id();
        let (surface, _host) = surface_over(
            root.path(),
            "acme",
            &[(&dialer, "p_wren", "acme")],
            knowledge_only,
        )
        .await;
        assert!(
            capabilities(&surface).contains(&READ_CONTAINER_VIEW),
            "the composed knowledge face advertises the container read"
        );
        assert_eq!(
            surface
                .manifest
                .tools
                .iter()
                .filter(|tool| tool.capability_id.as_str() == READ_CONTAINER_VIEW)
                .count(),
            1,
            "the tool has exactly one descriptor"
        );
        let namespace = spoke_schemas::host_capability_manifest::ExtensionKey::try_from("mindcore")
            .expect("the carrier namespace matches the extension pattern");
        let features = surface
            .manifest
            .extensions
            .get(&namespace)
            .and_then(|extensions| extensions.get("features"))
            .expect("the manifest declares the carrier features");
        assert!(
            features
                .as_array()
                .expect("features is an array")
                .contains(&json!("knowledge.read_container_view")),
            "the container read is a declared feature"
        );

        let session = connect(
            &surface,
            &[
                "spoke-knowledge",
                "spoke-knowledge-scoped",
                READ_CONTAINER_VIEW,
            ],
        )
        .await;
        match session
            .adapter
            .invoke_tool(
                READ_CONTAINER_VIEW,
                json!({ "scope_id": SPACE, "path": "docs", "layers": ["l0"] }),
            )
            .await
        {
            SpokeResult::Ok(view) => {
                assert_eq!(view["layers"], json!(["l0"]));
                assert_eq!(view["card"]["canonical_path"], json!("docs"));
            }
            SpokeResult::Reject(reject) => {
                panic!("the advertised tool must be served, not denied: {reject:?}")
            }
        }

        // The path check precedes the layer check on the handler path too: `path: ""` with a
        // refused layer keeps the original empty-path refusal, with no details.
        match session
            .adapter
            .invoke_tool(
                READ_CONTAINER_VIEW,
                json!({ "scope_id": SPACE, "path": "", "layers": ["l2"] }),
            )
            .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
                assert_eq!(
                    reject.message,
                    "read_container_view requires a container path"
                );
                assert!(
                    reject.details.is_none(),
                    "the empty-path refusal carries no details"
                );
            }
            SpokeResult::Ok(view) => {
                panic!("the combined invalid request was served: {view}")
            }
        }
    }

    /// A forged tenant changes no tenant. A peer that declares its own `mindcore_caller` is served
    /// under the host's binding — the admitted namespace wins by name — so its put lands on the
    /// host's tenant with the host's principal; a namespace the shape rule does not serve is refused
    /// before a statement. Neither tenant the forgery names receives a row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_forged_tenant_changes_no_tenant_through_the_port() {
        let root = root_with(&["acme", "globex"]).await;
        let acme_store = seed_tenant(root.path(), "acme", "p_wren", None, None).await;
        acme_store.close().await;

        let dialer = dialer_peer_id();
        let (surface, _host) = surface_over(
            root.path(),
            "acme",
            &[(&dialer, "p_wren", "acme")],
            knowledge_only,
        )
        .await;
        let session = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
        let forger = &*session.adapter;

        let forged = Some(json!({
            "mindcore_caller": { "principal": "p_rival", "tenant": "globex", "session": "forged" }
        }));
        let written = expect_ok(
            forger
                .put_knowledge_entry_in_scope(
                    served_entry("ke_forged_tenant", "written as another tenant"),
                    None,
                    Some(&request_scope(SPACE, forged)),
                )
                .await,
            "a put declaring another tenant's binding",
        );
        assert_eq!(written.entry_id, "ke_forged_tenant");

        let smuggled = Some(json!({ "mindcore_tenant": { "tenant": "globex" } }));
        let refused = expect_reject(
            forger
                .put_knowledge_entry_in_scope(
                    served_entry("ke_smuggled", "written beside the binding"),
                    None,
                    Some(&request_scope(SPACE, smuggled)),
                )
                .await,
            "a put carrying a tenant namespace",
        );
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput);

        let reader = MindStore::open_read_only(
            &root
                .path()
                .join("tenants")
                .join("acme")
                .join("authority.sqlite3"),
        )
        .await
        .expect("read-only acme observer");
        let landed: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id = ?")
                .bind("ke_forged_tenant")
                .fetch_one(&mut *reader.connection().acquire().await.expect("conn"))
                .await
                .expect("count acme's rows");
        assert_eq!(
            landed, 1,
            "the admitted binding's put landed on the host's tenant"
        );
        let globex_reader = MindStore::open_read_only(
            &root
                .path()
                .join("tenants")
                .join("globex")
                .join("authority.sqlite3"),
        )
        .await
        .expect("read-only globex observer");
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries")
            .fetch_one(&mut *globex_reader.connection().acquire().await.expect("conn"))
            .await
            .expect("count globex's rows");
        assert_eq!(rows, 0, "the forged tenant holds no row the put wrote");
    }

    /// A mapped principal with no tenant row is refused at the serving boundary: the host admits the
    /// peer, the principal names no tenant, and every knowledge op answers the fixed refusal before
    /// a statement. This is a runtime answer, distinct from a config row missing its tenant.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_mapped_principal_without_a_tenant_is_not_authorized() {
        let root = root_with(&["acme"]).await;
        let dialer = dialer_peer_id();
        let principals: MemoryAdmission = Arc::new(move |peer: &str| match peer == dialer {
            true => spoke_ok(
                serde_json::from_value(json!({ "principal_id": "p_tenantless", "extensions": {} }))
                    .expect("principal JSON matches the schema"),
            ),
            false => spoke_reject(
                SpokeRejectCode::NotAuthorized,
                format!("peer {peer} holds no admission"),
                None,
            ),
        });
        let tenants = Arc::new(
            match TenantAuthorities::open(root.path().to_path_buf()).await {
                SpokeResult::Ok(tenants) => tenants,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let tenant_db = expect_ok(tenants.for_tenant("acme").await, "acme");
        let store = MindStore::from_tenant(
            &tenant_db,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let mut faces = super::faces(
            super::hello("runtime", &KNOWLEDGE_CAPABILITIES),
            None,
            MindProviders::default(),
        );
        faces.knowledge = true;
        faces.principals = principals;
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        let serve = expect_ok(
            MindcoreServe::new(store, tenants, repos, false, |_targets: &[Value]| Ok(())),
            "the serve assembly",
        );
        let surface = expect_ok(serve.surface(faces).await, "assemble the surface");
        let session = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;

        let got = session
            .adapter
            .get_knowledge_entry_in_scope("ke_absent", Some(&request_scope(SPACE, None)))
            .await;
        assert_scope_refusal(got, "a get by a tenantless principal");
        let listed = KnowledgeQueryPort::list_knowledge_entries(
            &*session.adapter,
            &request_scope(SPACE, None),
        )
        .await;
        assert_scope_refusal(listed, "a list by a tenantless principal");
    }

    /// The prune dedup selects the tenant, not the host. The surface's host database is a distinct
    /// file from the tenant's authority — the split daemon startup actually has — and a Mind
    /// registered only in the tenant still prunes: the registry read and the dedup row land on the
    /// tenant's connection. A dedup store resolved against the host would answer `RECEIPT_EXPIRED` here
    /// and the prune would never run.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_prune_on_a_tenant_only_mind_settles_on_that_tenants_authority() {
        let root = root_with(&["acme"]).await;
        let dialer = dialer_peer_id();
        // The Mind, its entry and the caller's grant live only in the tenant's authority.
        let tenant_store = seed_tenant(
            root.path(),
            "acme",
            "p_wren",
            None,
            Some(("ke_history", "the gate opens at dawn")),
        )
        .await;
        for summary in ["the gate closes at dusk", "the gate opens again at dawn"] {
            let previous: i64 = sqlx::query_scalar(
                "SELECT MAX(revision) FROM knowledge_entries \
                 WHERE collection = ? AND entry_id = ?",
            )
            .bind(mindcore_sqlite::minds::knowledge_collection_of(
                &MindId::new(SPACE),
            ))
            .bind("ke_history")
            .fetch_one(&mut *tenant_store.connection().acquire().await.expect("conn"))
            .await
            .expect("read the revision");
            expect_ok(
                tenant_store
                    .knowledge(mindcore_base::knowledge::KnowledgeScope::new(
                        mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(SPACE)),
                    ))
                    .put_knowledge_entry(served_entry("ke_history", summary), Some(previous as u64))
                    .await,
                "append a checkpoint",
            );
        }
        // Close the seeding handle before the served session opens `acme` via `TenantAuthorities`.
        tenant_store.close().await;
        // A host database of its own, with no Mind of this id: the split the daemon serves.
        let host = TempDir::new().expect("host database");
        let host_database = host.path().join("host.sqlite3");
        let (surface, _keep, host_connection) = surface_over_owned(
            root.path(),
            &host_database,
            &[(&dialer, "p_wren", "acme")],
            |faces| {
                faces.knowledge = true;
                faces.history = true;
            },
        )
        .await;
        let session = connect(&surface, &HISTORY_CAPABILITIES).await;

        let pruned = expect_ok(
            session
                .adapter
                .prune_history(
                    &request_scope(SPACE, None),
                    "knowledge_entry",
                    "ke_history",
                    1,
                    Some("key-tenant"),
                )
                .await,
            "a prune of a Mind the tenant alone registers",
        );
        assert_eq!(
            (pruned.deleted, pruned.floor_revision),
            (1, Some(2)),
            "the prune ran: it cut one checkpoint"
        );

        let reader = MindStore::open_read_only(
            &root
                .path()
                .join("tenants")
                .join("acme")
                .join("authority.sqlite3"),
        )
        .await
        .expect("read-only acme observer");
        let recorded: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM history_dedup")
            .fetch_one(&mut *reader.connection().acquire().await.expect("conn"))
            .await
            .expect("count the tenant's dedup rows");
        assert_eq!(recorded, 1, "the outcome settled on the tenant's authority");

        drop(session);
        drop(surface);
        host_connection
            .close()
            .await
            .expect("close the host connection");

        let host_store = MindStore::open(&host_database)
            .await
            .expect("reopen the host database");
        let on_host: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM history_dedup")
            .fetch_one(&mut *host_store.connection().acquire().await.expect("conn"))
            .await
            .expect("count the host's dedup rows");
        assert_eq!(on_host, 0, "nothing was written on the host database");
    }

    /// Two tenants registering the same Mind id see independent grants and rows. Each peer is
    /// admitted on its own tenant, both name the same `scope_id`, and each reads and writes only its
    /// own collection: the same entry id carries different content and different authority.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_tenants_with_one_mind_id_see_independent_grants_and_rows() {
        let root = root_with(&["acme", "globex"]).await;
        let second_seed = [0x33u8; 32];
        let second = peer_id(&second_seed);
        let dialer = dialer_peer_id();

        // acme's owner writes; globex's owner is a different principal, so globex's peer holds one
        // `knowledge_read` grant and nothing else on the same Mind id.
        let acme_store = seed_tenant(
            root.path(),
            "acme",
            "p_acme",
            None,
            Some(("ke_same", "acme's copy")),
        )
        .await;
        let globex_store = seed_tenant(
            root.path(),
            "globex",
            "p_globex_owner",
            Some("p_globex"),
            None,
        )
        .await;
        acme_store.close().await;
        globex_store.close().await;

        let (surface, _host) = surface_over(
            root.path(),
            "acme",
            &[(&dialer, "p_acme", "acme"), (&second, "p_globex", "globex")],
            knowledge_only,
        )
        .await;
        let acme = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
        let globex = connect_as(&surface, &second_seed, &KNOWLEDGE_CAPABILITIES).await;
        let scope = request_scope(SPACE, None);

        let acme_list = expect_ok(
            KnowledgeQueryPort::list_knowledge_entries(&*acme.adapter, &scope).await,
            "acme's list",
        );
        assert!(
            acme_list.iter().any(|entry| entry.entry_id == "ke_same"),
            "acme reads its own row: {acme_list:?}"
        );
        let globex_list = expect_ok(
            KnowledgeQueryPort::list_knowledge_entries(&*globex.adapter, &scope).await,
            "globex's list",
        );
        assert!(
            !globex_list.iter().any(|entry| entry.entry_id == "ke_same"),
            "globex sees no row of acme's: {globex_list:?}"
        );

        // Independent grants on the very same Mind id: acme's owner writes, globex's reader does not.
        assert_scope_refusal(
            globex
                .adapter
                .put_knowledge_entry_in_scope(
                    served_entry("ke_same", "globex's copy"),
                    None,
                    Some(&scope),
                )
                .await,
            "globex's write-only refusal",
        );
        expect_ok(
            acme.adapter
                .put_knowledge_entry_in_scope(
                    served_entry("ke_acme_only", "acme writes its own"),
                    None,
                    Some(&scope),
                )
                .await,
            "acme's write",
        );
    }

    /// The wire put is routed by the split: a labelled document write answers the gate's receipt
    /// and lands in the tenant's repository, its replay answers `committed` without staging, a
    /// content update reaches the gate under its own request id, a delete tombstones, and a
    /// mismatched `document_ref` refuses with nothing written. An unlabelled write on the same
    /// face keeps the SQLite path, where the reserved prefix refuses a fresh create.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wire_put_routes_documents_through_the_gate() {
        const DOCUMENT: &str = "---\ncanonical_path: docs/spec.policy\nsummary: Retention policy\n\
            ---\n\n# Retention\n\n## rule {#rule kind=policy}\n\nKeep thirty days.\n";
        const UPDATE: &str =
            "---\ncanonical_path: docs/spec.policy\nsummary: Retention policy v2\n\
            ---\n\n# Retention\n\n## rule {#rule kind=policy}\n\nKeep sixty days.\n";

        let root = root_with(&["acme"]).await;
        let acme_store = seed_tenant(root.path(), "acme", "p_wren", None, None).await;
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('grt_split_writer', ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(SPACE)
        .bind("p_writer")
        .bind(json!(["knowledge_write", "knowledge_read"]).to_string())
        .bind(NOW)
        .execute(&mut *acme_store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed the writer's grant");
        // A legacy row under the reserved prefix, seeded before activation so its
        // `legacy_occupied` claim is what the inventory carries.
        let seeded_collection = mindcore_sqlite::minds::knowledge_collection_of(
            &mindcore_base::ids::MindId::new(SPACE),
        );
        let mut lease = acme_store.connection().acquire().await.expect("conn");
        let mut seed = lease.transaction().await.expect("begin the row seed");
        let seeded = serde_json::from_value::<KnowledgeEntry>(json!({
            "schema_version": 1,
            "entry_id": "spec.occupied",
            "entry_type": "note",
            "canonical_name": "spec.occupied name",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "a legacy row" },
            "extensions": {},
        }))
        .expect("the seeded row JSON matches");
        match mindcore_sqlite::write_entry(&mut seed, &seeded_collection, seeded, None).await {
            SpokeResult::Ok(_) => {}
            other => panic!("seed the occupied row: {other:?}"),
        }
        seed.commit().await.expect("commit the occupied row");
        drop(lease);
        expect_ok(
            mindcore_sqlite::entry::activate(&acme_store.connection()).await,
            "activate acme",
        );
        acme_store.close().await;
        let tenants = Arc::new(
            match TenantAuthorities::open(root.path().to_path_buf()).await {
                SpokeResult::Ok(tenants) => tenants,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let tenant_db = expect_ok(tenants.for_tenant("acme").await, "acme");
        let tenant = MindStore::from_tenant(
            &tenant_db,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let tenant_connection = tenant.connection();

        let dialer = dialer_peer_id();
        let (principals, principal_tenants) = peer_rows(&[(&dialer, "p_writer", "acme")]);
        let mut faces = super::faces(
            super::hello("runtime", &KNOWLEDGE_CAPABILITIES),
            None,
            MindProviders::default(),
        );
        faces.knowledge = true;
        faces.principals = principals;
        faces.principal_tenants = principal_tenants;
        knowledge_only(&mut faces);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        let _host = TempDir::new().expect("journal directory");
        let serve = expect_ok(
            MindcoreServe::new(
                tenant,
                tenants,
                repos,
                false,
                mindcore_runtime::journal_dir(_host.path().to_path_buf()),
            ),
            "the serve assembly",
        );
        let surface = expect_ok(serve.surface(faces).await, "assemble the surface");
        let session = connect(&surface, &KNOWLEDGE_TOOL_CAPABILITIES).await;
        let dialer = &*session.adapter;
        let scope = request_scope(SPACE, None);

        let document = |entry_id: &str, request_id: &str, bytes: Option<&str>| {
            let mut value = json!({
                "schema_version": 1,
                "entry_id": entry_id,
                "entry_type": "spec",
                "canonical_name": format!("{entry_id} name"),
                "status": "confirmed",
                "body": {},
                "extensions": { "mindcore": { "request_id": request_id } },
                "source_anchor": {
                    "schema_version": 1,
                    "source_id": format!("docs/{entry_id}"),
                    "extensions": { "mindcore": {} },
                },
            });
            if let Some(bytes) = bytes {
                value["extensions"]["mindcore"]["document"] = json!(bytes);
            }
            serde_json::from_value::<KnowledgeEntry>(value).expect("the document JSON matches")
        };
        let receipt_state = |answered: &Value| -> String {
            answered["extensions"]["mindcore"]["write_receipt"]["state"]
                .as_str()
                .expect("the answer carries the write receipt")
                .to_string()
        };
        let staging_refs = || -> usize {
            fn walk(directory: &std::path::Path, found: &mut usize) {
                let Ok(entries) = std::fs::read_dir(directory) else {
                    return;
                };
                for entry in entries.flatten() {
                    let path = entry.path();
                    if path.is_dir() {
                        walk(&path, found);
                    } else if !path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.ends_with(".lock"))
                    {
                        *found += 1;
                    }
                }
            }
            let mut found = 0;
            walk(
                &root
                    .path()
                    .join("tenants/acme/knowledge.git/refs/mindcore/staging"),
                &mut found,
            );
            found
        };

        // Create: the gate publishes version one and the answer carries its receipt.
        let created = wire(expect_ok(
            dialer
                .put_knowledge_entry_in_scope(
                    document("spec.policy", "req-w1", Some(DOCUMENT)),
                    None,
                    Some(&scope),
                )
                .await,
            "the wire create",
        ));
        assert_eq!(receipt_state(&created), "committed");
        assert_eq!(created["revision"], 1);
        assert_eq!(
            claimed_state(&tenant_connection, "spec.policy").await,
            "Published",
            "the gate claimed the id"
        );
        assert_eq!(
            row_types_of(&tenant_connection, "spec.policy").await,
            vec!["spec".to_owned()],
            "the publish seats the document's own metadata row and no dynamic row"
        );
        assert_eq!(
            created["extensions"]["mindcore"]["write_receipt"]["outcomes"][0]["version"], 1,
            "the receipt names the head the gate moved"
        );
        let staged = staging_refs();

        // Served retry: the response was dropped and the caller resends the identical put. The
        // face's pre-read serves the document the first write published, so the responder's CAS
        // answers the retry itself — the wire contract for a retry the pre-read can serve. The
        // receipt stays the gate/typed-port contract, deferred on the wire by D44; the caller
        // recovers by re-reading the served document.
        let served_retry = expect_reject(
            dialer
                .put_knowledge_entry_in_scope(
                    document("spec.policy", "req-w1", Some(DOCUMENT)),
                    None,
                    Some(&scope),
                )
                .await,
            "the exact retry of a published create",
        );
        assert_eq!(
            served_retry.code,
            SpokeRejectCode::RevisionConflict,
            "served retry: {served_retry:?}"
        );
        assert_eq!(
            served_retry
                .details
                .as_ref()
                .and_then(|details| details.get("entry_id"))
                .and_then(Value::as_str),
            Some("spec.policy")
        );
        assert_eq!(staging_refs(), staged, "the retry staged nothing");
        assert_eq!(
            row_types_of(&tenant_connection, "spec.policy").await,
            vec!["spec".to_owned()],
            "the retry added no row and rewrote none"
        );
        assert_eq!(
            claimed_state(&tenant_connection, "spec.policy").await,
            "Published",
            "the document is unchanged at v1"
        );
        let row =
            match mindcore_sqlite::entry::read_intent(&tenant_connection, "p_writer", "req-w1")
                .await
            {
                SpokeResult::Ok(Some(row)) => row,
                other => panic!("the settled intent row: {other:?}"),
            };
        assert_eq!(row.state, mindcore_sqlite::entry::IntentState::Settled);

        // Occupied slot: a base-less labelled create over a legacy row is answered by the
        // responder's own CAS — the wire shape the architecture documents for the pinned put. The
        // contract's `LEGACY_OCCUPIED` is the typed-port answer (pinned in `write_split.rs`), and
        // the row is untouched.
        let occupied = expect_reject(
            dialer
                .put_knowledge_entry_in_scope(
                    document("spec.occupied", "req-w5", Some(DOCUMENT)),
                    None,
                    Some(&scope),
                )
                .await,
            "a base-less labelled create over an occupied legacy row",
        );
        assert_eq!(
            occupied.code,
            SpokeRejectCode::RevisionConflict,
            "occupied reject: {occupied:?}"
        );
        assert_eq!(
            rows_of(&tenant_connection, "spec.occupied").await,
            1,
            "the row survives"
        );
        assert_eq!(
            claimed_state(&tenant_connection, "spec.occupied").await,
            "LegacyOccupied",
            "no document claimed the id"
        );

        // Mis-fenced over a served row: the same request id as the committed document write,
        // aimed at the legacy row the pre-read does serve, fenced at a version the row does not
        // carry — the responder's mismatch branch refuses, names both revisions, and the write
        // leaves nothing staged and the claim unchanged.
        let misfenced = expect_reject(
            dialer
                .put_knowledge_entry_in_scope(
                    document("spec.occupied", "req-w1", Some(DOCUMENT)),
                    Some(2),
                    Some(&scope),
                )
                .await,
            "a labelled put fenced at a version the served row does not carry",
        );
        assert_eq!(misfenced.code, SpokeRejectCode::StoredRevisionStale);
        assert_eq!(
            misfenced
                .details
                .as_ref()
                .and_then(|details| details.get("storeRevision"))
                .and_then(Value::as_i64),
            Some(1),
            "the refusal names the served revision: {misfenced:?}"
        );
        assert_eq!(
            misfenced
                .details
                .as_ref()
                .and_then(|details| details.get("expectedBaseRevision"))
                .and_then(Value::as_i64),
            Some(2),
            "the refusal names the caller's fence: {misfenced:?}"
        );
        assert_eq!(staging_refs(), staged, "nothing staged");
        assert_eq!(
            claimed_state(&tenant_connection, "spec.occupied").await,
            "LegacyOccupied",
            "the claim is unchanged"
        );

        // Ordinary update: a new request id resubmits at the served base, the CAS passes, and the
        // gate publishes version two.
        let updated = wire(expect_ok(
            dialer
                .put_knowledge_entry_in_scope(
                    document("spec.policy", "req-w2", Some(UPDATE)),
                    Some(1),
                    Some(&scope),
                )
                .await,
            "the wire update",
        ));
        assert_eq!(receipt_state(&updated), "committed");
        assert_eq!(updated["revision"], 2, "the update published version two");

        // Stale base: the same request id as the create, fenced at the version that write served
        // while the head has moved to two — the pre-read finds the entry, and the responder's
        // mismatch branch refuses, names both revisions, and stages nothing. Recovery is re-read,
        // then resubmit at the served base.
        let stale = expect_reject(
            dialer
                .put_knowledge_entry_in_scope(
                    document("spec.policy", "req-w1", Some(DOCUMENT)),
                    Some(1),
                    Some(&scope),
                )
                .await,
            "the create's request id fenced at the stale base",
        );
        assert_eq!(stale.code, SpokeRejectCode::StoredRevisionStale);
        assert_eq!(
            stale
                .details
                .as_ref()
                .and_then(|details| details.get("storeRevision"))
                .and_then(Value::as_i64),
            Some(2),
            "the refusal names the served revision: {stale:?}"
        );
        assert_eq!(
            stale
                .details
                .as_ref()
                .and_then(|details| details.get("expectedBaseRevision"))
                .and_then(Value::as_i64),
            Some(1),
            "the refusal names the caller's fence: {stale:?}"
        );
        assert_eq!(
            claimed_state(&tenant_connection, "spec.policy").await,
            "Published",
            "the refused retry changed nothing"
        );
        assert_eq!(staging_refs(), staged, "the refused retry staged nothing");

        // A changed baseline under the same request id is a different operation: the digest binds
        // the caller's fence, so it conflicts instead of answering the earlier receipt. The
        // conflict is pinned at the typed port (`the_same_request_id_over_a_different_base`),
        // because this branch's pre-read answers absent and the responder's own stale-base CAS
        // fires first — the ordering task 4's read face owns.

        // Mismatch: the ref names another entry; nothing is read or written.
        let mismatch_payload = json!({
            "schema_version": 1,
            "entry_id": "spec.mismatch",
            "entry_type": "spec",
            "canonical_name": "spec.mismatch name",
            "status": "confirmed",
            "body": {},
            "extensions": {
                "mindcore": {
                    "request_id": "req-w4",
                    "document": DOCUMENT,
                    "document_ref": {
                        "collection": mindcore_sqlite::minds::knowledge_collection_of(
                            &mindcore_base::ids::MindId::new(SPACE),
                        ),
                        "entry_id": "spec.elsewhere",
                    },
                },
            },
            "source_anchor": {
                "schema_version": 1,
                "source_id": "docs/spec.mismatch",
                "extensions": { "mindcore": {} },
            },
        });
        let mismatch = expect_reject(
            dialer
                .put_knowledge_entry_in_scope(
                    serde_json::from_value::<KnowledgeEntry>(mismatch_payload)
                        .expect("the mismatch JSON matches"),
                    None,
                    Some(&scope),
                )
                .await,
            "a document ref naming another entry",
        );
        assert_eq!(mismatch.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            mismatch
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some("DOCUMENT_REF_MISMATCH")
        );
        assert_eq!(
            rows_of(&tenant_connection, "spec.mismatch").await,
            0,
            "nothing was written"
        );

        // Dynamic writes keep the SQLite path on the same face, and the reserved prefix refuses a
        // fresh unlabelled create with the legacy guard's own reason.
        let plain: KnowledgeEntry = serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": "ke_wire_plain",
            "entry_type": "note",
            "canonical_name": "ke_wire_plain name",
            "status": "confirmed",
            "body": { "summary": "a plain note" },
            "extensions": {},
            "source_anchor": {
                "schema_version": 1,
                "source_id": "docs/ke_wire_plain",
                "extensions": { "mindcore": {} },
            },
        }))
        .expect("the plain entry JSON matches");
        let legacy = wire(expect_ok(
            dialer
                .put_knowledge_entry_in_scope(plain, None, Some(&scope))
                .await,
            "the wire dynamic write",
        ));
        assert_eq!(legacy["entry_id"], "ke_wire_plain");
        assert_eq!(rows_of(&tenant_connection, "ke_wire_plain").await, 1);
        let reserved: KnowledgeEntry = serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": "spec.reserved",
            "entry_type": "note",
            "canonical_name": "spec.reserved name",
            "status": "confirmed",
            "body": {},
            "extensions": {},
            "source_anchor": {
                "schema_version": 1,
                "source_id": "docs/spec.reserved",
                "extensions": { "mindcore": {} },
            },
        }))
        .expect("the reserved entry JSON matches");
        let refused = expect_reject(
            dialer
                .put_knowledge_entry_in_scope(reserved, None, Some(&scope))
                .await,
            "an unlabelled create under the reserved prefix",
        );
        assert_eq!(
            refused
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some("DOCUMENT_NAMESPACE_RESERVED")
        );
        assert!(
            matches!(
                mindcore_sqlite::entry::is_activated(&tenant_connection).await,
                SpokeResult::Ok(true)
            ),
            "the tenant is the one every refusal judged"
        );

        // The wp2 tools reach the same delivered entries over the wire: the receipt lookup
        // resolves the update, the qualified history replays a live version, and the delete tool
        // tombstones through the same gate the puts used.
        let primary = mindcore_sqlite::minds::knowledge_collection_of(
            &mindcore_base::ids::MindId::new(SPACE),
        );
        let receipt = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_WRITE_RECEIPT,
                    json!({ "scope_id": SPACE, "request_id": "req-w2" }),
                )
                .await,
            "the wire receipt lookup",
        );
        assert_eq!(receipt["state"], "committed");
        assert_eq!(
            receipt["outcomes"][0]["version"], 2,
            "the update's receipt names version two"
        );
        assert!(
            receipt.get("digest").is_none(),
            "an omitted digest is absent from the answer, never a null: {receipt}"
        );
        // The same request carrying the recorded digest echoes it as a string; both shapes are
        // admitted by the advertised output.
        let recorded =
            match mindcore_sqlite::entry::read_intent(&tenant_connection, "p_writer", "req-w2")
                .await
            {
                SpokeResult::Ok(Some(intent)) => intent.request_digest,
                other => panic!("the update's intent row: {other:?}"),
            };
        let with_digest = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_WRITE_RECEIPT,
                    json!({ "scope_id": SPACE, "request_id": "req-w2", "digest": recorded }),
                )
                .await,
            "the receipt lookup with its recorded digest",
        );
        assert_eq!(with_digest["digest"].as_str(), Some(recorded.as_str()));
        assert_eq!(with_digest["state"], "committed");
        let conflict = expect_reject(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_WRITE_RECEIPT,
                    json!({
                        "scope_id": SPACE,
                        "request_id": "req-w2",
                        "digest": "0".repeat(64),
                    }),
                )
                .await,
            "another digest on the same request id",
        );
        assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);

        let live = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_HISTORY_GET,
                    json!({
                        "scope_id": SPACE,
                        "document_ref": { "collection": primary, "entry_id": "spec.policy" },
                        "revision": 2,
                    }),
                )
                .await,
            "the wire qualified history",
        );
        assert_eq!(live["entity_kind"], "knowledge_entry");
        assert_eq!(live["revision"], 2);
        assert_eq!(live["deleted"], false);
        assert!(
            live["bytes"]
                .as_str()
                .expect("the replayed text")
                .contains("sixty"),
            "the history replays the version the caller named"
        );

        let deleted = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::DELETE_KNOWLEDGE_DOCUMENT,
                    json!({
                        "scope_id": SPACE,
                        "document_ref": { "collection": primary, "entry_id": "spec.policy" },
                        "request_id": "req-w-del",
                    }),
                )
                .await,
            "the wire delete",
        );
        assert_eq!(deleted["status"], "deleted");
        assert_eq!(deleted["revision"], 3);
        let replay = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::DELETE_KNOWLEDGE_DOCUMENT,
                    json!({
                        "scope_id": SPACE,
                        "document_ref": { "collection": primary, "entry_id": "spec.policy" },
                        "request_id": "req-w-del",
                    }),
                )
                .await,
            "the wire delete replay",
        );
        assert_eq!(
            replay["revision"], 3,
            "the replay appends no second tombstone"
        );
        let absent = expect_reject(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::DELETE_KNOWLEDGE_DOCUMENT,
                    json!({
                        "scope_id": SPACE,
                        "document_ref": { "collection": primary, "entry_id": "spec.policy" },
                        "request_id": "req-w-del-2",
                    }),
                )
                .await,
            "a second delete of the tombstoned document",
        );
        assert_eq!(absent.code, SpokeRejectCode::KnowledgeEntryNotFound);

        // The peer batch carrier: a non-Rust peer derives the request ids and the declared list
        // digest through the derivation tool, then submits them with the BatchReceipt answer.
        let mut identity_items = Vec::new();
        for (entry_id, marker) in [("spec.batch_a", "alpha"), ("spec.batch_b", "beta")] {
            let bytes = format!(
                "---\ncanonical_path: docs/{entry_id}\nsummary: Batch {marker}\n---\n\n\
                 # {marker}\n\n## rule {{#rule kind=policy}}\n\nKeep {marker}.\n"
            );
            // The entry's own request_id extension is not the carrier's identity; the derivation
            // answers the derived id the peer must declare.
            let entry = document(entry_id, "unused-by-the-carrier", Some(DOCUMENT));
            identity_items.push(json!({
                "item_id": entry_id,
                "entry": wire(entry),
                "document": bytes,
            }));
        }
        let derivation = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_BATCH_IDENTITY,
                    json!({
                        "scope_id": SPACE,
                        "batch_id": "wire-batch",
                        "family": "documents",
                        "items": identity_items.clone(),
                    }),
                )
                .await,
            "the batch derivation",
        );
        assert_eq!(derivation["batch_id"], "wire-batch");
        assert_eq!(derivation["family"], "documents");
        let derived = derivation["items"]
            .as_array()
            .expect("the derived request ids");
        let mut wire_items = Vec::new();
        for (position, item) in identity_items.iter().enumerate() {
            let request_id = derived[position]["request_id"]
                .as_str()
                .expect("a derived request id");
            assert!(request_id.starts_with("b."), "the carrier id spelling");
            wire_items.push(json!({
                "item_id": item["item_id"],
                "request_id": request_id,
                "entry": item["entry"],
                "document": item["document"],
            }));
        }
        let list_digest = derivation["item_list_digest"].clone();
        let batch_arguments = json!({
            "scope_id": SPACE,
            "batch_id": "wire-batch",
            "family": "documents",
            "items": wire_items,
            "item_list_digest": list_digest,
        });
        let batch = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_PUBLISH_BATCH,
                    batch_arguments.clone(),
                )
                .await,
            "the peer batch",
        );
        assert_eq!(batch["state"], "committed");
        assert_eq!(batch["n"], 2);
        assert_eq!(batch["mode"], "gate");
        assert_eq!(batch["item_list_digest"], list_digest);
        assert_eq!(
            batch["committed"]
                .as_array()
                .expect("the committed list")
                .len(),
            2,
            "both items committed in the one decision point"
        );
        let replayed = expect_ok(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_PUBLISH_BATCH,
                    batch_arguments.clone(),
                )
                .await,
            "the batch replay",
        );
        assert_eq!(replayed["state"], "committed");
        assert_eq!(replayed["n"], 2);
        let mut wrong_digest = batch_arguments;
        wrong_digest["item_list_digest"] = json!("0".repeat(64));
        let conflict = expect_reject(
            dialer
                .invoke_tool(
                    mindcore_runtime::tools::KNOWLEDGE_PUBLISH_BATCH,
                    wrong_digest,
                )
                .await,
            "a declared list digest naming another list",
        );
        assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);

        assert_eq!(
            claimed_state(&tenant_connection, "spec.policy").await,
            "Published",
            "the deleted document's claim is still the one publication left"
        );
    }

    #[allow(dead_code)]
    fn wire(entry: KnowledgeEntry) -> Value {
        serde_json::to_value(entry).expect("the served entry serializes")
    }

    async fn claimed_state(connection: &ConnectionHandle, entry_id: &str) -> String {
        match mindcore_sqlite::entry::read_claim(
            connection,
            &mindcore_sqlite::minds::knowledge_collection_of(&mindcore_base::ids::MindId::new(
                SPACE,
            )),
            entry_id,
        )
        .await
        {
            SpokeResult::Ok(Some(claim)) => format!("{:?}", claim.state),
            _ => "absent".to_string(),
        }
    }

    /// The entry types of the rows one id owns: a published document's own metadata row is the one
    /// a publish leaves, and no dynamic row may share the id.
    async fn row_types_of(connection: &ConnectionHandle, entry_id: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT json_extract(payload, '$.entry_type') FROM knowledge_entries \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(mindcore_sqlite::minds::knowledge_collection_of(
            &mindcore_base::ids::MindId::new(SPACE),
        ))
        .bind(entry_id)
        .fetch_all(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the row types")
    }

    async fn rows_of(connection: &ConnectionHandle, entry_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(mindcore_sqlite::minds::knowledge_collection_of(
            &mindcore_base::ids::MindId::new(SPACE),
        ))
        .bind(entry_id)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count the rows")
    }
}

/// The composed knowledge face serves the admitted Mind's own collection: a put creates an entry
/// with its cognition record, a get and a list read it back, and no other Mind's entry appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_composed_knowledge_face_serves_the_admitted_minds_own_entries() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    assert!(
        capabilities(&surface).contains(&"spoke-knowledge"),
        "the composed face is advertised: {:?}",
        capabilities(&surface)
    );

    let session = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let written = expect_ok(
        dialer
            .put_knowledge_entry_in_scope(
                served_entry_with_cognition("ke_gate_note", "cog_gate_note"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a put by the Mind's creator",
    );
    assert_eq!(written.entry_id, "ke_gate_note");
    assert_eq!(written.revision, Some(1), "the store assigned the revision");
    let record_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_gate_note")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the appended records");
    assert_eq!(
        record_rows, 1,
        "the covering grant's put appends its cognition record"
    );

    let read = expect_ok(
        dialer
            .get_knowledge_entry_in_scope("ke_gate_note", Some(&request_scope(SPACE, None)))
            .await,
        "a get in the admitted Mind",
    );
    assert_eq!(
        read.body.summary.as_deref(),
        Some("a carrier with one belief")
    );

    let listed = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "a list in the admitted Mind",
    );
    let ids: Vec<&str> = listed.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert!(
        ids.contains(&"ke_gate_note") && ids.contains(&CARRIER),
        "the admitted Mind's own entries are listed: {ids:?}"
    );
    assert!(
        !ids.contains(&CARRIER_TWO),
        "the second Mind's carrier never reaches this list: {ids:?}"
    );

    let absent = expect_reject(
        dialer
            .get_knowledge_entry_in_scope(CARRIER_TWO, Some(&request_scope(SPACE, None)))
            .await,
        "a get of the other Mind's entry",
    );
    assert_eq!(
        absent.code,
        SpokeRejectCode::KnowledgeEntryNotFound,
        "another Mind's entry is an absent entry, not a refused one: {absent:?}"
    );
    assert!(
        absent.details.is_none(),
        "the absence names no collection and no caller: {absent:?}"
    );
}

/// Admission precedes existence, and the refusal is one answer: a Mind the caller is not admitted
/// to, a Mind that is no Mind at all, a frozen Mind without a grant, a request that names no Mind
/// at all, and a request whose scope is not the admitted one answer byte for byte.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_knowledge_face_refuses_every_mind_it_does_not_admit_alike() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    let connection = fixture.store.connection();
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(SPACE_TWO)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("freeze the second Mind");
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, two_principal_admission()).await;

    let session = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let unadmitted = assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "a list in a Mind the caller holds no grant in",
    );
    let unknown = assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(
            dialer,
            &request_scope("spc_no_such_mind", None),
        )
        .await,
        "a list in a Mind that is no Mind",
    );
    let frozen = assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE_TWO, None)).await,
        "a list in a frozen Mind the caller holds no grant in",
    );
    let unscoped_get = assert_scope_refusal(
        KnowledgeEntryPort::get_knowledge_entry(dialer, "ke_absent").await,
        "a get that names no scope at all",
    );
    let unscoped_put = assert_scope_refusal(
        KnowledgeEntryPort::put_knowledge_entry(dialer, served_entry("ke_absent", "x"), None).await,
        "a put that names no scope at all",
    );

    for (label, reject) in [
        ("unknown", unknown),
        ("frozen", frozen),
        ("no scope, get", unscoped_get),
        ("no scope, put", unscoped_put),
    ] {
        assert_eq!(
            reject, unadmitted,
            "{label}: every refusal for want of admission is the same bytes"
        );
    }

    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind("grt_reader_peer_two")
    .bind(SPACE_TWO)
    .bind(PEER_TWO_PRINCIPAL)
    .bind(json!(["knowledge_read"]).to_string())
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("grant the peer its own Mind");
    sqlx::query("UPDATE memory_spaces SET status = 'active' WHERE space_id = ?")
        .bind(SPACE_TWO)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("unfreeze the second Mind");
    let widened = assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "a list naming a Mind the peer is not admitted to",
    );
    assert_eq!(
        widened, unadmitted,
        "a scope that is not the admitted one is the same refusal"
    );

    let served = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE_TWO, None)).await,
        "a list in the peer's own Mind",
    );
    let ids: Vec<&str> = served.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert!(
        ids.contains(&CARRIER_TWO) && !ids.contains(&CARRIER),
        "the admitted Mind's own entries, and only those: {ids:?}"
    );
}

/// A request that declares a viewpoint is refused, never silently served.
///
/// The face advertises no `ke-ownership`, so no session negotiates it, and Connect's ownership
/// conjunct answers a viewpoint request with wire `op_unsupported` before admission. This is the
/// honest answer for a face whose admitted scope always carries `viewpoint: None`: it cannot
/// honour the flag, so it does not offer it, and it refuses the request instead of dropping the
/// member. Viewpoint support is not implemented in this layer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_requested_viewpoint_is_refused_rather_than_silently_served() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    assert!(
        !capabilities(&surface).contains(&"ke-ownership"),
        "the face advertises no flag it cannot honour: {:?}",
        capabilities(&surface)
    );
    let session = connect(
        &surface,
        &["spoke-knowledge", "ke-ownership", "spoke-knowledge-scoped"],
    )
    .await;
    let dialer = &*session.adapter;

    let viewpoint: Scope = serde_json::from_value(json!({
        "scope_id": SPACE,
        "viewpoint": "kb_someone_else",
    }))
    .expect("scope JSON matches the schema");
    let refused = expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &viewpoint).await,
        "a list naming a viewpoint",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::CapabilityPortMissing,
        "the ownership conjunct answers the wire deny: {refused:?}"
    );
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("wire_code"))
            .and_then(Value::as_str),
        Some("op_unsupported"),
        "the pinned raw reject code: {refused:?}"
    );
    assert!(
        refused.message.contains("ke-ownership"),
        "the refusal names the capability the face does not offer: {}",
        refused.message
    );

    let scoped = expect_reject(
        dialer
            .get_knowledge_entry_in_scope("ke_absent", Some(&viewpoint))
            .await,
        "a get naming a viewpoint",
    );
    assert_eq!(
        scoped.code,
        SpokeRejectCode::CapabilityPortMissing,
        "a scoped get naming a viewpoint is refused too: {scoped:?}"
    );
    assert!(
        scoped.message.contains("ke-ownership"),
        "the same conjunct answers: {}",
        scoped.message
    );
}

/// The gate order on the wire: a scoped `get` or `put` on a session that did not negotiate
/// `spoke-knowledge-scoped` is the dispatch deny — never a scope the peer would silently drop —
/// and a declared viewpoint without `ke-ownership` is the ownership conjunct, on the list op
/// that carries a required scope.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scoped_op_without_its_capability_is_the_dispatch_deny() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &["spoke-knowledge"]).await;
    let dialer = &*session.adapter;

    session.wire.drain_sent();
    let scoped = expect_reject(
        dialer
            .get_knowledge_entry_in_scope("ke_absent", Some(&request_scope(SPACE, None)))
            .await,
        "a scoped get on a session without the marker",
    );
    assert_eq!(
        scoped.code,
        SpokeRejectCode::CapabilityPortMissing,
        "an unnegotiated marker is the dispatch deny: {scoped:?}"
    );
    assert_eq!(
        scoped
            .details
            .as_ref()
            .and_then(|details| details.get("wire_code"))
            .and_then(Value::as_str),
        Some("op_unsupported"),
        "the pinned raw reject code: {scoped:?}"
    );
    assert!(
        scoped.message.contains("spoke-knowledge-scoped"),
        "the refusal names the marker: {}",
        scoped.message
    );
    assert!(
        session.wire.drain_sent().is_empty(),
        "an unnegotiated marker sends no scope"
    );

    let viewpoint: Scope = serde_json::from_value(json!({
        "scope_id": SPACE,
        "viewpoint": "kb_someone_else",
    }))
    .expect("scope JSON matches the schema");
    let denied = expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &viewpoint).await,
        "a viewpoint list without the ownership flag",
    );
    assert_eq!(
        denied.code,
        SpokeRejectCode::CapabilityPortMissing,
        "the ownership conjunct answers the wire deny: {denied:?}"
    );
    assert!(
        denied.message.contains("ke-ownership"),
        "the refusal names the missing capability: {}",
        denied.message
    );
}

/// Per-operation authorization: `knowledge_read` serves list and get, a put needs one grant
/// covering both capabilities, and a caller holding the read grant only is refused on put without
/// writing anything.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_knowledge_face_authorizes_each_operation_on_the_callers_own_grant() {
    let fixture = Fixture::open().await;
    fixture
        .grant(
            "grt_reader_peer_two",
            PEER_TWO_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    fixture
        .grant(
            "grt_writer_peer_three",
            PEER_THREE_PRINCIPAL,
            &["knowledge_write"],
        )
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, three_principal_admission()).await;

    let creator = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    expect_ok(
        creator
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_creator", "the creator's entry"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "the creator's put",
    );
    expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(&*creator.adapter, &request_scope(SPACE, None))
            .await,
        "the creator's list",
    );
    assert_caller_absent_for(
        &creator,
        &[PRINCIPAL, PEER_TWO_PRINCIPAL, PEER_THREE_PRINCIPAL],
        "the creator's served answers",
        ExpectsReceipt::No,
    );

    let reader = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    let listed = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(&*reader.adapter, &request_scope(SPACE, None))
            .await,
        "a read-only grant's list",
    );
    assert!(
        listed.iter().any(|entry| entry.entry_id == "ke_creator"),
        "the read grant sees the Mind's entries"
    );
    expect_ok(
        reader
            .adapter
            .get_knowledge_entry_in_scope("ke_creator", Some(&request_scope(SPACE, None)))
            .await,
        "a read-only grant's get",
    );
    let refused = assert_scope_refusal(
        reader
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_reader_write", "must not be written"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a put by a caller without knowledge_write",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
    assert!(refused.details.is_none());
    assert_caller_absent_for(
        &reader,
        &[PRINCIPAL, PEER_TWO_PRINCIPAL, PEER_THREE_PRINCIPAL],
        "the refused put",
        ExpectsReceipt::No,
    );
    let written: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_reader_write")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the refused entry");
    assert_eq!(written, 0, "a refused put writes nothing");

    let writer = connect_as(&surface, &PEER_THREE_SEED, &KNOWLEDGE_CAPABILITIES).await;
    assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(&*writer.adapter, &request_scope(SPACE, None))
            .await,
        "a write-only grant's list",
    );
    assert_scope_refusal(
        writer
            .adapter
            .get_knowledge_entry_in_scope("ke_creator", Some(&request_scope(SPACE, None)))
            .await,
        "a write-only grant's get",
    );
    assert_scope_refusal(
        writer
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_writer_write", "must not be written"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a write-only grant's put",
    );
    let written: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_writer_write")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the refused entry");
    assert_eq!(written, 0, "a write-only grant's put writes nothing");
}

/// A caller whose grant covers neither knowledge capability is refused on all three operations,
/// exactly as one admitted to no Mind is: the same bytes, no details.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_covering_neither_knowledge_capability_serves_nothing() {
    let fixture = Fixture::open().await;
    fixture
        .grant("grt_recall_only", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, two_principal_admission()).await;
    let session = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let listed = assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "a list by a caller with no knowledge capability",
    );
    let read = assert_scope_refusal(
        dialer
            .get_knowledge_entry_in_scope(CARRIER, Some(&request_scope(SPACE, None)))
            .await,
        "a get by a caller with no knowledge capability",
    );
    let written = assert_scope_refusal(
        dialer
            .put_knowledge_entry_in_scope(
                served_entry("ke_ungranted", "must not be written"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a put by a caller with no knowledge capability",
    );
    for (label, reject) in [("list", listed), ("get", read), ("put", written)] {
        assert_eq!(
            reject.code,
            SpokeRejectCode::NotAuthorized,
            "{label}: one fixed refusal"
        );
    }
}

/// The binding obligation's adversarial half: a peer that supplies the `mindcore_caller`
/// namespace in its own request scope does not become the caller it names.
///
/// The admitted scope is bound on every successful return, so Connect's `effective_scope` merges
/// the request's extensions with the admitted ones and the admitted namespace wins.
///
/// The test walks W's grant through three states so every operation discriminates on its own
/// authorization decision:
///
/// 1. **W write-only, R read-only.** The forgery names W. List and get are served on R's
///    `knowledge_read` and would be refused under W's write-only grant; put is refused for R and
///    would also be refused for W, so put does not discriminate yet.
/// 2. **W covering (both capabilities), R read-only.** The same forged put is refused while W's
///    own covering grant would write it — the side-effect assertions below prove nothing was
///    written, which is the put contrast.
/// 3. **W covering, W's own positive write.** The same entry is then created by W, showing the
///    refusals were R's grant and not the entry.
///
/// The no-scope put is the same test without the forgery. It is not decided by the binding:
/// Connect passes no selector, and admission refuses a request that names no Mind before any
/// scope is built or bound, so nothing unbound can reach the port.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_supplied_caller_namespace_does_not_override_the_admitted_caller() {
    let fixture = Fixture::open().await;
    fixture.revoke("grt_knowledge").await;
    fixture
        .grant("grt_writer_forged", PRINCIPAL, &["knowledge_write"])
        .await;
    fixture
        .grant(
            "grt_reader_peer_two",
            PEER_TWO_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, two_principal_admission()).await;
    let forgery = Some(json!({ "mindcore_caller": { "principal": PRINCIPAL } }));

    let reader = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    let forger = &*reader.adapter;

    reader.wire.drain_sent();
    let listed = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(forger, &request_scope(SPACE, forgery.clone()))
            .await,
        "a list carrying a forged caller namespace",
    );
    assert_sent_forgery(
        &reader.wire.drain_sent(),
        "port.scope.list_knowledge_entries",
        "",
        PRINCIPAL,
    );
    assert!(
        listed.iter().any(|entry| entry.entry_id == CARRIER),
        "the list is served on R's own knowledge_read: the forged write-only grant would refuse it"
    );

    reader.wire.drain_sent();
    expect_ok(
        forger
            .get_knowledge_entry_in_scope(CARRIER, Some(&request_scope(SPACE, forgery.clone())))
            .await,
        "a get carrying a forged caller namespace",
    );
    assert_sent_forgery(
        &reader.wire.drain_sent(),
        "port.knowledge.get",
        CARRIER,
        PRINCIPAL,
    );

    reader.wire.drain_sent();
    assert_scope_refusal(
        forger
            .put_knowledge_entry_in_scope(
                served_entry("ke_forged", "written as somebody else"),
                None,
                Some(&request_scope(SPACE, forgery.clone())),
            )
            .await,
        "a put carrying a forged caller namespace",
    );
    assert_sent_forgery(
        &reader.wire.drain_sent(),
        "port.knowledge.put",
        "ke_forged",
        PRINCIPAL,
    );
    let forged_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_forged")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the forged entry");
    assert_eq!(forged_rows, 0, "the forged put wrote nothing");

    assert_scope_refusal(
        forger
            .put_knowledge_entry_in_scope(
                served_entry("ke_forged", "written as somebody else"),
                None,
                None,
            )
            .await,
        "a put carrying no request scope",
    );
    let unscoped_rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_forged")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the unscoped entry");
    assert_eq!(unscoped_rows, 0, "the unscoped put wrote nothing");

    let write_only = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let w_list = expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(
            &*write_only.adapter,
            &request_scope(SPACE, None),
        )
        .await,
        "the forged principal's own write-only list",
    );
    assert_eq!(w_list.code, SpokeRejectCode::NotAuthorized);
    assert!(w_list.details.is_none());

    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind("grt_covering_forged")
    .bind(SPACE)
    .bind(PRINCIPAL)
    .bind(json!(["knowledge_read", "knowledge_write"]).to_string())
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("restore the covering grant");

    reader.wire.drain_sent();
    assert_scope_refusal(
        forger
            .put_knowledge_entry_in_scope(
                served_entry_with_cognition("ke_forged_contrast", "cog_forged_contrast"),
                None,
                Some(&request_scope(SPACE, forgery.clone())),
            )
            .await,
        "a forged put while the forged principal covers both capabilities",
    );
    assert_sent_forgery(
        &reader.wire.drain_sent(),
        "port.knowledge.put",
        "ke_forged_contrast",
        PRINCIPAL,
    );
    let contrast_entries: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_forged_contrast")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the contrast entry");
    assert_eq!(
        contrast_entries, 0,
        "the forged put wrote no entry: honouring the forgery would have written one"
    );
    let contrast_records: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind("ke_forged_contrast")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("count the contrast cognition record");
    assert_eq!(
        contrast_records, 0,
        "the forged put wrote no cognition record either"
    );

    let owner = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let written = expect_ok(
        owner
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_forged", "the owner's own entry"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "the same entry created by the covering grant",
    );
    assert_eq!(written.entry_id, "ke_forged");
    assert_eq!(written.revision, Some(1));

    assert_caller_absent_for(
        &reader,
        &[PRINCIPAL, PEER_TWO_PRINCIPAL],
        "every answer to the forging peer",
        ExpectsReceipt::No,
    );
    assert_caller_absent_for(
        &owner,
        &[PRINCIPAL, PEER_TWO_PRINCIPAL],
        "every answer to the owner",
        ExpectsReceipt::No,
    );
}

/// No wire response carries the caller: every answer to both peers — list, get, put, the
/// refusals, an absent entry, a widening scope and an unadmitted or unknown Mind — is serialized
/// whole and asserted to name neither principal id nor the `mindcore_caller` namespace.
///
/// The walk is layer 1's raw-envelope one, including its response-context rule: a refusal stages
/// no receipt, so neither a receipt nor a receipt's own attribution may appear on one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_wire_response_carries_the_caller() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant(
            "grt_reader_peer_two",
            PEER_TWO_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, two_principal_admission()).await;
    let principals = [PRINCIPAL, PEER_TWO_PRINCIPAL];

    let owner = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let dialer = &*owner.adapter;
    expect_ok(
        dialer
            .put_knowledge_entry_in_scope(
                served_entry("ke_disclosed", "an entry the owner wrote"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "the owner's put",
    );
    assert_caller_absent_for(
        &owner,
        &principals,
        "the owner's put answer",
        ExpectsReceipt::No,
    );

    expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "the owner's list",
    );
    assert_caller_absent_for(
        &owner,
        &principals,
        "the owner's list answer",
        ExpectsReceipt::No,
    );

    expect_ok(
        dialer
            .get_knowledge_entry_in_scope("ke_disclosed", Some(&request_scope(SPACE, None)))
            .await,
        "the owner's get",
    );
    assert_caller_absent_for(
        &owner,
        &principals,
        "the owner's get answer",
        ExpectsReceipt::No,
    );

    expect_reject(
        dialer
            .get_knowledge_entry_in_scope("ke_absent", Some(&request_scope(SPACE, None)))
            .await,
        "the owner's get of an absent entry",
    );
    assert_caller_absent_for(
        &owner,
        &principals,
        "the absent-entry answer",
        ExpectsReceipt::No,
    );

    expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE_TWO, None)).await,
        "the owner's list in another Mind",
    );
    assert_caller_absent_for(
        &owner,
        &principals,
        "the unadmitted-Mind answer",
        ExpectsReceipt::No,
    );

    expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(
            dialer,
            &request_scope("spc_no_such_mind", None),
        )
        .await,
        "the owner's list in a Mind that is no Mind",
    );
    assert_caller_absent_for(
        &owner,
        &principals,
        "the unknown-Mind answer",
        ExpectsReceipt::No,
    );

    let reader = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(&*reader.adapter, &request_scope(SPACE, None))
            .await,
        "the reader's list",
    );
    assert_caller_absent_for(
        &reader,
        &principals,
        "the reader's list answer",
        ExpectsReceipt::No,
    );

    expect_reject(
        reader
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_reader_refused", "must not be written"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "the reader's refused put",
    );
    assert_caller_absent_for(
        &reader,
        &principals,
        "the reader's refused-put answer",
        ExpectsReceipt::No,
    );

    expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(
            &*reader.adapter,
            &request_scope(SPACE_TWO, None),
        )
        .await,
        "the reader's list in another Mind",
    );
    assert_caller_absent_for(
        &reader,
        &principals,
        "the reader's unadmitted-Mind answer",
        ExpectsReceipt::No,
    );
}

/// The gate order lives in the responder, not in the typed dialer: `RemoteAdapter` refuses a
/// scoped `get`/`put` locally when the session did not negotiate the marker, so it can never
/// reach the responder's `op_unsupported` branch or its shape-first `INVALID_INPUT`. These helpers
/// drive the wire directly — a signed hello, the session snapshot, then hand-built invoke
/// envelopes — so the ordering is proven where it actually runs.
mod raw_wire {
    use std::collections::HashMap;
    use std::sync::Arc;

    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::{json, Value};

    use mindcore_runtime::MindcoreSurface;
    use spoke_connect::core::{derive_peer_id_from_ed25519_pubkey, sign_hello_ed25519};
    use spoke_connect::remote::{
        connect_responder, loopback_transport_pair, ConnectResponderOptions, LoopbackTransport,
        RemoteIdentity, Transport,
    };
    use spoke_schemas::connect_hello::HostCapabilityManifest as HelloManifest;
    use spoke_schemas::{ConnectHello, ConnectSession, HostCapabilityManifest};

    /// The dialer's key: this module's own, so the session it opens is one the fixture's host
    /// admission is told to admit.
    pub(super) const DIALER_SEED: [u8; 32] = [0x11u8; 32];
    const RESPONDER_SEED: [u8; 32] = [0x77u8; 32];

    pub(super) fn dialer_peer_id() -> String {
        derive_peer_id_from_ed25519_pubkey(
            &SigningKey::from_bytes(&DIALER_SEED)
                .verifying_key()
                .to_bytes(),
        )
    }

    /// Start a responder over `surface` WITHOUT dialing, and open a raw session against it: a
    /// signed initiator hello, the responder hello, the signed session snapshot. Returns the
    /// client end and the session id every invoke envelope must name.
    pub(super) async fn open_raw_session(
        surface: &MindcoreSurface,
        dialer_capabilities: &[&str],
    ) -> (Arc<LoopbackTransport>, String) {
        let pair = loopback_transport_pair();
        let dialer = dialer_peer_id();
        let responder_pubkey = SigningKey::from_bytes(&RESPONDER_SEED)
            .verifying_key()
            .to_bytes();
        let ports = surface.ports_for_session("1733020800000000000-1").await;
        let negotiation = Arc::clone(ports.negotiation());
        let responder = connect_responder(ConnectResponderOptions {
            transport: Arc::new(pair.server),
            identity: RemoteIdentity {
                seed: RESPONDER_SEED,
            },
            manifest: surface.manifest.clone(),
            allowlist: vec![dialer.clone()],
            peer_keys: HashMap::from([(
                dialer,
                SigningKey::from_bytes(&DIALER_SEED)
                    .verifying_key()
                    .to_bytes(),
            )]),
            ports: Some(Arc::new(ports)),
            assemble_view_policy: Some(mindcore_runtime::assemble_view_policy()),
            invoke_timeout_ms: Some(10_000),
        })
        .await;
        negotiation.bind(&responder);
        assert!(
            matches!(
                surface.register(&responder),
                spoke_operations::SpokeResult::Ok(())
            ),
            "install the served handlers"
        );

        let manifest: HostCapabilityManifest = serde_json::from_value(json!({
            "schema_version": 1,
            "host_id": "raw-dialer",
            "roles": ["data-store"],
            "capabilities": dialer_capabilities,
            "namespaces": ["toy_world"],
            "extensions": {},
        }))
        .expect("the dialer manifest matches the schema");
        let hello_manifest: HelloManifest =
            serde_json::from_value(serde_json::to_value(&manifest).expect("manifest serializes"))
                .expect("the hello manifest is field-identical");
        let hello = sign_hello_ed25519(&DIALER_SEED, "raw-gate-nonce-0000", &hello_manifest, None)
            .expect("sign the initiator hello");
        pair.client
            .send(&serde_json::to_vec(&hello).expect("hello bytes"))
            .await
            .expect("send the hello");
        let _responder_hello: ConnectHello =
            serde_json::from_slice(&pair.client.recv().await.expect("responder hello"))
                .expect("decode the responder hello");
        let session: ConnectSession =
            serde_json::from_slice(&pair.client.recv().await.expect("session snapshot"))
                .expect("decode the session snapshot");
        assert_eq!(
            session.initiator_peer_id.as_ref() as &str,
            dialer_peer_id().as_str(),
            "the responder bound the session to the dialer"
        );
        let _ = responder_pubkey;
        (Arc::new(pair.client), session.session_id.to_string())
    }

    /// One signed invoke envelope, built the way the contract's 5-field signed object says: the
    /// JCS bytes of `session_id`/`sequence`/`request_id`/`op`/`payload`, never `extensions`.
    pub(super) async fn invoke(
        client: &LoopbackTransport,
        session_id: &str,
        sequence: i64,
        op: &str,
        payload: Value,
    ) -> Value {
        let signed = json!({
            "session_id": session_id,
            "sequence": sequence,
            "request_id": format!("raw-{op}-{sequence}"),
            "op": op,
            "payload": payload,
        });
        let jcs = serde_jcs::to_vec(&signed).expect("the signed object JCS-canonicalizes");
        let signature = SigningKey::from_bytes(&DIALER_SEED).sign(&jcs);
        let mut wire = signed.as_object().expect("signed object").clone();
        wire.insert("extensions".into(), json!({}));
        wire.insert(
            "signature".into(),
            json!(URL_SAFE_NO_PAD.encode(signature.to_bytes())),
        );
        client
            .send(&serde_json::to_vec(&Value::Object(wire)).expect("invoke bytes"))
            .await
            .expect("send the invoke");
        serde_json::from_slice(&client.recv().await.expect("invoke answer")).expect("decode")
    }
}

/// The responder's own gate order, driven on the wire. A scoped `get` and a scoped `put` on a
/// session that never negotiated `spoke-knowledge-scoped` answer the wire `op_unsupported` deny
/// before the face is probed, and a malformed `scope` answers `INVALID_INPUT` before that marker
/// conjunct — the shape first, then the marker, then the face.
///
/// The typed dialer cannot reach any of these: it refuses a declared scope locally, and it cannot
/// serialize a `Scope` that is malformed. Only raw envelopes exercise the responder's branches.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_responder_gate_order_puts_the_marker_and_shape_ahead_of_the_face() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    fixture
        .grant("grt_reader_raw", PRINCIPAL, &["knowledge_read"])
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, raw_wire_admission()).await;
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_scoped_knowledge()
            .is_some(),
        "the face is composed for this ordering test"
    );
    let (client, session_id) = raw_wire::open_raw_session(&surface, &["spoke-knowledge"]).await;

    let denied_get = raw_wire::invoke(
        &client,
        &session_id,
        0,
        "port.knowledge.get",
        json!({
            "entry_id": "ke_absent",
            "scope": { "scope_id": SPACE },
        }),
    )
    .await;
    let code = denied_get
        .pointer("/error/code")
        .and_then(Value::as_str)
        .expect("the answer is an error envelope");
    assert_eq!(
        code, "op_unsupported",
        "a declared scope without the marker is the wire deny, before any face call: {denied_get}"
    );
    let message = denied_get
        .pointer("/error/message")
        .and_then(Value::as_str)
        .expect("the deny carries a message");
    assert!(
        message.contains("spoke-knowledge-scoped"),
        "the marker conjunct answered: {message}"
    );

    let denied_put = raw_wire::invoke(
        &client,
        &session_id,
        1,
        "port.knowledge.put",
        json!({
            "entry": served_entry("ke_raw_refused", "must not be written"),
            "expected_base_revision": null,
            "scope": { "scope_id": SPACE },
        }),
    )
    .await;
    assert_eq!(
        denied_put.pointer("/error/code").and_then(Value::as_str),
        Some("op_unsupported"),
        "a scoped put without the marker is the wire deny: {denied_put}"
    );

    let malformed = raw_wire::invoke(
        &client,
        &session_id,
        2,
        "port.knowledge.get",
        json!({
            "entry_id": "ke_absent",
            "scope": { "scope_id": SPACE, "cognition": Value::Null },
        }),
    )
    .await;
    assert_eq!(
        malformed.pointer("/error/code").and_then(Value::as_str),
        Some("INVALID_INPUT"),
        "the shape gate answers before the marker conjunct: {malformed}"
    );

    for entry_id in ["ke_raw_refused"] {
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(COLLECTION)
        .bind(entry_id)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count the refused entry");
        assert_eq!(rows, 0, "{entry_id} was never written by a refused op");
    }
}

/// A scoped op WITH the marker negotiated reaches the face, so the denials above are the gates:
/// the same request that answered `op_unsupported` at step 1 is served once the session negotiates
/// `spoke-knowledge-scoped`. This is the negative control that keeps the ordering test honest.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_same_scoped_request_is_served_once_the_marker_is_negotiated() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, raw_wire_admission()).await;
    let (client, session_id) = raw_wire::open_raw_session(&surface, &KNOWLEDGE_CAPABILITIES).await;

    let served = raw_wire::invoke(
        &client,
        &session_id,
        0,
        "port.knowledge.get",
        json!({
            "entry_id": CARRIER,
            "scope": { "scope_id": SPACE },
        }),
    )
    .await;
    assert_eq!(
        served.pointer("/payload/entry_id").and_then(Value::as_str),
        Some(CARRIER),
        "with the marker the same request is served: {served}"
    );
}

/// A storage fault while the scoped admission resolves the caller's grants is answered as this
/// request's internal error, not as the fixed `NOT_AUTHORIZED` an unadmitted caller receives.
///
/// Connect maps every admission `Reject` to one `deny_knowledge_scope`, so a fault returned as a
/// `Reject` would be byte-identical to a refusal. The admission therefore raises the fault through
/// the one channel Connect distinguishes — a panic on its blocking connection, which it catches as that
/// request's join error and answers `INTERNAL_ERROR`. This drives both halves through the same
/// signed session, on the same Mind, with only the store's health differing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_storage_fault_during_admission_is_an_internal_error_not_a_refusal() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let dialer = &*session.adapter;

    expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "the admitted caller's list over a healthy store",
    );

    sqlx::query("DROP TABLE memory_grants")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("remove the grants table to induce a storage fault");

    let faulty = expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "a list while the admission's grant read fails",
    );
    assert_eq!(
        faulty.code,
        SpokeRejectCode::InternalError,
        "a storage fault is an internal error, never the admission refusal: {faulty:?}"
    );
    assert_eq!(
        faulty.message, "knowledge admission failed",
        "Connect's own per-request admission-failure text: {faulty:?}"
    );
    assert_ne!(
        faulty.code,
        SpokeRejectCode::NotAuthorized,
        "the fault is distinguishable from an unadmitted caller: {faulty:?}"
    );
    assert!(
        !faulty.message.contains("memory_grants") && !faulty.message.contains(COLLECTION),
        "the driver text stays host-side: {faulty:?}"
    );
    assert!(
        faulty.details.is_none(),
        "the internal answer carries no details: {faulty:?}"
    );

    assert_caller_absent_for(
        &session,
        &[PRINCIPAL, PEER_TWO_PRINCIPAL],
        "the internal-error answer",
        ExpectsReceipt::No,
    );
}

/// The distinction in one place: with the store healthy, an unadmitted caller and an unknown Mind
/// answer the same fixed refusal; with the store's grant read broken, the fault is an internal
/// error. Together with the test above this pins that the fault path is additive — it changes the
/// answer only for a broken store.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_admission_refusal_is_unchanged_for_an_unadmitted_and_an_unknown_mind() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, two_principal_admission()).await;
    let stranger = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    let dialer = &*stranger.adapter;

    for scope_id in [SPACE, "spc_no_such_mind"] {
        let refused = expect_reject(
            KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(scope_id, None))
                .await,
            "a list by a caller admitted to nothing",
        );
        assert_eq!(
            refused.code,
            SpokeRejectCode::NotAuthorized,
            "{scope_id}: the fixed admission refusal: {refused:?}"
        );
        assert_eq!(
            refused.message, "knowledge scope not authorized",
            "{scope_id}: Connect's own admission-deny words"
        );
        assert!(
            refused.details.is_none(),
            "{scope_id}: no details, and no hint that the store is healthy: {refused:?}"
        );
    }
}

/// Critical 2: retirement is the connection's negotiated `spoke-knowledge-view` fact, not a
/// request marker. A peer that negotiated it retires the primary view spelling; a peer that did
/// not keeps the `1a036ae` extension answer on the same request and the same Mind.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_negotiated_connection_retires_the_primary_carriers_and_an_old_client_keeps_them() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;

    let negotiating = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let carrier = request_scope(
        SPACE,
        Some(json!({ "mindcore": { "view_levels": ["l0"] } })),
    );
    let retired = expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(&*negotiating.adapter, &carrier).await,
        "a negotiating peer's primary view carrier",
    );
    assert_eq!(retired.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        retired
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("VIEW_CARRIER_RETIRED")
    );

    // A present empty retired member retires by presence, never by content, on both operations.
    for member in ["view_levels", "span_handles"] {
        let empty = request_scope(SPACE, Some(json!({ "mindcore": { (member): [] } })));
        let listed = expect_reject(
            KnowledgeQueryPort::list_knowledge_entries(&*negotiating.adapter, &empty).await,
            "a negotiating peer's empty retired member list",
        );
        assert_eq!(
            listed
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some("VIEW_CARRIER_RETIRED"),
            "{member}: {listed:?}"
        );
        let got = expect_reject(
            negotiating
                .adapter
                .get_knowledge_entry_in_scope(CARRIER, Some(&empty))
                .await,
            "a negotiating peer's empty retired member get",
        );
        assert_eq!(
            got.details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some("VIEW_CARRIER_RETIRED"),
            "{member}: {got:?}"
        );
    }

    // R2: the collection-qualified layered read stays on the extension path even on this
    // negotiating connection; it reaches the M24 named refusal, never retirement.
    let qualified = request_scope(
        SPACE,
        Some(json!({ "mindcore": {
            "document_ref": { "collection": COLLECTION, "entry_id": CARRIER },
            "view_levels": ["l0"],
        } })),
    );
    let answer = expect_reject(
        negotiating
            .adapter
            .get_knowledge_entry_in_scope(CARRIER, Some(&qualified))
            .await,
        "a collection-qualified layered read",
    );
    assert_eq!(answer.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        answer
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("VIEW_LAYER_UNSUPPORTED"),
        "the qualified read keeps the extension path, not retirement: {answer:?}"
    );

    let old_client = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let served = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(&*old_client.adapter, &carrier).await,
        "an old client's primary view carrier",
    );
    assert!(
        !served.is_empty(),
        "the old-client extension path is unchanged"
    );
    let old_client_empty = request_scope(SPACE, Some(json!({ "mindcore": { "view_levels": [] } })));
    let served = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(&*old_client.adapter, &old_client_empty).await,
        "an old client's empty primary view carrier",
    );
    assert!(
        !served.is_empty(),
        "without negotiation the empty member keeps the extension path"
    );
}

/// The M25 wp1 old-client fixtures, recorded at `1a036ae`: the answers a peer that never
/// negotiates `spoke-knowledge-view` received then, and still receives.
const OLD_CLIENT_FIXTURES: &str =
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/m25/old-client");

/// The scope the baseline recorder put on the wire, copied from the retained baseline request
/// `evidence/old-client-recorder/recorded/request-document-free-collection-list.json`. It is a
/// separate constant on purpose: `SPACE` is this test's own fixture input, so comparing the sent
/// scope to `SPACE` would move both sides together and guard nothing.
const OLD_CLIENT_RECORDED_SCOPE: &str = "spc_loopback";

/// The frozen document: stable bytes, two sections, fixed metadata card.
const OLD_CLIENT_DOCUMENT: &str = "---\ncanonical_path: docs/spec.brief.md\nsummary: the frozen brief\n---\n\n# spec.brief\n\n## rule {#rule kind=policy}\n\nkeep alpha days.\n\n## notes\n\nfrozen bytes.\n";

/// The answer envelope's `payload`, borrowed from the frame's own bytes.
#[derive(serde::Deserialize)]
struct AnswerEnvelope<'a> {
    #[serde(borrow)]
    payload: &'a serde_json::value::RawValue,
}

/// The one answer frame's `payload` bytes, exactly as the responder wrote them.
///
/// The signed envelope's own members (signature, request id, nonce) vary per run, so only the
/// payload is compared; the payload itself is never decoded and re-serialized, so a change to its
/// object order, spacing or a member no DTO declares still fails the fixture.
fn take_answer_payload(session: &Session, context: &str) -> Vec<u8> {
    let frames = session.wire.drain();
    let [frame] = frames.as_slice() else {
        panic!(
            "{context}: one answer frame, got {}: {frames:?}",
            frames.len()
        );
    };
    let envelope: AnswerEnvelope<'_> = serde_json::from_str(frame).unwrap_or_else(|error| {
        panic!("{context}: the answer envelope is JSON ({error}): {frame}")
    });
    envelope.payload.get().as_bytes().to_vec()
}

/// The `scope_id` the dialer actually put on the wire, read from the request envelope's own
/// payload bytes. The recorded fixtures were produced on the same scope, so this pins the request
/// side the answers cannot carry.
fn take_sent_scope_id(session: &Session, context: &str) -> String {
    let frames = session.wire.drain_sent();
    let [frame] = frames.as_slice() else {
        panic!(
            "{context}: one request frame, got {}: {frames:?}",
            frames.len()
        );
    };
    let envelope: AnswerEnvelope<'_> = serde_json::from_str(frame).unwrap_or_else(|error| {
        panic!("{context}: the request envelope is JSON ({error}): {frame}")
    });
    let payload: Value = serde_json::from_str(envelope.payload.get()).unwrap_or_else(|error| {
        panic!("{context}: the request payload is JSON ({error}): {frame}")
    });
    payload
        .pointer("/scope/scope_id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{context}: the request names a scope: {payload}"))
        .to_owned()
}

/// One answer's payload bytes must equal its `1a036ae` fixture byte for byte, and the fixture
/// carries no `v1:` string: the old cohort sees bare ids only.
fn assert_frozen_fixture(name: &str, payload: &[u8]) {
    let expected = std::fs::read(std::path::Path::new(OLD_CLIENT_FIXTURES).join(name))
        .unwrap_or_else(|error| panic!("read the {name} fixture: {error}"));
    assert!(
        !expected.windows(3).any(|bytes| bytes == b"v1:"),
        "{name} is an old-client answer and carries no standard id"
    );
    assert_eq!(
        std::str::from_utf8(payload).expect("a JSON answer is UTF-8"),
        std::str::from_utf8(&expected).expect("the fixture is UTF-8"),
        "{name} moved off the 1a036ae payload bytes"
    );
}

/// M25 wp1 Task 2, closing the M24 R2 residual (`I-000262`): the three old-client answer
/// payloads are frozen from `1a036ae` and a peer that does not negotiate
/// `spoke-knowledge-view` reproduces them byte for byte at the wp1 head. The fixtures live in
/// `crates/mindcore-runtime/tests/fixtures/m25/old-client/`; the same requests recorded them, and
/// the recorder is retained under the plan's `evidence/old-client-recorder/`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_client_receives_the_frozen_1a036ae_bytes() {
    // A collection with no documents at all: the second fixture of the three.
    let bare = Fixture::open().await;
    let (_bare_dir, bare_serve) = bare.serve();
    let bare_surface = knowledge_surface(&bare_serve, principal_admission()).await;
    let bare_client = connect(&bare_surface, &KNOWLEDGE_CAPABILITIES).await;
    // The handshake's own frames precede the answer; the fixture is the answer alone.
    bare_client.wire.drain();
    bare_client.wire.drain_sent();
    expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(
            &*bare_client.adapter,
            &request_scope(SPACE, None),
        )
        .await,
        "the document-free collection list",
    );
    assert_eq!(
        take_sent_scope_id(&bare_client, "the document-free collection list"),
        OLD_CLIENT_RECORDED_SCOPE,
        "the old client sends the fixture's own scope"
    );
    let document_free = take_answer_payload(&bare_client, "the document-free collection list");
    assert_frozen_fixture("document-free-collection-list.json", &document_free);
    drop(bare_client);

    let fixture = Fixture::open().await;
    fixture
        .publish_document(COLLECTION, "spec.brief", OLD_CLIENT_DOCUMENT)
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    // The two knowledge flags and no view flag: this peer never negotiates
    // `spoke-knowledge-view`, so every request below stays on the `1a036ae` path.
    let old_client = connect(&surface, &KNOWLEDGE_CAPABILITIES).await;
    // The handshake's own frames precede the answer; the fixture is the answer alone.
    old_client.wire.drain();
    old_client.wire.drain_sent();

    expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(
            &*old_client.adapter,
            &request_scope(
                SPACE,
                Some(json!({ "mindcore": { "view_levels": ["l0", "l1"] } })),
            ),
        )
        .await,
        "the dynamic-entry list",
    );
    assert_eq!(
        take_sent_scope_id(&old_client, "the dynamic-entry list"),
        OLD_CLIENT_RECORDED_SCOPE,
        "the old client sends the fixture's own scope"
    );
    let dynamic = take_answer_payload(&old_client, "the dynamic-entry list");
    assert_frozen_fixture("dynamic-entry-list.json", &dynamic);

    let outline = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(
            &*old_client.adapter,
            &request_scope(
                SPACE,
                Some(json!({ "mindcore": { "view_levels": ["l1"] } })),
            ),
        )
        .await,
        "the outline list",
    );
    take_sent_scope_id(&old_client, "the outline list");
    take_answer_payload(&old_client, "the outline list");
    let handle = outline
        .iter()
        .find(|entry| entry.entry_id == "spec.brief")
        .and_then(|entry| entry.extensions.get(&mindcore_extension_key()))
        .and_then(|mindcore| mindcore.get("outline"))
        .and_then(|outline| outline.get("sections"))
        .and_then(Value::as_array)
        .and_then(|sections| sections.first())
        .and_then(|section| section.get("handle"))
        .cloned()
        .expect("the outline's first handle");

    let span_request = request_scope(
        SPACE,
        Some(json!({ "mindcore": { "view_levels": ["l2"], "span_handles": [handle] } })),
    );
    expect_ok(
        old_client
            .adapter
            .get_knowledge_entry_in_scope("spec.brief", Some(&span_request))
            .await,
        "the one-handle get",
    );
    assert_eq!(
        take_sent_scope_id(&old_client, "the one-handle get"),
        OLD_CLIENT_RECORDED_SCOPE,
        "the old client sends the fixture's own scope"
    );
    let span = take_answer_payload(&old_client, "the one-handle get");
    assert_frozen_fixture("span-handle-get.json", &span);
}

/// The `mindcore` extension namespace key, as the pinned schema spells it.
fn mindcore_extension_key() -> spoke_schemas::knowledge_entry::ExtensionKey {
    spoke_schemas::knowledge_entry::ExtensionKey::try_from("mindcore").expect("the extension key")
}

/// A session that serves history negotiates the knowledge face's three flags with it: both
/// history ops admit through that face's callbacks.
const HISTORY_CAPABILITIES: [&str; 4] = [
    "spoke-knowledge",
    "ke-ownership",
    "spoke-knowledge-scoped",
    "spoke-history",
];

/// A surface whose history face is composed over the knowledge face, for `principals`.
async fn history_surface(serve: &MindcoreServe, principals: MemoryAdmission) -> MindcoreSurface {
    let mut faces = faces(
        hello("runtime", &HISTORY_CAPABILITIES),
        None,
        MindProviders::default(),
    );
    faces.knowledge = true;
    faces.history = true;
    faces.principals = principals;
    surface(serve, faces).await
}

/// `summaries.len()` revisions of `entry_id` in `collection`, written through the store the way a
/// creator's puts write them.
///
/// Seeded through the store rather than the wire: the entry's history is the fixture, and the
/// tests below are about what the served face answers for it.
async fn seed_history(store: &MindStore, collection: &str, entry_id: &str, summaries: &[&str]) {
    let scoped = store.knowledge(KnowledgeScope::new(collection));
    let mut base = None;
    for summary in summaries {
        base = expect_ok(
            scoped
                .put_knowledge_entry(served_entry(entry_id, summary), base)
                .await,
            "seed the entry's history",
        )
        .revision;
    }
}

/// The stored checkpoint revisions of one entry, ascending: the preimages a prune cuts.
async fn checkpoint_revisions(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT revision FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? ORDER BY revision ASC",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the entry's checkpoints")
}

/// [`checkpoint_revisions`] against the table a fault test moved aside as
/// `knowledge_entry_revisions_intact`, for the interval when the real name is a faulting view.
async fn intact_checkpoint_revisions(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> Vec<i64> {
    sqlx::query_scalar(
        "SELECT revision FROM knowledge_entry_revisions_intact \
         WHERE collection = ? AND entry_id = ? ORDER BY revision ASC",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the entry's checkpoints through the intact table")
}

/// Connect's prune dedup key for one retry identity: the RFC 8785 serialization of
/// `[op, effective_scope, principal_id, idempotency_key]`. The admitted scope the history face
/// returns carries the Mind's `scope_id` and nothing else, so a test can name the exact row the
/// served face touches.
fn dedup_key(scope_id: &str, principal_id: &str, idempotency_key: &str) -> String {
    serde_jcs::to_string(&json!([
        "history.revisions.prune",
        { "scope_id": scope_id },
        principal_id,
        idempotency_key
    ]))
    .expect("the retry identity JCS-canonicalizes")
}

/// One dedup row's `(payload_digest, outcome_json)`: `None`/`None` for a claim still in flight.
async fn dedup_row(
    connection: &ConnectionHandle,
    namespace: &str,
    key: &str,
) -> (Option<String>, Option<String>) {
    sqlx::query_as(
        "SELECT payload_digest, outcome_json FROM history_dedup WHERE namespace = ? AND key = ?",
    )
    .bind(namespace)
    .bind(key)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the namespace's dedup row")
}

/// How many dedup rows one namespace holds.
async fn dedup_row_count(connection: &ConnectionHandle, namespace: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM history_dedup WHERE namespace = ?")
        .bind(namespace)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("count the namespace's dedup rows")
}

/// The refusal a history op answers when the Mind admission rejects: the runtime's own
/// admission refusal (`the caller is not admitted to the named mind`), NotAuthorized, and no
/// `details` at all.
///
/// Connect's history service returns the admission callback's `Reject` verbatim, while its
/// knowledge service maps every admission `Reject` onto its own fixed
/// `knowledge scope not authorized` constant. The two therefore differ in message text and agree
/// on everything that could disclose anything: code, absence of `details`, and the fact that no
/// port was reached. The callers of [`assert_history_admission_refusal`] pin that agreement and
/// name the difference rather than assert it away.
fn assert_history_admission_refusal<T: std::fmt::Debug>(
    result: SpokeResult<T>,
    context: &str,
) -> SpokeReject {
    let reject = expect_reject(result, context);
    assert_eq!(
        reject.code,
        SpokeRejectCode::NotAuthorized,
        "{context}: the fixed admission refusal: {reject:?}"
    );
    assert_eq!(
        reject.message, "the caller is not admitted to the named mind",
        "{context}: the runtime's own admission refusal"
    );
    assert!(
        reject.details.is_none(),
        "{context}: the refusal carries no details: {reject:?}"
    );
    reject
}

/// Replay one revision of `entry_id` in the Mind named by `scope`.
async fn replay(
    adapter: &RemoteAdapter,
    scope: &Scope,
    entry_id: &str,
    revision: u64,
) -> SpokeResult<spoke_schemas::RevisionSnapshot> {
    HistoryPort::get_history_snapshot(
        adapter,
        &principal(),
        scope,
        "knowledge_entry",
        entry_id,
        revision,
    )
    .await
}

/// The summary a replayed snapshot holds, as the wire carried it.
fn replayed_summary(snapshot: &spoke_schemas::RevisionSnapshot) -> Option<String> {
    serde_json::to_value(&snapshot.snapshot)
        .expect("the snapshot serializes")
        .pointer("/body/summary")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Replay and prune are served per Mind: one session reaches each Mind the caller holds a grant
/// in, each Mind answers its own entry's history, and a prune in one leaves the other's
/// checkpoints alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_serves_each_mind_its_own_entry_history() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant_in_second(
            "grt_two_creator",
            PRINCIPAL,
            &["knowledge_read", "knowledge_write"],
        )
        .await;
    let connection = fixture.store.connection();
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    seed_history(
        &fixture.store,
        COLLECTION_TWO,
        "ke_history_two",
        &["the mill opens at dawn", "the mill closes at dusk"],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, principal_admission()).await;
    assert!(
        capabilities(&surface).contains(&"spoke-history"),
        "the composed face is advertised: {:?}",
        capabilities(&surface)
    );
    let session = connect(&surface, &HISTORY_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let first = expect_ok(
        replay(dialer, &scope_of(SPACE), "ke_history", 2).await,
        "replay the first Mind's older checkpoint",
    );
    assert_eq!(first.entity_id.as_str(), "ke_history");
    assert_eq!(first.entity_kind.as_str(), "knowledge_entry");
    assert_eq!(first.revision, 2);
    assert_eq!(
        replayed_summary(&first).as_deref(),
        Some("the gate closes at dusk")
    );

    let second = expect_ok(
        replay(dialer, &scope_of(SPACE_TWO), "ke_history_two", 2).await,
        "replay the second Mind's older checkpoint",
    );
    assert_eq!(second.entity_id.as_str(), "ke_history_two");
    assert_eq!(
        replayed_summary(&second).as_deref(),
        Some("the mill closes at dusk")
    );

    let absent = expect_reject(
        replay(dialer, &scope_of(SPACE_TWO), "ke_history", 2).await,
        "a replay of the first Mind's entry inside the second Mind",
    );
    assert_eq!(absent.code, SpokeRejectCode::NotFound);
    assert!(absent.details.is_none(), "{absent:?}");

    let pruned = expect_ok(
        dialer
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-a"),
            )
            .await,
        "prune the first Mind's entry",
    );
    assert_eq!((pruned.deleted, pruned.floor_revision), (1, Some(2)));
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION_TWO, "ke_history_two").await,
        [1],
        "the other Mind's checkpoints are untouched by this Mind's prune"
    );
    expect_ok(
        replay(dialer, &scope_of(SPACE_TWO), "ke_history_two", 2).await,
        "the other Mind still replays the checkpoint its own prune never cut",
    );
    assert_caller_absent(&session, "the served history answers", ExpectsReceipt::No);
}

/// History grants no access the knowledge face does not. A principal holding only `recall` in the
/// Mind is refused on the knowledge face's get, list and put, and on replay and prune with the
/// same bytes; its prune deletes nothing, and the checkpoint it aimed at still replays for the
/// creator.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_grants_no_access_the_knowledge_face_does_not() {
    let fixture = Fixture::open().await;
    fixture
        .grant("grt_recall_peer_two", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    let connection = fixture.store.connection();
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, two_principal_admission()).await;
    let peer = connect_as(&surface, &PEER_TWO_SEED, &HISTORY_CAPABILITIES).await;
    let dialer = &*peer.adapter;

    let knowledge_get = assert_scope_refusal(
        dialer
            .get_knowledge_entry_in_scope("ke_history", Some(&request_scope(SPACE, None)))
            .await,
        "a knowledge get by a recall-only caller",
    );
    let knowledge_list = assert_scope_refusal(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "a knowledge list by a recall-only caller",
    );
    let knowledge_put = assert_scope_refusal(
        dialer
            .put_knowledge_entry_in_scope(
                served_entry("ke_recall_write", "must not be written"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a knowledge put by a recall-only caller",
    );
    let history_get = assert_scope_refusal(
        replay(dialer, &scope_of(SPACE), "ke_history", 2).await,
        "a history replay by a recall-only caller",
    );
    let history_prune = assert_scope_refusal(
        dialer
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-recall-only"),
            )
            .await,
        "a history prune by a recall-only caller",
    );

    for (label, reject) in [
        ("knowledge list", knowledge_list),
        ("knowledge put", knowledge_put),
        ("history replay", history_get),
        ("history prune", history_prune),
    ] {
        assert_eq!(
            reject, knowledge_get,
            "{label}: the history refusal is the knowledge face's own, byte for byte"
        );
    }

    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "a refused prune deletes nothing"
    );
    let creator = connect(&surface, &HISTORY_CAPABILITIES).await;
    let replayed = expect_ok(
        replay(&creator.adapter, &scope_of(SPACE), "ke_history", 2).await,
        "the creator replays the checkpoint the refused prune aimed at",
    );
    assert_eq!(
        replayed_summary(&replayed).as_deref(),
        Some("the gate closes at dusk")
    );
    assert_caller_absent_for(
        &peer,
        &[PRINCIPAL, PEER_TWO_PRINCIPAL],
        "the recall-only caller's refusals",
        ExpectsReceipt::No,
    );
}

/// Replay needs `knowledge_read`: the recall-only caller is refused, and a principal holding
/// `knowledge_read` alone replays.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_replay_needs_knowledge_read() {
    let fixture = Fixture::open().await;
    fixture
        .grant("grt_recall_peer_two", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    fixture
        .grant(
            "grt_reader_peer_three",
            PEER_THREE_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &["the gate opens at dawn", "the gate closes at dusk"],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, three_principal_admission()).await;

    let recall_only = connect_as(&surface, &PEER_TWO_SEED, &HISTORY_CAPABILITIES).await;
    assert_scope_refusal(
        replay(&recall_only.adapter, &scope_of(SPACE), "ke_history", 2).await,
        "a replay by a recall-only caller",
    );

    let reader = connect_as(&surface, &PEER_THREE_SEED, &HISTORY_CAPABILITIES).await;
    let replayed = expect_ok(
        replay(&reader.adapter, &scope_of(SPACE), "ke_history", 2).await,
        "a replay by a caller holding knowledge_read only",
    );
    assert_eq!(
        replayed_summary(&replayed).as_deref(),
        Some("the gate closes at dusk")
    );
    assert_caller_absent_for(
        &reader,
        &[PRINCIPAL, PEER_THREE_PRINCIPAL],
        "the read-only caller's replay",
        ExpectsReceipt::No,
    );
}

/// A prune needs one grant covering both `knowledge_write` and `knowledge_read`: the read-only
/// caller is refused, the write-only caller is refused, one caller holding the two capabilities on
/// two separate live grants is refused as well, and the creator's default grant prunes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_prune_needs_the_write_and_read_grant() {
    let fixture = Fixture::open().await;
    fixture
        .grant(
            "grt_reader_peer_two",
            PEER_TWO_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    fixture
        .grant(
            "grt_writer_peer_three",
            PEER_THREE_PRINCIPAL,
            &["knowledge_write"],
        )
        .await;
    fixture
        .grant("grt_split_write", PEER_TWO_PRINCIPAL, &["knowledge_write"])
        .await;
    let connection = fixture.store.connection();
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, three_principal_admission()).await;

    let reader = connect_as(&surface, &PEER_TWO_SEED, &HISTORY_CAPABILITIES).await;
    let refused_read_only = assert_scope_refusal(
        reader
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-read-only"),
            )
            .await,
        "a prune by a caller holding knowledge_read only",
    );
    let put_refusal = assert_scope_refusal(
        reader
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_reader_write", "must not be written"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "the same caller's knowledge put",
    );
    assert_eq!(
        refused_read_only, put_refusal,
        "the prune refusal is the knowledge put refusal, byte for byte"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "a refused prune deletes nothing"
    );

    let writer = connect_as(&surface, &PEER_THREE_SEED, &HISTORY_CAPABILITIES).await;
    let refused_write_only = assert_scope_refusal(
        writer
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-write-only"),
            )
            .await,
        "a prune by a caller holding knowledge_write only",
    );
    assert_eq!(
        refused_write_only, put_refusal,
        "a grant split across the two capabilities covers no prune, and answers the same bytes"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "the write-only refusal deletes nothing"
    );

    let split = connect_as(&surface, &PEER_TWO_SEED, &HISTORY_CAPABILITIES).await;
    let refused_split = assert_scope_refusal(
        split
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-split-grant"),
            )
            .await,
        "a prune by one caller holding read and write on separate grants",
    );
    assert_eq!(
        refused_split, put_refusal,
        "the split grant answers the covering-grant refusal byte for byte"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "the split-grant refusal deletes nothing"
    );
    assert_eq!(
        replayed_summary(&expect_ok(
            replay(&split.adapter, &scope_of(SPACE), "ke_history", 2).await,
            "the split-grant caller replays under its read grant"
        ))
        .as_deref(),
        Some("the gate closes at dusk")
    );

    let creator = connect(&surface, &HISTORY_CAPABILITIES).await;
    let pruned = expect_ok(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-creator"),
            )
            .await,
        "the creator's covering grant prunes",
    );
    assert_eq!((pruned.deleted, pruned.floor_revision), (1, Some(2)));
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2],
        "the authorized prune cut the older checkpoint"
    );
    let truncated = expect_reject(
        replay(&creator.adapter, &scope_of(SPACE), "ke_history", 1).await,
        "replay the checkpoint the authorized prune cut",
    );
    assert_eq!(truncated.code, SpokeRejectCode::HistoryTruncated);
    assert_eq!(
        truncated
            .details
            .clone()
            .unwrap_or_default()
            .get("floor_revision"),
        Some(&json!(2))
    );
}

/// Admission precedes existence on both history ops: a Mind the caller is not admitted to, a Mind
/// that is no Mind at all, and a frozen Mind without a grant answer byte for byte, with no
/// details — and none of them reaches the dedup claim, so no prune row is written for a refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_history_face_refuses_every_mind_it_does_not_admit_alike() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    let connection = fixture.store.connection();
    seed_history(
        &fixture.store,
        COLLECTION_TWO,
        "ke_two",
        &[
            "the mill opens at dawn",
            "the mill closes at dusk",
            "the mill opens again at dawn",
        ],
    )
    .await;
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(SPACE_TWO)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("freeze the second Mind");
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, two_principal_admission()).await;
    let peer = connect_as(&surface, &PEER_TWO_SEED, &HISTORY_CAPABILITIES).await;
    let dialer = &*peer.adapter;

    let mut refusals = Vec::new();
    for (label, scope_id) in [
        (
            "a Mind that exists and admits this caller to nothing",
            SPACE,
        ),
        ("a Mind that is no Mind at all", "spc_no_such_mind"),
        ("a frozen Mind without a grant", SPACE_TWO),
    ] {
        refusals.push(assert_history_admission_refusal(
            replay(dialer, &scope_of(scope_id), "ke_absent", 1).await,
            label,
        ));
        refusals.push(assert_history_admission_refusal(
            dialer
                .prune_history(&scope_of(scope_id), "knowledge_entry", "ke_absent", 1, None)
                .await,
            label,
        ));
    }
    let unadmitted = refusals.remove(0);
    for (index, reject) in refusals.into_iter().enumerate() {
        assert_eq!(
            reject,
            unadmitted,
            "refusal {} is the same bytes as the unadmitted Mind's",
            index + 1
        );
    }
    assert_eq!(
        dedup_row_count(&connection, COLLECTION).await
            + dedup_row_count(&connection, COLLECTION_TWO).await,
        0,
        "a refused prune never reaches the dedup claim"
    );

    sqlx::query("UPDATE memory_spaces SET status = 'active' WHERE space_id = ?")
        .bind(SPACE_TWO)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("unfreeze the second Mind");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind("grt_two_peer")
    .bind(SPACE_TWO)
    .bind(PEER_TWO_PRINCIPAL)
    .bind(json!(["knowledge_read", "knowledge_write"]).to_string())
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("grant the peer its own Mind");
    let served = expect_ok(
        replay(dialer, &scope_of(SPACE_TWO), "ke_two", 2).await,
        "a replay in the peer's own Mind",
    );
    assert_eq!(served.entity_id.as_str(), "ke_two");
    let pruned = expect_ok(
        dialer
            .prune_history(&scope_of(SPACE_TWO), "knowledge_entry", "ke_two", 1, None)
            .await,
        "a prune in the peer's own Mind",
    );
    assert_eq!((pruned.deleted, pruned.floor_revision), (1, Some(2)));
}

/// One more revision of `entry_id` in `collection`: the live revision is read back and the next
/// one written, so the append lands where a creator's put would.
async fn append_revision(store: &MindStore, collection: &str, entry_id: &str, summary: &str) {
    let connection = store.connection();
    let live: i64 = sqlx::query_scalar(
        "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the live revision");
    expect_ok(
        store
            .knowledge(KnowledgeScope::new(collection))
            .put_knowledge_entry(served_entry(entry_id, summary), Some(live as u64))
            .await,
        "append one revision",
    );
}

/// The record lives in the database file, not in the process: after the session, the surface and
/// the serve are gone, a reopened file answers the prune's recorded outcome instead of executing
/// again against checkpoints the original call never saw.
///
/// Before the reopen: the entry holds revisions 1 to 3, a prune under `key-one` answers
/// `{ deleted: 1, floor_revision: 2 }`, revision 1 answers `HISTORY_TRUNCATED`, and the Mind's
/// namespace holds one settled row — a digest and an outcome.
///
/// Between: the whole serving stack is dropped and the same file is reopened through
/// `MindStore::open`, a new surface and a new signed session are assembled, and one more revision
/// is written — checkpoint 3, which the first prune never saw.
///
/// After: the same key and payload answer the recorded `{ deleted: 1, floor_revision: 2 }` rather
/// than a new count, and checkpoints 2 and 3 still replay, where a second execution would have cut
/// checkpoint 2. The same key with another payload answers `IDEMPOTENCY_CONFLICT`; the same
/// principal and idempotency key against the other Mind finds no row in its own namespace, so that
/// prune executes there and this Mind's row and outcome are untouched; a claim with no outcome
/// answers `RECEIPT_EXPIRED` without reaching the port; and a fresh key executes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_replays_its_recorded_outcome_after_the_store_is_reopened() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant_in_second(
            "grt_two_creator",
            PRINCIPAL,
            &["knowledge_read", "knowledge_write"],
        )
        .await;
    let path = fixture.db_path();
    let tenants = fixture.tenants();
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    seed_history(
        &fixture.store,
        COLLECTION_TWO,
        "ke_history_two",
        &[
            "the mill opens at dawn",
            "the mill turns",
            "the mill slows",
            "the mill stops",
            "the mill opens again",
        ],
    )
    .await;
    let scope = scope_of(SPACE);
    let connection = fixture.store.connection();

    let (dir, serve) = fixture.serve();

    let first = {
        let surface = history_surface(&serve, principal_admission()).await;
        let session = connect(&surface, &HISTORY_CAPABILITIES).await;
        let dialer = &*session.adapter;
        let first = expect_ok(
            dialer
                .prune_history(&scope, "knowledge_entry", "ke_history", 1, Some("key-one"))
                .await,
            "the first prune",
        );
        assert_eq!((first.deleted, first.floor_revision), (1, Some(2)));
        let truncated = expect_reject(
            replay(dialer, &scope, "ke_history", 1).await,
            "replay the checkpoint the first prune cut",
        );
        assert_eq!(truncated.code, SpokeRejectCode::HistoryTruncated);
        first
    };
    let key_one = dedup_key(SPACE, PRINCIPAL, "key-one");
    assert_eq!(dedup_row_count(&connection, COLLECTION).await, 1, "one row");
    let first_row = dedup_row(&connection, COLLECTION, &key_one).await;
    assert!(
        first_row.0.is_some() && first_row.1.is_some(),
        "the row is a settled outcome, not a claim: {first_row:?}"
    );

    drop(tenants);
    drop(serve);
    connection
        .close()
        .await
        .expect("close the prune replay connection");

    let root = path
        .parent()
        .and_then(std::path::Path::parent)
        .and_then(std::path::Path::parent)
        .expect("authority root above tenants/<tenant>/authority.sqlite3")
        .to_path_buf();
    let tenants = Arc::new(match TenantAuthorities::open(root).await {
        SpokeResult::Ok(tenants) => tenants,
        SpokeResult::Reject(reject) => panic!("reopen authority root: {reject:?}"),
    });
    let acme = expect_ok(tenants.for_tenant("acme").await, "reopen acme");
    let reopened = MindStore::from_tenant(&acme, mindcore_runtime::HostServices::single_threaded());
    append_revision(
        &reopened,
        COLLECTION,
        "ke_history",
        "the gate is bolted at midnight",
    )
    .await;
    let connection = reopened.connection();
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2, 3],
        "the append wrote checkpoint 3 above the first prune's floor"
    );
    let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
    let serve = expect_ok(
        MindcoreServe::new(reopened, tenants, repos, false, |_targets| Ok(())),
        "the serve assembly",
    );
    let surface = history_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &HISTORY_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let replayed = expect_ok(
        dialer
            .prune_history(&scope, "knowledge_entry", "ke_history", 1, Some("key-one"))
            .await,
        "the same key and payload after a reopen",
    );
    assert_eq!(
        (replayed.deleted, replayed.floor_revision),
        (first.deleted, first.floor_revision),
        "the recorded outcome replays instead of executing against the newer checkpoint"
    );
    for revision in [2u64, 3] {
        expect_ok(
            replay(dialer, &scope, "ke_history", revision).await,
            "the replayed prune cut nothing, so both checkpoints above the floor still replay",
        );
    }
    assert_eq!(
        dedup_row(&connection, COLLECTION, &key_one).await,
        first_row,
        "a replay leaves the recorded row exactly as it was"
    );

    let conflict = expect_reject(
        dialer
            .prune_history(&scope, "knowledge_entry", "ke_history", 2, Some("key-one"))
            .await,
        "the same key with another keep",
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);

    let other = expect_ok(
        dialer
            .prune_history(
                &scope_of(SPACE_TWO),
                "knowledge_entry",
                "ke_history_two",
                1,
                Some("key-one"),
            )
            .await,
        "the other Mind's prune under the same principal and key",
    );
    assert_eq!(
        (other.deleted, other.floor_revision),
        (3, Some(4)),
        "the other Mind executed its own prune rather than replaying this Mind's outcome"
    );
    assert_eq!(
        dedup_row(&connection, COLLECTION, &key_one).await,
        first_row,
        "this Mind's recorded outcome is untouched by the other Mind's prune"
    );
    let other_key = dedup_key(SPACE_TWO, PRINCIPAL, "key-one");
    let other_row = dedup_row(&connection, COLLECTION_TWO, &other_key).await;
    assert!(
        other_row.0.is_some() && other_row.1.is_some(),
        "the other Mind's outcome lives in its own namespace: {other_row:?}"
    );
    assert_eq!(dedup_row_count(&connection, COLLECTION_TWO).await, 1);
    assert_eq!(dedup_row_count(&connection, COLLECTION).await, 1);
    let replayed = expect_ok(
        dialer
            .prune_history(&scope, "knowledge_entry", "ke_history", 1, Some("key-one"))
            .await,
        "this Mind's same-key replay after the other Mind's prune",
    );
    assert_eq!(
        (replayed.deleted, replayed.floor_revision),
        (first.deleted, first.floor_revision),
        "this Mind's recorded outcome is still the one it answered"
    );

    let claimed_key = dedup_key(SPACE, PRINCIPAL, "key-claimed");
    sqlx::query("INSERT INTO history_dedup (namespace, key, principal) VALUES (?, ?, ?)")
        .bind(COLLECTION)
        .bind(&claimed_key)
        .bind(PRINCIPAL)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("insert an unsettled claim");
    let unsettled = expect_reject(
        dialer
            .prune_history(
                &scope,
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-claimed"),
            )
            .await,
        "a prune whose key holds a claim with no outcome",
    );
    assert_eq!(unsettled.code, SpokeRejectCode::ReceiptExpired);
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2, 3],
        "an unsettled claim never reaches the port"
    );

    let fresh = expect_ok(
        dialer
            .prune_history(&scope, "knowledge_entry", "ke_history", 1, Some("key-two"))
            .await,
        "a new key runs the prune again",
    );
    assert_eq!(
        (fresh.deleted, fresh.floor_revision),
        (1, Some(3)),
        "the fresh key really pruned: the floor moved onto the newer checkpoint"
    );
    let truncated = expect_reject(
        replay(dialer, &scope, "ke_history", 2).await,
        "replay the checkpoint the fresh key cut",
    );
    assert_eq!(truncated.code, SpokeRejectCode::HistoryTruncated);
    assert_eq!(
        truncated
            .details
            .clone()
            .unwrap_or_default()
            .get("floor_revision"),
        Some(&json!(3))
    );

    drop(dir);
}

/// The single-connection sequence, end to end: the admission callback, the dedup claim, the port
/// call and the record all complete on the store's one owned connection.
///
/// A prune refused by the port is the sharpest witness of the order. The service claims the key
/// first, the port then refuses it (the caller holds only `recall`), and the service records the
/// refusal — so a later call under the same principal and key replays that refusal even after the
/// caller has been granted the covering capabilities. Nothing is deleted, and the recorded outcome
/// is the port's own refusal. A sequence that skipped the claim would execute once the grant
/// arrives; one that recorded before claiming would write no row.
///
/// The connection is the production `MindStore::open` handle, which owns exactly one connection:
/// the claim releases it before the port is awaited, the port's own transactions take and release
/// it, and the record takes it again. Two leases held at once would deadlock this test.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prune_settles_its_claim_and_its_record_on_the_single_connection() {
    let fixture = Fixture::open().await;
    fixture
        .grant("grt_recall_peer_two", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    let connection = fixture.store.connection();
    // The production open path owns exactly one connection, so the order is a real constraint:
    // while one lease is held, no other acquisition is served.
    let held = connection.acquire().await.expect("conn");
    let mut second = Box::pin(connection.acquire());
    std::future::poll_fn(|cx| {
        let polled = second.as_mut().poll(cx);
        assert!(
            polled.is_pending(),
            "the production open path serves one connection, so the order is a real constraint"
        );
        std::task::Poll::Ready(())
    })
    .await;
    drop(second);
    drop(held);
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, two_principal_admission()).await;
    let peer = connect_as(&surface, &PEER_TWO_SEED, &HISTORY_CAPABILITIES).await;
    let key = dedup_key(SPACE, PEER_TWO_PRINCIPAL, "key-order");

    let refused = assert_scope_refusal(
        peer.adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-order"),
            )
            .await,
        "a prune the port refuses",
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "the refused prune deleted nothing"
    );
    let (digest, outcome) = dedup_row(&connection, COLLECTION, &key).await;
    assert!(
        digest.is_some(),
        "the claim and the record both ran: {digest:?}"
    );
    let outcome = outcome.expect("the refused prune settled its outcome");
    assert!(
        outcome.contains("knowledge scope not authorized"),
        "the recorded outcome is the port's own refusal: {outcome}"
    );

    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind("grt_covering_peer_two")
    .bind(SPACE)
    .bind(PEER_TWO_PRINCIPAL)
    .bind(json!(["knowledge_read", "knowledge_write"]).to_string())
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("grant the covering capabilities");
    let replayed = expect_reject(
        peer.adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-order"),
            )
            .await,
        "the same key after the grant arrives",
    );
    assert_eq!(
        replayed, refused,
        "the recorded refusal replays verbatim instead of executing"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "the replay did not execute the now-authorized prune"
    );

    let fresh = expect_ok(
        peer.adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-order-fresh"),
            )
            .await,
        "a fresh key executes under the covering grant",
    );
    assert_eq!((fresh.deleted, fresh.floor_revision), (1, Some(2)));
}

/// A settlement failure is never answered as success. The prune commits, the outcome row cannot
/// be written, and the caller is told its outcome is unknown — never given the prune result it
/// could not recover later. A same-key retry then reads the claim, not a phantom success.
///
/// The fault is a trigger refusing the settled write, which is what a full disk or a locked page
/// looks like to that statement. The claim is a plain insert and still lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_settlement_answers_an_uncertain_outcome_and_never_a_prune_result() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, principal_admission()).await;
    let creator = connect(&surface, &HISTORY_CAPABILITIES).await;
    let key = dedup_key(SPACE, PRINCIPAL, "key-unsettled");

    sqlx::query(
        "CREATE TRIGGER refuse_settlement BEFORE UPDATE ON history_dedup \
         WHEN NEW.payload_digest IS NOT NULL \
         BEGIN SELECT RAISE(ABORT, 'settlement refused'); END",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("install the settlement fault");

    let unsettled = expect_reject(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-unsettled"),
            )
            .await,
        "a prune whose outcome could not be settled",
    );
    assert_eq!(
        unsettled.code,
        SpokeRejectCode::OutcomeUncertain,
        "the caller is told the outcome is unknown: {unsettled:?}"
    );
    assert_eq!(
        unsettled
            .details
            .as_ref()
            .and_then(|details| details.get("retry_class"))
            .and_then(Value::as_str),
        Some("uncertain"),
        "Connect's own uncertain class, so the caller knows to replay the key"
    );
    assert!(
        unsettled.message.contains("outcome is unknown"),
        "the answer says the outcome is unknown rather than claiming a receipt: {}",
        unsettled.message
    );

    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2],
        "the prune ran"
    );
    assert_eq!(
        dedup_row_count(&connection, COLLECTION).await,
        0,
        "the unsettled settlement left no claim, so the key stays claimable"
    );

    sqlx::query("DROP TRIGGER refuse_settlement")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("remove the settlement fault");
    let recovered = expect_ok(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-unsettled"),
            )
            .await,
        "the same key executes once the settlement fault cleared",
    );
    assert_eq!(
        (recovered.deleted, recovered.floor_revision),
        (0, None),
        "the recovered prune ran against the state the first one left"
    );
    let (digest, outcome) = dedup_row(&connection, COLLECTION, &key).await;
    assert!(
        digest.is_some() && outcome.is_some(),
        "the recovered prune settled its outcome: {digest:?} / {outcome:?}"
    );

    let replayed = expect_ok(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-unsettled"),
            )
            .await,
        "the same key replays its recorded outcome",
    );
    assert_eq!(
        (replayed.deleted, replayed.floor_revision),
        (recovered.deleted, recovered.floor_revision),
        "the replay answers the recorded result"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2],
        "no second prune ran"
    );
}

/// A storage fault the port answers is not the key's settled outcome, and it does not consume the
/// key either. The prune's checkpoint read fails before the cut, so the caller is told the outcome
/// is unknown; the claim the lookup took is released, so once the fault clears the same
/// `idempotency_key` executes and records its outcome instead of answering `RECEIPT_EXPIRED` for
/// the database's lifetime.
///
/// The fault is installed on the statement the prune itself runs: a view over
/// `knowledge_entry_revisions` calling a missing function fails at prepare time, after admission and
/// after the claim, so the fault is the port's — the store's `InternalError`, the one fault code the
/// served prune path answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_port_storage_fault_is_released_so_the_same_key_executes() {
    let fixture = Fixture::open().await;
    let connection = fixture.store.connection();
    seed_history(
        &fixture.store,
        COLLECTION,
        "ke_history",
        &[
            "the gate opens at dawn",
            "the gate closes at dusk",
            "the gate opens again at dawn",
        ],
    )
    .await;
    let (_dir, serve) = fixture.serve();
    let surface = history_surface(&serve, principal_admission()).await;
    let creator = connect(&surface, &HISTORY_CAPABILITIES).await;
    let key = dedup_key(SPACE, PRINCIPAL, "key-faulted");

    sqlx::query("ALTER TABLE knowledge_entry_revisions RENAME TO knowledge_entry_revisions_intact")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("move the checkpoints aside");
    sqlx::query(
        "CREATE VIEW knowledge_entry_revisions AS \
         SELECT collection, entry_id, revision, payload, cognition_head_seq, recorded_at \
         FROM knowledge_entry_revisions_intact WHERE no_such_function()",
    )
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("install a checkpoint read that faults");

    let faulted = expect_reject(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-faulted"),
            )
            .await,
        "a prune whose checkpoint read faulted",
    );
    assert_eq!(
        faulted.code,
        SpokeRejectCode::OutcomeUncertain,
        "a fault is answered as an unsettled settlement, not stored: {faulted:?}"
    );
    assert_eq!(
        dedup_row_count(&connection, COLLECTION).await,
        0,
        "the fault was neither recorded as the key's outcome nor left as a claim"
    );
    assert_eq!(
        intact_checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [1, 2],
        "the faulted prune never reached the store"
    );

    sqlx::query("DROP VIEW knowledge_entry_revisions")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("drop the faulting view");
    sqlx::query("ALTER TABLE knowledge_entry_revisions_intact RENAME TO knowledge_entry_revisions")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("remove the fault");

    assert_eq!(
        dedup_row_count(&connection, COLLECTION).await,
        0,
        "the faulted key left no claim behind"
    );

    let recovered = expect_ok(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-faulted"),
            )
            .await,
        "the same key executes once the fault cleared",
    );
    assert_eq!(
        (recovered.deleted, recovered.floor_revision),
        (1, Some(2)),
        "the retry executed the prune it could not start under the fault"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2],
        "the executed prune cut the older checkpoint"
    );
    let (digest, outcome) = dedup_row(&connection, COLLECTION, &key).await;
    assert!(
        digest.is_some() && outcome.is_some(),
        "the recovery settled the key's outcome: {digest:?} / {outcome:?}"
    );
    let outcome = outcome.expect("the recovery recorded an outcome");
    assert!(
        outcome.contains("\"deleted\""),
        "the recorded outcome is the executed prune result: {outcome}"
    );

    let replayed = expect_ok(
        creator
            .adapter
            .prune_history(
                &scope_of(SPACE),
                "knowledge_entry",
                "ke_history",
                1,
                Some("key-faulted"),
            )
            .await,
        "the same key replays its recorded outcome",
    );
    assert_eq!(
        (replayed.deleted, replayed.floor_revision),
        (recovered.deleted, recovered.floor_revision),
        "the replay answers the recorded result"
    );
    assert_eq!(
        checkpoint_revisions(&connection, COLLECTION, "ke_history").await,
        [2],
        "the replay did not execute a second prune"
    );
}

/// A session that serves adoption negotiates the family with the knowledge face that admits it:
/// Connect's compound gate requires both.
const ADOPTION_CAPABILITIES: [&str; 3] = [
    "spoke-knowledge",
    "spoke-knowledge-scoped",
    "spoke-knowledge-adoption",
];

/// The host's one configured source: a scope id it owns on the wire, and the one shared
/// collection every admitted Mind copies from.
const ADOPT_SOURCE_SCOPE: &str = "spc_shared_source";
const ADOPT_SOURCE_COLLECTION: &str = "shared-source";

fn adoption_route() -> AdoptionRoute {
    AdoptionRoute {
        scope_id: ADOPT_SOURCE_SCOPE.to_string(),
        source: KnowledgeScope::new(ADOPT_SOURCE_COLLECTION),
    }
}

/// A surface whose adoption face is composed over the knowledge face, for `principals`.
async fn adoption_surface(serve: &MindcoreServe, principals: MemoryAdmission) -> MindcoreSurface {
    let mut faces = faces(
        hello("runtime", &ADOPTION_CAPABILITIES),
        None,
        MindProviders::default(),
    );
    faces.knowledge = true;
    faces.adoption = Some(adoption_route());
    faces.principals = principals;
    surface(serve, faces).await
}

/// A request into the configured source, naming the Mind the caller is admitted to.
fn adopt_request(
    source_entry_id: &str,
    source_revision: u64,
    destination: &str,
    key: &str,
) -> KnowledgeAdoptRequest {
    typed(json!({
        "source_scope_id": ADOPT_SOURCE_SCOPE,
        "source_entry_id": source_entry_id,
        "source_revision": source_revision,
        "destination_scope_id": destination,
        "idempotency_key": key,
    }))
}

/// The same request claiming one named destination slot, so an occupant can be placed there.
fn adopt_into_slot(source_entry_id: &str, slot: &str, key: &str) -> KnowledgeAdoptRequest {
    let mut request = adopt_request(source_entry_id, 1, SPACE, key);
    request.destination_entry_id = Some(slot.parse().expect("non-empty destination id"));
    request
}

/// The shared source's entries, written the way a host's own puts write them.
async fn seed_shared(store: &MindStore, entry_ids: &[&str]) {
    let source = store.knowledge(KnowledgeScope::new(ADOPT_SOURCE_COLLECTION));
    for entry_id in entry_ids {
        expect_ok(
            source
                .put_knowledge_entry(served_entry(entry_id, "shared knowledge"), None)
                .await,
            "seed the shared source",
        );
    }
}

/// One collection's persisted rows, projected whole: every column of every live entry and every
/// stored revision preimage, in a deterministic order.
///
/// `json_object` names each column explicitly instead of `SELECT *`, because the comparison is only
/// meaningful if a column the copy might touch cannot appear silently: a change to `superseded_by`,
/// `history_floor_revision`, a timestamp or the cognition head is a difference here.
type TableRows = (Vec<Value>, Vec<Value>);

async fn table_rows(connection: &ConnectionHandle, collection: &str) -> TableRows {
    let entries: Vec<String> = sqlx::query_scalar(
        "SELECT json_object('collection', collection, 'entry_id', entry_id, \
         'revision', revision, 'history_floor_revision', history_floor_revision, \
         'payload', payload, 'cognition_head_seq', cognition_head_seq, \
         'superseded_by', superseded_by, 'created_at', created_at, 'updated_at', updated_at) \
         FROM knowledge_entries WHERE collection = ? ORDER BY entry_id",
    )
    .bind(collection)
    .fetch_all(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the collection's live entries");
    let revisions: Vec<String> = sqlx::query_scalar(
        "SELECT json_object('collection', collection, 'entry_id', entry_id, \
         'revision', revision, 'payload', payload, 'cognition_head_seq', cognition_head_seq, \
         'recorded_at', recorded_at) \
         FROM knowledge_entry_revisions WHERE collection = ? ORDER BY entry_id, revision",
    )
    .bind(collection)
    .fetch_all(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("read the collection's revision preimages");
    let row = |json: &str| serde_json::from_str::<Value>(json).expect("the row's json");
    (
        entries.iter().map(|json| row(json)).collect(),
        revisions.iter().map(|json| row(json)).collect(),
    )
}

/// Whether one collection's live rows hold `entry_id`.
fn holds(rows: &[Value], entry_id: &str) -> bool {
    rows.iter()
        .any(|row| row.get("entry_id").and_then(Value::as_str) == Some(entry_id))
}

/// The shared source and the admitted Mind's collection together: the pair a failed copy must
/// leave exactly as it found it.
async fn both_collections(connection: &ConnectionHandle) -> (TableRows, TableRows) {
    (
        table_rows(connection, ADOPT_SOURCE_COLLECTION).await,
        table_rows(connection, COLLECTION).await,
    )
}

/// One fault-injection row: the call refuses with `expected`, and neither collection moves.
async fn assert_adoption_writes_nothing(
    session: &Session,
    connection: &ConnectionHandle,
    request: &KnowledgeAdoptRequest,
    expected: SpokeRejectCode,
    case: &str,
) {
    let before = both_collections(connection).await;
    let rejected = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            request,
        )
        .await,
        case,
    );
    assert_eq!(rejected.code, expected, "{case}: {rejected:?}");
    if expected == SpokeRejectCode::InternalError {
        assert_eq!(
            rejected.message, ADOPTION_FAULT,
            "{case}: the diagnostic stays host-side: {rejected:?}"
        );
    }
    assert_eq!(
        both_collections(connection).await,
        before,
        "{case}: the two collections are unchanged"
    );
}

/// A peer holding the creator's default grant adopts from the host's configured source into the
/// Mind it is admitted to, and reads the copy back through that Mind's own knowledge face.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_lands_in_the_admitted_mind_and_reads_back_through_its_knowledge_face() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    assert!(
        capabilities(&surface).contains(&"spoke-knowledge-adoption"),
        "the composed face advertises the family: {:?}",
        capabilities(&surface)
    );
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;
    let source_before = table_rows(&connection, ADOPT_SOURCE_COLLECTION).await;

    let adopted = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-adopt-1"),
        )
        .await,
        "an adoption into the admitted Mind",
    );
    let adopted = wire(adopted);
    assert_eq!(adopted["outcome"], "adopted", "{adopted}");
    assert_eq!(adopted["entry"]["entry_id"], "ke_shared_note");
    let anchor = &adopted["entry"]["adoption_anchor"];
    assert_eq!(anchor["source_scope_id"], ADOPT_SOURCE_SCOPE);
    assert_eq!(anchor["source_entry_id"], "ke_shared_note");
    assert_eq!(anchor["source_revision"], 1);
    assert_eq!(
        table_rows(&connection, ADOPT_SOURCE_COLLECTION).await,
        source_before,
        "the shared source is only ever read"
    );

    let destination = table_rows(&connection, COLLECTION).await;
    assert!(
        holds(&destination.0, "ke_shared_note"),
        "the copy lands in the Mind's own collection: {destination:?}"
    );
    let elsewhere = table_rows(&connection, COLLECTION_TWO).await;
    assert!(
        !holds(&elsewhere.0, "ke_shared_note"),
        "no other Mind's collection holds the copy: {elsewhere:?}"
    );

    let read = expect_ok(
        dialer
            .get_knowledge_entry_in_scope("ke_shared_note", Some(&request_scope(SPACE, None)))
            .await,
        "the copy read back through the knowledge face",
    );
    assert_eq!(read.entry_id, "ke_shared_note");
    assert_eq!(
        read.adoption_anchor
            .as_ref()
            .map(|anchor| (anchor.source_scope_id.as_str(), anchor.source_revision)),
        Some((ADOPT_SOURCE_SCOPE, 1)),
        "the copy keeps the provenance the adoption wrote"
    );
    assert_eq!(
        read.body.summary.as_deref(),
        Some("shared knowledge"),
        "the copy carries the source's content"
    );
}

/// The served adoption destination passes through the same row writer every creator shares, so an
/// activated tenant refuses a reserved-prefix destination id there too: the copy would put a
/// dynamic row outside the claim inventory, where a later document could shadow it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_adoption_destination_under_the_reserved_prefix_is_refused() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.store.connection()).await,
        "activate the destination tenant",
    );
    let database = tenant_database(fixture.dir.path());
    let owner = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let refused = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_into_slot("ke_shared_note", "spec.shadow", "k-adopt-reserved"),
        )
        .await,
        "an adoption naming a reserved-prefix destination",
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some("DOCUMENT_NAMESPACE_RESERVED")
    );
    // The serve owns the fixture's store, so its connection owner closes before the same file is
    // opened again for the row count.
    owner
        .close()
        .await
        .expect("close the adoption store connection");
    let connection = MindStore::open(&database).await.expect("reopen");
    let rows: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id = 'spec.shadow'")
            .fetch_one(&mut *connection.connection().acquire().await.expect("conn"))
            .await
            .expect("count the destination rows");
    connection.close().await;
    assert_eq!(rows, 0, "no dynamic row was copied there");
}

/// Admission precedes existence, and a request member selects nothing: a destination in another
/// Mind answers the target-free `NOT_AUTHORIZED`, and so do a Mind that is no Mind and a frozen
/// Mind the caller holds no grant in — byte for byte, with nothing written. A second authenticated
/// peer admitted to nothing draws the same bytes, so the refusal is the face's, not this caller's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_refuses_every_mind_it_does_not_admit_alike() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    fixture
        .grant_in_second("grt_recall_peer_two", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, three_principal_admission()).await;
    let session = connect_as(&surface, &PEER_TWO_SEED, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;
    let peer = principal_for(PEER_TWO_PRINCIPAL);
    let before = both_collections(&connection).await;

    let cross = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &peer,
            &scope_of(SPACE_TWO),
            &adopt_request("ke_shared_note", 1, SPACE, "k-cross"),
        )
        .await,
        "a destination in another Mind",
    );
    let unknown = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &peer,
            &scope_of(SPACE_TWO),
            &adopt_request("ke_shared_note", 1, "spc_no_such_mind", "k-unknown"),
        )
        .await,
        "a destination in a Mind that is no Mind",
    );
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(SPACE)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("freeze the first Mind");
    let frozen = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &peer,
            &scope_of(SPACE_TWO),
            &adopt_request("ke_shared_note", 1, SPACE, "k-frozen"),
        )
        .await,
        "a destination in a frozen Mind without a grant",
    );

    for (label, reject) in [("unknown Mind", &unknown), ("frozen Mind", &frozen)] {
        assert_eq!(
            reject, &cross,
            "{label}: every admission refusal is the same bytes"
        );
    }
    assert_eq!(cross.code, SpokeRejectCode::NotAuthorized);
    assert!(
        cross.details.is_none(),
        "the target-free refusal carries no details: {cross:?}"
    );

    let stranger = connect_as(&surface, &PEER_THREE_SEED, &ADOPTION_CAPABILITIES).await;
    let from_another_caller = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            &*stranger.adapter,
            &principal_for(PEER_THREE_PRINCIPAL),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-stranger"),
        )
        .await,
        "a second caller naming the same Mind",
    );
    assert_eq!(
        from_another_caller, cross,
        "two different callers draw the same target-free refusal"
    );
    assert_eq!(
        both_collections(&connection).await,
        before,
        "a refused admission writes no copy"
    );
}

/// The wire scenario, stated as the code produces it: `RemoteAdapter::adopt_knowledge_entry`
/// ignores its `principal` and `scope` arguments and serializes only the request, and the responder
/// selects admission from `request.destination_scope_id`. So a request whose destination member
/// names another Mind is an admission attempt on *that* Mind, and this caller holds no grant in it.
/// The answer is the target-free `NOT_AUTHORIZED`: no target in the code, no details, no id in the
/// message, and no copy anywhere.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_destination_member_naming_another_mind_is_the_target_free_refusal() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let before = both_collections(&connection).await;

    let refused = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE_TWO, "k-other-destination"),
        )
        .await,
        "a destination naming another Mind",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
    assert!(
        refused.details.is_none(),
        "the target-free refusal carries no details: {refused:?}"
    );
    for target in [
        SPACE,
        SPACE_TWO,
        COLLECTION,
        COLLECTION_TWO,
        ADOPT_SOURCE_SCOPE,
        ADOPT_SOURCE_COLLECTION,
        "ke_shared_note",
    ] {
        assert!(
            !refused.message.contains(target),
            "the refusal must not name {target}: {refused:?}"
        );
    }
    assert_eq!(
        both_collections(&connection).await,
        before,
        "a refused destination writes no copy"
    );
    let elsewhere = table_rows(&connection, COLLECTION_TWO).await;
    assert!(
        !holds(&elsewhere.0, "ke_shared_note"),
        "the other Mind's collection is untouched: {elsewhere:?}"
    );
}

/// No request member selects the source: a source scope the host did not configure is the same
/// generic absence as a source entry the collection does not hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_unconfigured_source_scope_answers_the_generic_not_found() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;
    let before = both_collections(&connection).await;

    let mut foreign = adopt_request("ke_shared_note", 1, SPACE, "k-foreign-source");
    foreign.source_scope_id = "spc_other_source".parse().expect("non-empty scope id");
    let unconfigured = expect_reject(
        AdoptionPort::adopt_knowledge_entry(dialer, &principal(), &scope_of(SPACE), &foreign).await,
        "a source scope the host did not configure",
    );
    let absent = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_missing", 1, SPACE, "k-absent-source"),
        )
        .await,
        "a source entry the shared collection does not hold",
    );

    assert_eq!(unconfigured.code, SpokeRejectCode::NotFound);
    assert_eq!(
        unconfigured, absent,
        "the caller learns nothing about which scope is configured"
    );
    assert_eq!(
        both_collections(&connection).await,
        before,
        "neither refusal writes a copy"
    );
}

/// A repeat is no write: the same retry key replays the recorded outcome, and a fresh key finds
/// this adoption's own anchor in the slot. Both answer `already_present` over one stored copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_repeat_answers_already_present_through_both_keys() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let first = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-repeat"),
        )
        .await,
        "the first adoption",
    );
    let first = wire(first);
    assert_eq!(first["outcome"], "adopted");
    let settled = both_collections(&connection).await;

    let replay = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-repeat"),
        )
        .await,
        "the same retry key",
    );
    let replay = wire(replay);
    assert_eq!(replay["outcome"], "already_present", "{replay}");
    assert_eq!(replay["entry"]["revision"], first["entry"]["revision"]);

    let fresh_key = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-repeat-fresh"),
        )
        .await,
        "a fresh key over the same source",
    );
    let fresh_key = wire(fresh_key);
    assert_eq!(fresh_key["outcome"], "already_present", "{fresh_key}");
    assert_eq!(fresh_key["entry"]["revision"], first["entry"]["revision"]);

    assert_eq!(
        both_collections(&connection).await,
        settled,
        "a repeat adds no row to either collection"
    );
    let rows = table_rows(&connection, COLLECTION).await.0;
    let copies = rows
        .iter()
        .filter(|row| row.get("entry_id").and_then(Value::as_str) == Some("ke_shared_note"))
        .count();
    assert_eq!(copies, 1, "the slot holds exactly one copy: {rows:?}");
}

/// A retired source resolves to its live terminal: the copy takes the terminal's id, and its
/// anchor records the terminal's own revision whatever the request named.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_retired_source_anchors_its_terminal() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_retired", "ke_terminal"]).await;
    let source = fixture
        .store
        .knowledge(KnowledgeScope::new(ADOPT_SOURCE_COLLECTION));
    expect_ok(
        source.supersede_entry("ke_retired", 1, "ke_terminal").await,
        "retire the source into its terminal",
    );
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;

    let adopted = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_retired", 1, SPACE, "k-retired"),
        )
        .await,
        "an adoption from a retired source",
    );
    let adopted = wire(adopted);
    assert_eq!(adopted["outcome"], "adopted", "{adopted}");
    assert_eq!(
        adopted["entry"]["entry_id"], "ke_terminal",
        "the copy takes the terminal's id: {adopted}"
    );
    let anchor = &adopted["entry"]["adoption_anchor"];
    assert_eq!(anchor["source_entry_id"], "ke_terminal");
    assert_eq!(anchor["source_scope_id"], ADOPT_SOURCE_SCOPE);
    assert_eq!(anchor["source_revision"], 1);
}

/// A principal holding only `recall` is refused the knowledge put; its adoption answers the same
/// bytes, and the Mind's collection holds no copy. The adoption is not reachable ahead of the
/// knowledge face that admits it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_is_not_reachable_ahead_of_the_knowledge_face() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    fixture
        .grant("grt_recall_peer_two", PEER_TWO_PRINCIPAL, &["recall"])
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, two_principal_admission()).await;
    let session = connect_as(&surface, &PEER_TWO_SEED, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;
    let peer = principal_for(PEER_TWO_PRINCIPAL);
    let before = both_collections(&connection).await;

    let put = expect_reject(
        dialer
            .put_knowledge_entry_in_scope(
                served_entry("ke_peer_note", "x"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a put by a principal holding only recall",
    );
    let adopted = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &peer,
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-recall-only"),
        )
        .await,
        "an adoption by the same principal",
    );

    assert_eq!(put.code, SpokeRejectCode::NotAuthorized, "{put:?}");
    assert_eq!(
        adopted, put,
        "the adoption answers the knowledge face's own refusal, byte for byte"
    );
    assert_eq!(
        both_collections(&connection).await,
        before,
        "the refused adoption writes no copy"
    );
}

/// One grant must cover both capabilities on one row: a principal holding `knowledge_read` only
/// and one holding `knowledge_write` without it are each refused and write nothing, while the
/// creator's default grant adopts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_needs_the_write_and_read_grant() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    fixture
        .grant(
            "grt_reader_peer_two",
            PEER_TWO_PRINCIPAL,
            &["knowledge_read"],
        )
        .await;
    fixture
        .grant(
            "grt_writer_peer_three",
            PEER_THREE_PRINCIPAL,
            &["knowledge_write"],
        )
        .await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, three_principal_admission()).await;
    let before = both_collections(&connection).await;

    let reader = connect_as(&surface, &PEER_TWO_SEED, &ADOPTION_CAPABILITIES).await;
    let reader_put = expect_reject(
        reader
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_reader_note", "x"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a knowledge put by a principal holding only knowledge_read",
    );
    let reader_refusal = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            &*reader.adapter,
            &principal_for(PEER_TWO_PRINCIPAL),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-reader"),
        )
        .await,
        "an adoption by a principal holding only knowledge_read",
    );
    assert_eq!(
        reader_refusal, reader_put,
        "the read-only grant's adoption answers its own knowledge put"
    );

    let writer = connect_as(&surface, &PEER_THREE_SEED, &ADOPTION_CAPABILITIES).await;
    let writer_put = expect_reject(
        writer
            .adapter
            .put_knowledge_entry_in_scope(
                served_entry("ke_writer_note", "x"),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "a knowledge put by a principal holding only knowledge_write",
    );
    let writer_refusal = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            &*writer.adapter,
            &principal_for(PEER_THREE_PRINCIPAL),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-writer"),
        )
        .await,
        "an adoption by a principal holding only knowledge_write",
    );
    assert_eq!(
        writer_refusal, writer_put,
        "the write-only grant's adoption answers its own knowledge put"
    );

    assert_eq!(reader_refusal.code, SpokeRejectCode::NotAuthorized);
    assert_eq!(
        reader_refusal, writer_refusal,
        "the split grant answers one refusal, never naming which half is missing"
    );
    assert_eq!(
        both_collections(&connection).await,
        before,
        "neither refused adoption writes a copy"
    );

    let creator = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let adopted = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            &*creator.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_shared_note", 1, SPACE, "k-creator"),
        )
        .await,
        "the creator's default grant covering both capabilities",
    );
    assert_eq!(wire(adopted)["outcome"], "adopted");
}

/// A shared source that advances between two adoption calls does not turn the repeat into a
/// conflict: the destination copy's anchor records the revision the second call asks for, so the
/// copy helper classifies the occupied slot before its create-only revision check and answers
/// `already_present` with the stored copy, exactly as it would had the source never moved.
///
/// The runtime once pre-empted that with the source's current revision, which answered
/// `REVISION_CONFLICT` for a copy the caller already held.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_repeat_adoption_survives_a_source_edit_between_the_calls() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_edited"]).await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;

    let first = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_edited", 1, SPACE, "k-edit-first"),
        )
        .await,
        "the adoption at revision 1",
    );
    let first = wire(first);
    assert_eq!(first["outcome"], "adopted", "{first}");
    assert_eq!(first["entry"]["adoption_anchor"]["source_revision"], 1);
    let copy_revision = first["entry"]["revision"].clone();

    let source = ScopedKnowledgeStore::new(
        connection.clone(),
        KnowledgeScope::new(ADOPT_SOURCE_COLLECTION),
    );
    let edited = expect_ok(
        source
            .put_knowledge_entry(
                served_entry("ke_edited", "the source after an edit"),
                Some(1),
            )
            .await,
        "edit the live source",
    );
    assert_eq!(edited.revision, Some(2), "the source advanced");

    let repeat = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_edited", 1, SPACE, "k-edit-second"),
        )
        .await,
        "the repeat after the source moved to revision 2",
    );
    let repeat = wire(repeat);
    assert_eq!(
        repeat["outcome"], "already_present",
        "a repeat answers the stored copy, never a conflict: {repeat}"
    );
    assert_eq!(
        repeat["entry"]["revision"], copy_revision,
        "the stored copy is served unchanged"
    );
    assert_eq!(repeat["entry"]["adoption_anchor"]["source_revision"], 1);

    let stale = expect_reject(
        AdoptionPort::adopt_knowledge_entry(
            dialer,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_edited", 2, SPACE, "k-edit-stale"),
        )
        .await,
        "a call naming the edited source's revision",
    );
    assert_eq!(stale.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(
        stale
            .details
            .as_ref()
            .and_then(|details| details.get("adopted_revision")),
        Some(&json!(1)),
        "the conflict names the revision the stored copy anchors: {stale:?}"
    );
}

/// A recorded adoption replay is answered after Mind admission alone, so a face that stops there
/// would hand the recorded entry to a peer whose knowledge grant was revoked. The face's scoped
/// admission therefore requires the operation's own grant through the same `authorize_knowledge`
/// call the port makes, and the revoked peer is refused even though the outcome is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_revoked_knowledge_grant_refuses_a_recorded_adoption_replay() {
    let fixture = Fixture::open().await;
    seed_shared(&fixture.store, &["ke_shared_note"]).await;
    let connection = fixture.store.connection();
    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;
    let dialer = &*session.adapter;
    let request = adopt_request("ke_shared_note", 1, SPACE, "k-replay");

    let adopted = expect_ok(
        AdoptionPort::adopt_knowledge_entry(dialer, &principal(), &scope_of(SPACE), &request).await,
        "the first adoption",
    );
    assert_eq!(wire(adopted)["outcome"], "adopted");
    let settled = both_collections(&connection).await;

    let replay = expect_ok(
        AdoptionPort::adopt_knowledge_entry(dialer, &principal(), &scope_of(SPACE), &request).await,
        "the recorded replay while the grant lives",
    );
    assert_eq!(
        wire(replay)["outcome"],
        "already_present",
        "the recorded outcome, served from the dedup record"
    );
    assert_eq!(
        both_collections(&connection).await,
        settled,
        "a replay writes nothing"
    );

    sqlx::query("UPDATE memory_grants SET revoked_at = ? WHERE grant_id = 'grt_knowledge'")
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("revoke the knowledge grant");
    let refused = expect_reject(
        AdoptionPort::adopt_knowledge_entry(dialer, &principal(), &scope_of(SPACE), &request).await,
        "the recorded replay after the knowledge grant is revoked",
    );
    assert_eq!(
        refused.code,
        SpokeRejectCode::NotAuthorized,
        "the revoked grant is the face's own refusal: {refused:?}"
    );
    assert!(
        refused.details.is_none(),
        "the refusal names no capability or Mind: {refused:?}"
    );
    assert_eq!(
        both_collections(&connection).await,
        settled,
        "the refused replay writes nothing either"
    );
}

/// A fault at any statement of the copy leaves both collections exactly as they were: the source
/// absent, an unresolvable chain, a live source at another revision, an occupant in the slot
/// (visible, retired, and one the admitted selection hides), a repeat, a terminal above the served
/// range, and a write the store itself refuses through a `BEFORE INSERT` trigger.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn adoption_fault_at_any_statement_leaves_both_collections_unchanged() {
    let fixture = Fixture::open().await;
    seed_shared(
        &fixture.store,
        &[
            "ke_source",
            "ke_free",
            "ke_cycle_a",
            "ke_cycle_b",
            "ke_fault",
        ],
    )
    .await;
    let connection = fixture.store.connection();
    for (entry_id, successor) in [("ke_cycle_a", "ke_cycle_b"), ("ke_cycle_b", "ke_cycle_a")] {
        sqlx::query(
            "UPDATE knowledge_entries SET superseded_by = ?
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(successor)
        .bind(ADOPT_SOURCE_COLLECTION)
        .bind(entry_id)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("close the retirement cycle");
    }
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(ADOPT_SOURCE_COLLECTION)
    .bind("ke_high")
    .bind(SERVED_REVISION_BOUND as i64 + 1)
    .bind(
        serde_json::to_string(&served_entry(
            "ke_high",
            "a terminal above the served range",
        ))
        .expect("the entry serializes"),
    )
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed a terminal above the served range");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, superseded_by, created_at, updated_at) \
         VALUES (?, ?, 1, ?, ?, ?, ?)",
    )
    .bind(ADOPT_SOURCE_COLLECTION)
    .bind("ke_high_hop")
    .bind(
        serde_json::to_string(&served_entry("ke_high_hop", "a retired hop"))
            .expect("the entry serializes"),
    )
    .bind("ke_high")
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the retired hop onto it");
    let mut unserveable = served_entry("ke_unserveable", "a source the wire cannot carry");
    unserveable.schema_version = std::num::NonZeroU64::new(SCHEMA_VERSION_MAX + 1)
        .expect("a non-zero version above the ceiling");
    let raw = serde_json::to_string(&unserveable).expect("the entry serializes");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, ?, 1, ?, ?, ?)",
    )
    .bind(ADOPT_SOURCE_COLLECTION)
    .bind("ke_unserveable")
    .bind(&raw)
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed a source the served wire cannot carry");
    let mut live_high_payload =
        served_entry("ke_live_high", "a live source above the served range");
    live_high_payload.revision = Some(1);
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(ADOPT_SOURCE_COLLECTION)
    .bind("ke_live_high")
    .bind(SERVED_REVISION_BOUND as i64 + 1)
    .bind(serde_json::to_string(&live_high_payload).expect("the entry serializes"))
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed a live source whose column and payload revisions disagree");
    let destination = fixture.store.knowledge(KnowledgeScope::new(COLLECTION));
    for entry_id in ["ke_taken", "ke_old", "ke_new"] {
        expect_ok(
            destination
                .put_knowledge_entry(served_entry(entry_id, "an occupant"), None)
                .await,
            "seed a destination occupant",
        );
    }
    expect_ok(
        destination.supersede_entry("ke_old", 1, "ke_new").await,
        "retire the destination occupant",
    );
    let mut concealed = served_entry("ke_private", "an occupant the selection hides");
    concealed.disclosure =
        Some(KnowledgeEntryDisclosure::try_from("owner-private").expect("non-empty disclosure"));
    concealed.owner =
        Some(KnowledgeEntryOwner::try_from("prn_somebody_else").expect("non-empty owner"));
    expect_ok(
        destination.put_knowledge_entry(concealed, None).await,
        "seed a destination occupant the admitted selection hides",
    );

    let (_dir, serve) = fixture.serve();
    let surface = adoption_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &ADOPTION_CAPABILITIES).await;

    let live_high = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_live_high", 1, SPACE, "f-live-high"),
        )
        .await,
        "a live source whose revision column sits above the served range",
    );
    let live_high = wire(live_high);
    assert_eq!(live_high["outcome"], "adopted", "{live_high}");
    assert_eq!(
        live_high["entry"]["adoption_anchor"]["source_revision"], 1,
        "the anchor records the requested revision, never the row column: {live_high}"
    );

    let cases: [(&str, KnowledgeAdoptRequest, SpokeRejectCode); 8] = [
        (
            "a source the shared collection does not hold",
            adopt_request("ke_missing", 1, SPACE, "f-absent"),
            SpokeRejectCode::NotFound,
        ),
        (
            "an unresolvable retirement chain",
            adopt_request("ke_cycle_a", 1, SPACE, "f-cycle"),
            SpokeRejectCode::SourceRetired,
        ),
        (
            "a live source at another revision",
            adopt_request("ke_source", 2, SPACE, "f-stale"),
            SpokeRejectCode::RevisionConflict,
        ),
        (
            "a visible occupant of the slot",
            adopt_into_slot("ke_free", "ke_taken", "f-visible"),
            SpokeRejectCode::RevisionConflict,
        ),
        (
            "a retired occupant of the slot",
            adopt_into_slot("ke_free", "ke_old", "f-retired"),
            SpokeRejectCode::RevisionConflict,
        ),
        (
            "an occupant the admitted selection hides",
            adopt_into_slot("ke_free", "ke_private", "f-hidden"),
            SpokeRejectCode::RevisionConflict,
        ),
        (
            "a terminal above the served range",
            adopt_request("ke_high_hop", 1, SPACE, "f-high"),
            SpokeRejectCode::InternalError,
        ),
        (
            "a source whose schema_version the wire cannot carry",
            adopt_request("ke_unserveable", 1, SPACE, "f-unserveable"),
            SpokeRejectCode::InternalError,
        ),
    ];
    for (case, request, expected) in cases {
        assert_adoption_writes_nothing(&session, &connection, &request, expected, case).await;
    }

    let first = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_free", 1, SPACE, "f-repeat-first"),
        )
        .await,
        "the first copy of the repeat pair",
    );
    assert_eq!(wire(first)["outcome"], "adopted");
    let settled = both_collections(&connection).await;
    let repeat = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_free", 1, SPACE, "f-repeat-second"),
        )
        .await,
        "the repeat",
    );
    assert_eq!(wire(repeat)["outcome"], "already_present");
    assert_eq!(
        both_collections(&connection).await,
        settled,
        "the repeat adds no row"
    );

    let trigger = format!(
        "CREATE TRIGGER inject_adoption_write_fault \
         BEFORE INSERT ON knowledge_entries \
         WHEN NEW.collection = '{COLLECTION}' \
         BEGIN SELECT RAISE(ABORT, 'injected adoption write fault'); END"
    );
    sqlx::query(sqlx::AssertSqlSafe(trigger))
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("install the write fault");
    assert_adoption_writes_nothing(
        &session,
        &connection,
        &adopt_request("ke_fault", 1, SPACE, "f-write"),
        SpokeRejectCode::InternalError,
        "a write the destination refuses",
    )
    .await;
    sqlx::query("DROP TRIGGER inject_adoption_write_fault")
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("remove the write fault");

    let adopted = expect_ok(
        AdoptionPort::adopt_knowledge_entry(
            &*session.adapter,
            &principal(),
            &scope_of(SPACE),
            &adopt_request("ke_fault", 1, SPACE, "f-write-retry"),
        )
        .await,
        "the same call once the fault is removed",
    );
    assert_eq!(wire(adopted)["outcome"], "adopted");
    let stored = expect_ok(
        destination.get_knowledge_entry("ke_fault").await,
        "the copy the retried call wrote",
    );
    assert_eq!(stored.entry_id, "ke_fault");
}

#[derive(serde::Deserialize)]
struct GoldenEnvelope<'a> {
    #[serde(borrow)]
    request_id: &'a serde_json::value::RawValue,
    #[serde(borrow)]
    signature: &'a serde_json::value::RawValue,
}

fn mask_wire_frame(frame: &str, envelope: &GoldenEnvelope<'_>) -> String {
    let mut spans = [envelope.request_id.get(), envelope.signature.get()].map(|value| {
        let start = value.as_ptr() as usize - frame.as_ptr() as usize;
        (start, start + value.len())
    });
    spans.sort_unstable();
    let mut masked = String::with_capacity(frame.len());
    let mut cursor = 0;
    for (start, end) in spans {
        masked.push_str(&frame[cursor..start]);
        masked.push_str("\"<masked>\"");
        cursor = end;
    }
    masked.push_str(&frame[cursor..]);
    masked
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recall_context_wire_matches_cdb5990() {
    let sample = r#"{"signature" : "a\"b", "payload":{"request_id":"keep"}, "request_id":"id"}"#;
    let sample_envelope: GoldenEnvelope<'_> = serde_json::from_str(sample).unwrap();
    assert_eq!(
        mask_wire_frame(sample, &sample_envelope),
        r#"{"signature" : "<masked>", "payload":{"request_id":"keep"}, "request_id":"<masked>"}"#
    );

    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let embedder = Arc::new(RotatingEmbedder::new(
        axes_identity("1"),
        axes_identity("2"),
    ));
    let surface = surface(
        &serve,
        faces(
            hello("runtime", &[]),
            None,
            MindProviders {
                embedder: Some(embedder.clone()),
                ..MindProviders::default()
            },
        ),
    )
    .await;
    let session = connect(&surface, &[RECALL_CONTEXT]).await;
    session.wire.drain();
    session.wire.drain_sent();
    expect_ok(
        session
            .adapter
            .invoke_tool(RECALL_CONTEXT, query_recall_arguments())
            .await,
        "recall",
    );
    assert!(embedder.embedded().iter().any(|text| text == "north gate"));
    let frames = session.wire.drain();
    assert_eq!(frames.len(), 1, "unexpected response frames: {frames:?}");
    let requests = session.wire.drain_sent();
    assert_eq!(requests.len(), 1, "unexpected request frames: {requests:?}");
    let request: Value = serde_json::from_str(&requests[0]).unwrap();
    assert_eq!(request["op"], RECALL_CONTEXT);

    let envelope: GoldenEnvelope<'_> = serde_json::from_str(&frames[0]).unwrap();
    let response_id: String = serde_json::from_str(envelope.request_id.get()).unwrap();
    assert_eq!(request["request_id"], response_id);
    assert_eq!(
        mask_wire_frame(&frames[0], &envelope).as_bytes(),
        include_bytes!("recall_context_base_cdb5990.golden")
    );
}

/// The v1 identity for one fixture Mind and local id (the codec is the oracle).
fn v1(scope: &str, local: &str) -> String {
    encode_id(scope, local).expect("the fixture identity is encodable")
}

fn view_l0() -> KnowledgeViewRequest {
    serde_json::from_value(json!({ "layers": ["l0"] })).expect("view JSON")
}

fn assert_identity(reject: &SpokeReject, field: &str, reason: &str) {
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    let details = reject.details.as_ref().expect("the named refusal");
    assert_eq!(details["field"], json!(field), "{reject:?}");
    assert_eq!(details["reason"], json!(reason), "{reject:?}");
}

/// V26–V28 over the signed responder: a standard get decodes before authorization and refuses
/// malformed, bare and cross-Mind ids by name, with no entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standard_get_refuses_non_canonical_and_cross_mind_ids_over_the_wire() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let dialer = &*session.adapter;
    let scope = request_scope(SPACE, None);

    let long_entry = format!("v1:m:{}", "a".repeat(65));
    for entry_id in [
        "v1::d",
        "v1:m:",
        "v1:m:d:extra",
        "v1:M:d",
        "v1:m:d%6fc",
        "v1:m:d%2f",
        "v1:m:d%",
        "v1:m:d%zz",
        "v1:m:%FF",
        long_entry.as_str(),
    ] {
        let reject = expect_reject(
            dialer
                .get_knowledge_entry_view(entry_id, view_l0(), Some(&scope))
                .await,
            "V26's malformed id",
        );
        assert_identity(&reject, "entry_id", "ENTRY_ID_MALFORMED");
    }
    for entry_id in ["d", "v2:m:d"] {
        let reject = expect_reject(
            dialer
                .get_knowledge_entry_view(entry_id, view_l0(), Some(&scope))
                .await,
            "V27's bare id",
        );
        assert_identity(&reject, "entry_id", "ENTRY_ID_BARE");
    }
    let reject = expect_reject(
        dialer
            .get_knowledge_entry_view(&v1(SPACE_TWO, CARRIER_TWO), view_l0(), Some(&scope))
            .await,
        "V28's cross-Mind id",
    );
    assert_identity(&reject, "entry_id", "ENTRY_ID_SCOPE_MISMATCH");
}

/// V31 over the signed responder: a hydrate handle with a bare or malformed entry id rejects
/// the whole request by name, with no spans.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hydration_refuses_bare_and_malformed_handle_ids_over_the_wire() {
    let fixture = Fixture::open().await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let dialer = &*session.adapter;
    for (entry_id, reason) in [("d", "ENTRY_ID_BARE"), ("v1::x", "ENTRY_ID_MALFORMED")] {
        let request: KnowledgeHydrateRequest = serde_json::from_value(json!({
            "handles": [{
                "entry_id": entry_id,
                "revision": 1,
                "section_id": "alpha",
                "label": "alpha",
                "byte_size": 5,
            }],
        }))
        .expect("hydrate request JSON");
        let reject = expect_reject(dialer.hydrate_knowledge(&request).await, "V31's handle id");
        assert_identity(&reject, "handles.entry_id", reason);
    }
}

/// V23–V24 over the signed responder: one session reaches two Minds holding the same local id
/// and revision, and each standard get/list carries its own v1 ids and its own content.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_minds_with_the_same_local_id_serve_their_own_views_over_the_wire() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant_in_second("grt_second_reader", PRINCIPAL, &["knowledge_read"])
        .await;
    for (collection, summary) in [(COLLECTION, "first x"), (COLLECTION_TWO, "second x")] {
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, 'x', 1, ?, ?, ?)",
        )
        .bind(collection)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": "x",
                "entry_type": "note",
                "canonical_name": "shared x",
                "status": "confirmed",
                "revision": 1,
                "body": { "summary": summary },
                "extensions": {},
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed the shared local id");
    }
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let dialer = &*session.adapter;

    let first = expect_ok(
        dialer
            .get_knowledge_entry_view(
                &v1(SPACE, "x"),
                view_l0(),
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "V23's first get",
    );
    let second = expect_ok(
        dialer
            .get_knowledge_entry_view(
                &v1(SPACE_TWO, "x"),
                view_l0(),
                Some(&request_scope(SPACE_TWO, None)),
            )
            .await,
        "V23's second get",
    );
    assert_eq!(first.entry_id, v1(SPACE, "x"));
    assert_eq!(second.entry_id, v1(SPACE_TWO, "x"));
    assert_eq!(first.summary.as_deref(), Some("first x"));
    assert_eq!(second.summary.as_deref(), Some("second x"));

    let first_list = expect_ok(
        dialer
            .list_knowledge_entries_view(&request_scope(SPACE, None), view_l0())
            .await,
        "V24's first list",
    );
    let second_list = expect_ok(
        dialer
            .list_knowledge_entries_view(&request_scope(SPACE_TWO, None), view_l0())
            .await,
        "V24's second list",
    );
    let first_prefix = format!(
        "{}:",
        v1(SPACE, "x").rsplit_once(':').expect("two components").0
    );
    let second_prefix = format!(
        "{}:",
        v1(SPACE_TWO, "x")
            .rsplit_once(':')
            .expect("two components")
            .0
    );
    assert!(first_list
        .iter()
        .all(|entry| entry.entry_id.starts_with(&first_prefix)));
    assert!(second_list
        .iter()
        .all(|entry| entry.entry_id.starts_with(&second_prefix)));
    let first_ids: Vec<&str> = first_list
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    let second_ids: Vec<&str> = second_list
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    assert!(first_ids.contains(&v1(SPACE, CARRIER).as_str()));
    assert!(second_ids.contains(&v1(SPACE_TWO, CARRIER_TWO).as_str()));
}

const SHARED_BODY: &str =
    "---\ncanonical_path: docs/shared.md\nsummary: the shared document\n---\n\n\
# Shared\n\n## alpha {#alpha kind=policy}\n\nfirst alpha text\n\n\
## beta {#beta kind=policy}\n\nsecond beta text\n\n\
## gamma {#gamma kind=policy}\n\nthird gamma text\n";

const SHARED_BODY_TWO: &str =
    "---\ncanonical_path: docs/shared-two.md\nsummary: the other shared document\n---\n\n\
# Shared two\n\n## alpha {#alpha kind=policy}\n\nfirst other alpha text\n\n\
## beta {#beta kind=policy}\n\nsecond other beta text\n\n\
## gamma {#gamma kind=policy}\n\nthird other gamma text\n";

fn view_l1() -> KnowledgeViewRequest {
    serde_json::from_value(json!({ "layers": ["l0", "l1"] })).expect("view JSON")
}

/// V23 over the signed responder with real documents: two Minds hold the same local id and
/// revision with different section text, the l1 get/list carry their own v1 ids, and hydrating
/// each handle returns that Mind's bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v23_signed_responder_two_minds_two_documents_with_sections() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant_in_second("grt_v23_two", PRINCIPAL, &["knowledge_read"])
        .await;
    fixture
        .publish_document(COLLECTION, "spec.shared", SHARED_BODY)
        .await;
    fixture
        .publish_document(COLLECTION_TWO, "spec.shared", SHARED_BODY_TWO)
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let dialer = &*session.adapter;

    let first = expect_ok(
        dialer
            .get_knowledge_entry_view(
                &v1(SPACE, "spec.shared"),
                view_l1(),
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "V23's first document get",
    );
    let second = expect_ok(
        dialer
            .get_knowledge_entry_view(
                &v1(SPACE_TWO, "spec.shared"),
                view_l1(),
                Some(&request_scope(SPACE_TWO, None)),
            )
            .await,
        "V23's second document get",
    );
    assert_eq!(first.entry_id, v1(SPACE, "spec.shared"));
    assert_eq!(second.entry_id, v1(SPACE_TWO, "spec.shared"));
    let first_handles = first.outline.clone().expect("the first outline");
    let second_handles = second.outline.clone().expect("the second outline");
    assert_eq!(first_handles.len(), 3);
    assert_eq!(second_handles.len(), 3);
    assert_ne!(
        serde_json::to_value(&first_handles[0].digest).expect("serializes"),
        serde_json::to_value(&second_handles[0].digest).expect("serializes"),
        "the two documents' bytes differ, so their handles differ"
    );

    for (handle, needle) in [
        (&first_handles[0], "first alpha text"),
        (&second_handles[0], "first other alpha text"),
    ] {
        let request: KnowledgeHydrateRequest = serde_json::from_value(json!({
            "handles": [serde_json::to_value(handle).expect("serializes")],
        }))
        .expect("hydrate request JSON");
        let served = expect_ok(
            dialer.hydrate_knowledge(&request).await,
            "V23's issued handle",
        );
        assert_eq!(served.spans.len(), 1);
        assert!(
            served.spans[0].text.contains(needle),
            "each Mind's own bytes: {:?}",
            served.spans[0].text
        );
    }

    let first_list = expect_ok(
        dialer
            .list_knowledge_entries_view(&request_scope(SPACE, None), view_l1())
            .await,
        "V23's first list",
    );
    let second_list = expect_ok(
        dialer
            .list_knowledge_entries_view(&request_scope(SPACE_TWO, None), view_l1())
            .await,
        "V23's second list",
    );
    let first_ids: Vec<&str> = first_list
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    let second_ids: Vec<&str> = second_list
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    assert!(first_ids.contains(&v1(SPACE, "spec.shared").as_str()));
    assert!(first_ids.contains(&v1(SPACE, CARRIER).as_str()));
    assert!(second_ids.contains(&v1(SPACE_TWO, "spec.shared").as_str()));
    assert!(second_ids.contains(&v1(SPACE_TWO, CARRIER_TWO).as_str()));
}

/// V32 over the signed responder: a 65-byte Mind lists under v1 prefixes, while a 256-byte Mind
/// and a 65-byte local entry answer `ENTRY_ID_UNENCODABLE`; the bare list keeps its own answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v32_signed_responder_long_ids_and_unchanged_bare_list() {
    let long_space = "s".repeat(65);
    let overlong_space = "s".repeat(256);
    let long_collection = format!("mind:{long_space}");
    let overlong_collection = format!("mind:{overlong_space}");
    let long_entry = "l".repeat(65);
    let fixture = Fixture::open().await;
    fixture
        .seed_extra_mind(&long_space, &long_collection, "ke_carrier")
        .await;
    fixture
        .seed_extra_mind(&overlong_space, &overlong_collection, "ke_carrier")
        .await;
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, ?, 1, ?, ?, ?)",
    )
    .bind(COLLECTION)
    .bind(&long_entry)
    .bind(
        json!({
            "schema_version": 1,
            "entry_id": long_entry,
            "entry_type": "note",
            "canonical_name": "a long local id",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "the overlong local id" },
            "extensions": {},
        })
        .to_string(),
    )
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("seed the 65-byte local entry");
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let dialer = &*session.adapter;

    let long_list = expect_ok(
        dialer
            .list_knowledge_entries_view(&request_scope(&long_space, None), view_l0())
            .await,
        "V32's 65-byte Mind list",
    );
    let long_prefix = format!(
        "{}:",
        v1(&long_space, "ke_carrier")
            .rsplit_once(':')
            .expect("two components")
            .0
    );
    assert!(!long_list.is_empty());
    assert!(long_list
        .iter()
        .all(|entry| entry.entry_id.starts_with(&long_prefix)));

    for space in [&overlong_space] {
        let reject = expect_reject(
            dialer
                .list_knowledge_entries_view(&request_scope(space, None), view_l0())
                .await,
            "V32's 256-byte Mind list",
        );
        assert_identity(&reject, "entry_id", "ENTRY_ID_UNENCODABLE");
    }
    let reject = expect_reject(
        dialer
            .list_knowledge_entries_view(&request_scope(SPACE, None), view_l0())
            .await,
        "V32's 65-byte local entry list",
    );
    assert_identity(&reject, "entry_id", "ENTRY_ID_UNENCODABLE");

    let bare = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "V32's unchanged bare list",
    );
    let bare_ids: Vec<&str> = bare.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert!(bare_ids.contains(&long_entry.as_str()));
    assert!(bare_ids.contains(&CARRIER));
    for space in [&long_space, &overlong_space] {
        let bare = expect_reject(
            KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(space, None)).await,
            "V32's long-collection bare list",
        );
        assert_eq!(bare.code, SpokeRejectCode::InternalError);
    }
}

/// V33 over the signed responder: the character carrier, a note and a document list in v1 ASCII
/// order, the sectionless items carry empty outlines, and the bare list still has the note and
/// the carrier only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn v33_signed_responder_list_order_and_carrier_inclusion() {
    let fixture = Fixture::open().await;
    sqlx::query(
        "UPDATE knowledge_entries SET payload = json_set(payload, '$.entry_type', 'character') \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(COLLECTION)
    .bind(CARRIER)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("make the carrier the character carrier");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES (?, 'a-note', 1, ?, ?, ?)",
    )
    .bind(COLLECTION)
    .bind(
        json!({
            "schema_version": 1,
            "entry_id": "a-note",
            "entry_type": "note",
            "canonical_name": "the first note",
            "status": "confirmed",
            "revision": 1,
            "body": { "summary": "a note before the document" },
            "extensions": {},
        })
        .to_string(),
    )
    .bind(NOW)
    .bind(NOW)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("seed the note");
    fixture
        .publish_document(COLLECTION, "b-doc", SHARED_BODY)
        .await;
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(
        &surface,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "spoke-knowledge-view",
        ],
    )
    .await;
    let dialer = &*session.adapter;

    let listed = expect_ok(
        dialer
            .list_knowledge_entries_view(&request_scope(SPACE, None), view_l1())
            .await,
        "V33's standard list",
    );
    let listed_ids: Vec<&str> = listed.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(
        listed_ids,
        vec![
            v1(SPACE, "a-note").as_str(),
            v1(SPACE, "b-doc").as_str(),
            v1(SPACE, CARRIER).as_str(),
        ],
        "sorted by v1 id, ASCII ascending"
    );
    let carrier = listed
        .iter()
        .find(|entry| entry.entry_id == v1(SPACE, CARRIER))
        .expect("the character carrier");
    assert_eq!(carrier.entry_type, "character");
    assert_eq!(
        carrier.outline.as_ref().map(|outline| outline.len()),
        Some(0)
    );
    let note = listed
        .iter()
        .find(|entry| entry.entry_id == v1(SPACE, "a-note"))
        .expect("the note");
    assert_eq!(note.outline.as_ref().map(|outline| outline.len()), Some(0));
    let document = listed
        .iter()
        .find(|entry| entry.entry_id == v1(SPACE, "b-doc"))
        .expect("the document");
    assert_eq!(
        document.outline.as_ref().map(|outline| outline.len()),
        Some(3)
    );

    let bare = expect_ok(
        KnowledgeQueryPort::list_knowledge_entries(dialer, &request_scope(SPACE, None)).await,
        "V33's unchanged bare list",
    );
    let bare_ids: Vec<&str> = bare.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(bare_ids, vec!["a-note", CARRIER]);
}

// ---------------------------------------------------------------------------------------------
// M25 wp1 Task 3 — the retained-row conformance vectors V8-V17 and V34. Each answer is the
// `1a036ae` bytes recorded under `crates/mindcore-runtime/tests/fixtures/m25/conformance/`: the
// answer envelope's `payload` member (a port answer) or its `error` member (a tool refusal); the
// variable envelope members — request id, sequence, session id and signature — are excluded.
// V17's golden is the raw feature-array slice from the signed hello, never a re-serialization.
// The recorder that produced the files is retained under
// `.mstar/sdd/m25-s10-standard-cohort/evidence/retained-row-recorder/`.
// ---------------------------------------------------------------------------------------------

const M25_CONFORMANCE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/m25/conformance"
);
const M25_SHARED: &str = "shared:design";
const M25_P12: &str = "p12";
const M25_SESSION: &str = "1733020800000000000-1";
/// A fixed valid request digest: V13 carries both `request_id` and `digest`.
const M25_RECEIPT_DIGEST: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

const M25_PRIMARY_BODY: &str = "---\ncanonical_path: docs/spec.brief.md\nsummary: the primary brief\n---\n\n# spec.brief\n\n## rule {#rule kind=policy}\n\nkeep primary days.\n\n## notes\n\nprimary bytes.\n";
const M25_SHARED_BODY: &str = "---\ncanonical_path: docs/spec.brief.md\nsummary: the shared brief\n---\n\n# spec.brief\n\n## rule {#rule kind=policy}\n\nkeep shared days.\n\n## notes\n\nshared bytes.\n";
const M25_GATE_BODY: &str = "---\ncanonical_path: docs/spec.delete\nsummary: the delete brief\n---\n\n# spec.delete\n\n## rule {#rule kind=policy}\n\nkeep delete days.\n\n## notes {#notes kind=note}\n\ndelete bytes.\n";
const M25_FENCE_D_ONE: &str = "---\ncanonical_path: docs/spec.d\nsummary: fence d one\n---\n\n# spec.d\n\n## rule {#rule kind=policy}\n\nkeep d one.\n";
const M25_FENCE_D_TWO: &str = "---\ncanonical_path: docs/spec.d\nsummary: fence d two\n---\n\n# spec.d\n\n## rule {#rule kind=policy}\n\nkeep d two.\n";
const M25_FENCE_E_ONE: &str = "---\ncanonical_path: docs/spec.e\nsummary: fence e one\n---\n\n# spec.e\n\n## rule {#rule kind=policy}\n\nkeep e one.\n";
const M25_FENCE_E_TWO: &str = "---\ncanonical_path: docs/spec.e\nsummary: fence e two\n---\n\n# spec.e\n\n## rule {#rule kind=policy}\n\nkeep e two.\n";

/// The knowledge face's two family flags plus every tool the retained rows name.
const M25_RETAINED_CAPABILITIES: [&str; 9] = [
    "spoke-knowledge",
    "spoke-knowledge-scoped",
    "tools.mindcore.read_container_view",
    "tools.mindcore.knowledge_write_receipt",
    "tools.mindcore.delete_knowledge_document",
    "tools.mindcore.knowledge_publish_batch",
    "tools.mindcore.knowledge_batch_identity",
    "tools.mindcore.knowledge_history_get",
    "tools.mindcore.assemble_mind_frame",
];

/// An answer envelope as the two members a vector's bytes are taken from.
#[derive(serde::Deserialize)]
struct M25AnswerBody<'a> {
    #[serde(borrow)]
    payload: Option<&'a serde_json::value::RawValue>,
    #[serde(borrow)]
    error: Option<&'a serde_json::value::RawValue>,
}

/// The one answer the session just received, as its exact body bytes.
fn m25_take_answer(session: &Session, context: &str) -> Vec<u8> {
    let frames = session.wire.drain();
    let [frame] = frames.as_slice() else {
        panic!(
            "{context}: one answer frame, got {}: {frames:?}",
            frames.len()
        );
    };
    let envelope: M25AnswerBody<'_> = serde_json::from_str(frame).unwrap_or_else(|error| {
        panic!("{context}: the answer envelope is JSON ({error}): {frame}")
    });
    envelope
        .payload
        .or(envelope.error)
        .unwrap_or_else(|| panic!("{context}: the answer carries a payload or an error: {frame}"))
        .get()
        .as_bytes()
        .to_vec()
}

/// The signed hello frame carrying the carrier features, as received.
fn m25_hello_frame(session: &Session) -> Vec<u8> {
    session
        .wire
        .drain()
        .into_iter()
        .find(|frame| frame.contains("\"features\":"))
        .map(String::into_bytes)
        .expect("the handshake delivered a hello manifest")
}

/// The exact `host.extensions.mindcore.features` array bytes inside the hello frame, copied from
/// the wire without parsing or re-serializing them. The path is located member by member; the
/// extracted slice is then proved equal to the manifest path's array as a parsed value, while the
/// golden stays the raw bytes.
fn m25_raw_features(frame: &[u8]) -> Vec<u8> {
    fn member(frame: &[u8], key: &[u8], from: usize) -> usize {
        frame[from..]
            .windows(key.len())
            .position(|window| window == key)
            .map(|offset| from + offset)
            .unwrap_or_else(|| panic!("the hello has no {} member", String::from_utf8_lossy(key)))
    }
    let host = member(frame, b"\"host\":", 0);
    let extensions = member(frame, b"\"extensions\":", host);
    let mindcore = member(frame, b"\"mindcore\":", extensions);
    let features = member(frame, b"\"features\":", mindcore);
    let start = features + b"\"features\":".len();
    let mut index = start;
    while matches!(frame.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    assert_eq!(
        frame.get(index),
        Some(&b'['),
        "the features member is an array"
    );
    let begin = index;
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    while index < frame.len() {
        let byte = frame[index];
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
        } else {
            match byte {
                b'"' => in_string = true,
                b'[' | b'{' => depth += 1,
                b']' | b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        let slice = frame[begin..=index].to_vec();
                        let manifest: Value =
                            serde_json::from_slice(frame).expect("the hello manifest is JSON");
                        let expected = manifest
                            .pointer("/host/extensions/mindcore/features")
                            .expect("the manifest declares the carrier features");
                        let raw: Value =
                            serde_json::from_slice(&slice).expect("the feature slice is JSON");
                        assert_eq!(
                            &raw, expected,
                            "the raw feature slice is the manifest path's array"
                        );
                        return slice;
                    }
                }
                _ => {}
            }
        }
        index += 1;
    }
    panic!("the features array closes");
}

/// One retained fixture's bytes, by name.
fn m25_golden(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new(M25_CONFORMANCE).join(name))
        .unwrap_or_else(|error| panic!("read the {name} fixture: {error}"))
}

/// One answer must equal the retained `1a036ae` fixture byte for byte.
fn m25_assert_golden(name: &str, answer: &[u8], context: &str) {
    let expected = m25_golden(name);
    assert!(
        answer == expected,
        "{context} moved off the 1a036ae bytes\n  recorded: {}\n  fixture:   {}",
        String::from_utf8_lossy(answer),
        String::from_utf8_lossy(&expected)
    );
}

/// p12 is admitted to the second Mind alone; it holds no grant on the owner Mind.
fn m25_p12_admission() -> MemoryAdmission {
    let peer = dialer_peer_id();
    Arc::new(move |peered: &str| match peered == peer {
        true => spoke_ok(principal_for(M25_P12)),
        false => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peered} holds no workflow admission"),
            None,
        ),
    })
}

/// A second Mind's surface whose dialer is `p12`, admitted to that Mind only.
async fn m25_p12_surface(serve: &MindcoreServe) -> MindcoreSurface {
    let mut serve_faces = faces(
        hello("runtime", &KNOWLEDGE_CAPABILITIES),
        None,
        MindProviders::default(),
    );
    serve_faces.knowledge = true;
    serve_faces.principals = m25_p12_admission();
    let mut tenants = std::collections::BTreeMap::new();
    tenants.insert(M25_P12.to_owned(), TENANT.to_owned());
    serve_faces.principal_tenants = Arc::new(tenants);
    surface(serve, serve_faces).await
}

/// The end (exclusive) of the JSON value starting at `start`.
fn m25_value_end(frame: &[u8], start: usize) -> usize {
    let mut index = start;
    while matches!(frame.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    match frame.get(index) {
        Some(b'"') => {
            index += 1;
            let mut escaped = false;
            while let Some(byte) = frame.get(index) {
                if escaped {
                    escaped = false;
                } else if *byte == b'\\' {
                    escaped = true;
                } else if *byte == b'"' {
                    return index + 1;
                }
                index += 1;
            }
            panic!("the string closes");
        }
        Some(b'{') | Some(b'[') => {
            let mut depth = 0i32;
            let mut in_string = false;
            let mut escaped = false;
            while let Some(byte) = frame.get(index) {
                if in_string {
                    if escaped {
                        escaped = false;
                    } else if *byte == b'\\' {
                        escaped = true;
                    } else if *byte == b'"' {
                        in_string = false;
                    }
                } else {
                    match *byte {
                        b'"' => in_string = true,
                        b'{' | b'[' => depth += 1,
                        b'}' | b']' => {
                            depth -= 1;
                            if depth == 0 {
                                return index + 1;
                            }
                        }
                        _ => {}
                    }
                }
                index += 1;
            }
            panic!("the value closes");
        }
        _ => {
            while let Some(byte) = frame.get(index) {
                if matches!(*byte, b',' | b'}' | b']' | b' ' | b'\t') {
                    break;
                }
                index += 1;
            }
            index
        }
    }
}

/// The key start and value start of one top-level member of the object at `object_start`.
fn m25_member(frame: &[u8], object_start: usize, key: &str) -> Option<(usize, usize)> {
    let mut index = object_start;
    while matches!(frame.get(index), Some(b' ' | b'\t')) {
        index += 1;
    }
    assert_eq!(
        frame.get(index),
        Some(&b'{'),
        "the member owner is an object"
    );
    index += 1;
    loop {
        while matches!(frame.get(index), Some(b' ' | b'\t')) {
            index += 1;
        }
        if frame.get(index) == Some(&b'}') {
            return None;
        }
        assert_eq!(frame.get(index), Some(&b'"'), "the member name is a string");
        let key_start = index;
        let key_end = m25_value_end(frame, key_start);
        index = key_end;
        while matches!(frame.get(index), Some(b' ' | b'\t')) {
            index += 1;
        }
        assert_eq!(frame.get(index), Some(&b':'), "the member has a value");
        index += 1;
        while matches!(frame.get(index), Some(b' ' | b'\t')) {
            index += 1;
        }
        let value_start = index;
        if &frame[key_start + 1..key_end - 1] == key.as_bytes() {
            return Some((key_start, value_start));
        }
        index = m25_value_end(frame, value_start);
        while matches!(frame.get(index), Some(b' ' | b'\t')) {
            index += 1;
        }
        match frame.get(index) {
            Some(b',') => index += 1,
            Some(b'}') => return None,
            other => panic!("unexpected member separator {other:?}"),
        }
    }
}

/// Remove exactly `extensions.mindcore.write_receipt.outcomes[*].commit` members from an answer
/// body. The path is walked member by member; no other `commit` spelling is touched and every
/// other byte stays as received.
fn m25_strip_receipt_commits(mut body: Vec<u8>) -> Vec<u8> {
    let Some((_, extensions)) = m25_member(&body, 0, "extensions") else {
        return body;
    };
    let Some((_, mindcore)) = m25_member(&body, extensions, "mindcore") else {
        return body;
    };
    let Some((_, write_receipt)) = m25_member(&body, mindcore, "write_receipt") else {
        return body;
    };
    let Some((_, outcomes)) = m25_member(&body, write_receipt, "outcomes") else {
        return body;
    };
    let array_end = m25_value_end(&body, outcomes);
    let mut ranges = Vec::new();
    let mut element = outcomes + 1;
    while element < array_end {
        while matches!(body.get(element), Some(b' ' | b'\t')) {
            element += 1;
        }
        if body.get(element) == Some(&b']') {
            break;
        }
        if let Some((key_start, value_start)) = m25_member(&body, element, "commit") {
            let value_end = m25_value_end(&body, value_start);
            let mut end = value_end;
            if body.get(end) == Some(&b',') {
                end += 1;
            } else if key_start > 0 && body[key_start - 1] == b',' {
                ranges.push((key_start - 1, end));
                element = m25_value_end(&body, element);
                while matches!(body.get(element), Some(b' ' | b'\t')) {
                    element += 1;
                }
                if body.get(element) == Some(&b',') {
                    element += 1;
                }
                continue;
            }
            ranges.push((key_start, end));
        }
        element = m25_value_end(&body, element);
        while matches!(body.get(element), Some(b' ' | b'\t')) {
            element += 1;
        }
        if body.get(element) == Some(&b',') {
            element += 1;
        }
    }
    for (start, end) in ranges.into_iter().rev() {
        body.drain(start..end);
    }
    body
}

/// One document write through the served gate: the claim the delete and fence vectors move.
fn m25_gate_document(entry_id: &str, request_id: &str, bytes: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "spec",
        "canonical_name": format!("docs/{entry_id}.md"),
        "status": "confirmed",
        "body": {},
        "extensions": { "mindcore": { "request_id": request_id, "document": bytes } },
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": { "mindcore": {} },
        },
    }))
    .expect("the document entry matches the schema")
}

/// M25 wp1 Task 3: the retained-row answers stay on their `1a036ae` bytes. V8/V9 prove the
/// container view and its layer refusal (SPG 53), V10 the collection-qualified document (SPG
/// 54/57), V11/V12 the admitted read set (SPG 55), V13 the digest-bearing receipt lookup (SPG 59),
/// V14 the negotiated delete and its idempotent replay (SPG 60), V15 the qualified history
/// receiver (SPG 61), V16 the frame carrier's host_ext audit (SPG 62), V17 the feature manifest
/// (SPG 63) and V34 the per-document version fence (SPG 58).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_retained_rows_keep_their_frozen_1a036ae_bytes() {
    let fixture = Fixture::open().await;
    fixture.seed_second_mind().await;
    fixture
        .grant_in_second("grt_p12", M25_P12, &["knowledge_read"])
        .await;
    fixture
        .publish_document(COLLECTION, "spec.brief", M25_PRIMARY_BODY)
        .await;
    fixture
        .publish_document(M25_SHARED, "spec.brief", M25_SHARED_BODY)
        .await;
    sqlx::query("INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)")
        .bind(M25_SHARED)
        .bind(SPACE)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("seed the shared read row");
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &M25_RETAINED_CAPABILITIES).await;

    // V17: the composed knowledge face's signed hello. The ten feature strings are the `1a036ae`
    // bytes, taken as the raw array slice; only the standard view capability is new, and
    // `spoke-baseline` never is.
    let hello = m25_hello_frame(&session);
    session.wire.drain_sent();
    m25_assert_golden(
        "v17-manifest-features.json",
        &m25_raw_features(&hello),
        "V17's feature manifest",
    );
    let manifest: Value = serde_json::from_slice(&hello).expect("the hello manifest is JSON");
    let capabilities: Vec<&str> = manifest
        .pointer("/host/capabilities")
        .and_then(Value::as_array)
        .expect("the manifest lists its capabilities")
        .iter()
        .map(|capability| capability.as_str().expect("a capability is a string"))
        .collect();
    for required in [
        "spoke-knowledge",
        "spoke-knowledge-scoped",
        "spoke-knowledge-view",
    ] {
        assert!(
            capabilities.contains(&required),
            "V17: the composed face advertises {required}: {capabilities:?}"
        );
    }
    assert!(
        !capabilities.contains(&"spoke-baseline"),
        "V17: M25 never advertises spoke-baseline: {capabilities:?}"
    );

    // V8: the retained container view.
    expect_ok(
        session
            .adapter
            .invoke_tool(
                READ_CONTAINER_VIEW,
                json!({ "scope_id": SPACE, "path": "docs", "layers": ["l0", "l1"] }),
            )
            .await,
        "V8's container view",
    );
    m25_assert_golden(
        "v8-container-view.json",
        &m25_take_answer(&session, "V8"),
        "V8's container view",
    );

    // V9: an l2 container selection is refused with no page.
    expect_reject(
        session
            .adapter
            .invoke_tool(
                READ_CONTAINER_VIEW,
                json!({ "scope_id": SPACE, "path": "docs", "layers": ["l2"] }),
            )
            .await,
        "V9's l2 container selection",
    );
    m25_assert_golden(
        "v9-container-l2.json",
        &m25_take_answer(&session, "V9"),
        "V9's l2 container selection",
    );

    // V10: the same id in the shared collection answers that collection's copy.
    let qualified = request_scope(
        SPACE,
        Some(
            json!({ "mindcore": { "document_ref": { "collection": M25_SHARED, "entry_id": "spec.brief" } } }),
        ),
    );
    let qualified_entry = expect_ok(
        session
            .adapter
            .get_knowledge_entry_in_scope("spec.brief", Some(&qualified))
            .await,
        "V10's collection-qualified get",
    );
    assert_eq!(
        qualified_entry.body.summary.as_deref(),
        Some("the shared brief"),
        "V10 answers the shared collection's copy"
    );
    m25_assert_golden(
        "v10-qualified-get.json",
        &m25_take_answer(&session, "V10"),
        "V10's qualified get",
    );

    // V12: p12, admitted to the second Mind N alone, sends the list selector and then the
    // qualified get. The owner session is not reused: its Mind already holds shared:design.
    let p12_surface = m25_p12_surface(&serve).await;
    let p12 = connect(&p12_surface, &KNOWLEDGE_CAPABILITIES).await;
    p12.wire.drain();
    p12.wire.drain_sent();
    let selector = request_scope(
        SPACE_TWO,
        Some(json!({
            "mindcore": {
                "view_levels": ["l0", "l1"],
                "document_ref": { "collection": M25_SHARED, "entry_id": "spec.brief" },
            }
        })),
    );
    let list = KnowledgeQueryPort::list_knowledge_entries(&*p12.adapter, &selector).await;
    let list_body = m25_take_answer(&p12, "V12a");
    let list_reject = expect_reject(list, "V12's list selector");
    assert_eq!(list_reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        list_reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason")),
        Some(&json!("MEMBER_UNSUPPORTED")),
        "V12a: a list carries no collection selector"
    );
    m25_assert_golden("v12-list-selector.json", &list_body, "V12's list selector");

    let get = p12
        .adapter
        .get_knowledge_entry_in_scope(
            "spec.brief",
            Some(&request_scope(
                SPACE_TWO,
                Some(json!({ "mindcore": { "document_ref": { "collection": M25_SHARED, "entry_id": "spec.brief" } } })),
            )),
        )
        .await;
    let get_body = m25_take_answer(&p12, "V12b");
    let get_reject = expect_reject(get, "V12's unadmitted collection");
    assert_eq!(get_reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
    assert!(
        get_reject.details.is_none(),
        "V12b: an unadmitted collection answers absent with no details"
    );
    m25_assert_golden(
        "v12-unadmitted-collection.json",
        &get_body,
        "V12's unadmitted collection",
    );
    drop(p12);
    drop(p12_surface);

    // V13: a request id this caller never wrote, carrying its digest; the unknown answer echoes
    // the digest and carries no receipt body.
    expect_ok(
        session
            .adapter
            .invoke_tool(
                mindcore_runtime::tools::KNOWLEDGE_WRITE_RECEIPT,
                json!({
                    "scope_id": SPACE,
                    "request_id": "req-m25-v13",
                    "digest": M25_RECEIPT_DIGEST,
                }),
            )
            .await,
        "V13's digest-bearing receipt lookup",
    );
    m25_assert_golden(
        "v13-receipt-unknown.json",
        &m25_take_answer(&session, "V13"),
        "V13's receipt lookup",
    );

    // V15: a missing revision refuses through the qualified history receiver.
    expect_reject(
        session
            .adapter
            .invoke_tool(
                mindcore_runtime::tools::KNOWLEDGE_HISTORY_GET,
                json!({
                    "scope_id": SPACE,
                    "document_ref": { "collection": M25_SHARED, "entry_id": "spec.brief" },
                    "revision": 999,
                }),
            )
            .await,
        "V15's missing revision",
    );
    m25_assert_golden(
        "v15-history-missing.json",
        &m25_take_answer(&session, "V15"),
        "V15's missing revision",
    );

    // V16: a decision-bearing host_ext key is refused by name, with no frame.
    expect_reject(
        session
            .adapter
            .invoke_tool(
                mindcore_runtime::tools::ASSEMBLE_MIND_FRAME,
                json!({
                    "mind_id": SPACE,
                    "memory": {
                        "space_id": SPACE,
                        "subject_id": SUBJECT,
                        "selection": { "mode": "subject_all" },
                        "budget": { "max_items": 10 },
                    },
                    "counterparty_id": "other",
                    "scene_ctx": "scene",
                    "collection": COLLECTION,
                    "retrieval": { "text": "visible frame", "k": 10, "per_document_cap": 10 },
                    "budget": 1000,
                    "now": NOW,
                    "host_ext": { "scene": "x" },
                }),
            )
            .await,
        "V16's decision-bearing host_ext",
    );
    m25_assert_golden(
        "v16-host-ext.json",
        &m25_take_answer(&session, "V16"),
        "V16's decision-bearing host_ext",
    );
    drop(session);

    // V11: a peer admitted to nothing lists the same Mind and gets the fixed admission refusal.
    let surface = knowledge_surface(&serve, two_principal_admission()).await;
    let stranger = connect_as(&surface, &PEER_TWO_SEED, &KNOWLEDGE_CAPABILITIES).await;
    stranger.wire.drain();
    stranger.wire.drain_sent();
    expect_reject(
        KnowledgeQueryPort::list_knowledge_entries(
            &*stranger.adapter,
            &request_scope(
                SPACE,
                Some(json!({ "mindcore": { "view_levels": ["l0", "l1"] } })),
            ),
        )
        .await,
        "V11's unadmitted list",
    );
    m25_assert_golden(
        "v11-unadmitted-list.json",
        &m25_take_answer(&stranger, "V11"),
        "V11's unadmitted list",
    );
    drop(stranger);
    drop(serve);
    drop(_dir);

    // V14: a gate-published document is deleted, then the same request replays the tombstone.
    let fixture = Fixture::open().await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.store.connection()).await,
        "activate the tenant",
    );
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &M25_RETAINED_CAPABILITIES).await;
    session.wire.drain();
    session.wire.drain_sent();
    expect_ok(
        session
            .adapter
            .put_knowledge_entry_in_scope(
                m25_gate_document("spec.delete", "req-m25-doc-delete", M25_GATE_BODY),
                None,
                Some(&request_scope(SPACE, None)),
            )
            .await,
        "the delete fixture's document",
    );
    m25_take_answer(&session, "V14 setup");

    for (fixture_name, context) in [
        ("v14-delete.json", "V14's delete"),
        ("v14-delete-replay.json", "V14's idempotent replay"),
    ] {
        expect_ok(
            session
                .adapter
                .invoke_tool(
                    mindcore_runtime::tools::DELETE_KNOWLEDGE_DOCUMENT,
                    json!({
                        "scope_id": SPACE,
                        "document_ref": { "collection": COLLECTION, "entry_id": "spec.delete" },
                        "request_id": "req-m25-v14",
                    }),
                )
                .await,
            context,
        );
        m25_assert_golden(fixture_name, &m25_take_answer(&session, context), context);
    }
    drop(session);
    drop(serve);
    drop(_dir);

    // V34: the per-document version fence on the signed wire. D and E stand at version 1; the
    // first put moves D to 2, the repeated put under a fresh request id is the responder's own
    // STORED_REVISION_STALE, and E's own put still moves to 2. The three answers are the raw
    // answer-envelope bodies; only the receipt's volatile outcome commit id is stripped, by the
    // exact `extensions.mindcore.write_receipt.outcomes[*].commit` path.
    let fixture = Fixture::open().await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.store.connection()).await,
        "activate the tenant",
    );
    let (_dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &M25_RETAINED_CAPABILITIES).await;
    session.wire.drain();
    session.wire.drain_sent();
    for (entry_id, request_id, body) in [
        ("spec.d", "req-m25-doc-d", M25_FENCE_D_ONE),
        ("spec.e", "req-m25-doc-e", M25_FENCE_E_ONE),
    ] {
        expect_ok(
            session
                .adapter
                .put_knowledge_entry_in_scope(
                    m25_gate_document(entry_id, request_id, body),
                    None,
                    Some(&request_scope(SPACE, None)),
                )
                .await,
            "the fence fixture's version-one document",
        );
        m25_take_answer(&session, "V34 setup");
        session.wire.drain_sent();
    }

    let fence_write = session
        .adapter
        .put_knowledge_entry_in_scope(
            m25_gate_document("spec.d", "req-m25-v34-write", M25_FENCE_D_TWO),
            Some(1),
            Some(&request_scope(SPACE, None)),
        )
        .await;
    let write_body = m25_strip_receipt_commits(m25_take_answer(&session, "V34 write"));
    let write_value: Value =
        serde_json::from_slice(&write_body).expect("V34's write answer is JSON");
    assert_eq!(
        write_value["revision"],
        json!(2),
        "V34: D moves to version 2"
    );
    assert_eq!(
        write_value.pointer("/extensions/mindcore/write_receipt/state"),
        Some(&json!("committed")),
        "V34: the write receipt is committed"
    );
    expect_ok(fence_write, "V34's wire write");
    m25_assert_golden("v34-fence-write.json", &write_body, "V34's fence write");

    let fence_stale = session
        .adapter
        .put_knowledge_entry_in_scope(
            m25_gate_document("spec.d", "req-m25-v34-stale", M25_FENCE_D_TWO),
            Some(1),
            Some(&request_scope(SPACE, None)),
        )
        .await;
    let stale_body = m25_strip_receipt_commits(m25_take_answer(&session, "V34 stale"));
    let stale_reject = expect_reject(fence_stale, "V34's stale wire put");
    assert_eq!(stale_reject.code, SpokeRejectCode::StoredRevisionStale);
    assert_eq!(
        stale_reject.message,
        "Store revision 2 does not match expected base 1"
    );
    let details = stale_reject
        .details
        .as_ref()
        .expect("V34: the stale refusal names the revisions");
    assert_eq!(details.get("entry_id"), Some(&json!("spec.d")));
    assert_eq!(details.get("expectedBaseRevision"), Some(&json!(1)));
    assert_eq!(details.get("storeRevision"), Some(&json!(2)));
    assert!(
        !stale_body
            .windows(b"write_receipt".len())
            .any(|window| window == b"write_receipt"),
        "V34: a stale refusal carries no write receipt"
    );
    m25_assert_golden("v34-fence-stale.json", &stale_body, "V34's stale fence");

    // Post-stale state proof, not a golden: the refusal wrote nothing. D is still at revision 2
    // and its history has no third version.
    let after_stale = expect_ok(
        session
            .adapter
            .get_knowledge_entry_in_scope("spec.d", Some(&request_scope(SPACE, None)))
            .await,
        "V34's post-stale read of D",
    );
    assert_eq!(
        after_stale.revision,
        Some(2),
        "V34: D stays at revision 2 after the stale refusal"
    );
    m25_take_answer(&session, "V34 post-stale get");
    let third = expect_reject(
        session
            .adapter
            .invoke_tool(
                mindcore_runtime::tools::KNOWLEDGE_HISTORY_GET,
                json!({
                    "scope_id": SPACE,
                    "document_ref": { "collection": COLLECTION, "entry_id": "spec.d" },
                    "revision": 3,
                }),
            )
            .await,
        "V34's third-version history read",
    );
    assert_eq!(
        third.code,
        SpokeRejectCode::NotFound,
        "V34: no third version of spec.d exists"
    );
    m25_take_answer(&session, "V34 post-stale history");

    let fence_sibling = session
        .adapter
        .put_knowledge_entry_in_scope(
            m25_gate_document("spec.e", "req-m25-v34-sibling", M25_FENCE_E_TWO),
            Some(1),
            Some(&request_scope(SPACE, None)),
        )
        .await;
    let sibling_body = m25_strip_receipt_commits(m25_take_answer(&session, "V34 sibling"));
    let sibling_value: Value =
        serde_json::from_slice(&sibling_body).expect("V34's sibling answer is JSON");
    assert_eq!(
        sibling_value["revision"],
        json!(2),
        "V34: E moves to version 2; D's write did not move E's fence"
    );
    expect_ok(fence_sibling, "V34's wire sibling write");
    m25_assert_golden(
        "v34-fence-sibling.json",
        &sibling_body,
        "V34's sibling write",
    );
}

/// Supplemental unit invariant: V34's golden is the signed wire answer, which is the responder's
/// pre-read `STORED_REVISION_STALE` on the repeated put. This test keeps the write gate's own
/// `REVISION_CONFLICT` covered directly, without making it a conformance golden.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_write_gate_names_both_versions_of_the_document_fence() {
    let fixture = Fixture::open().await;
    expect_ok(
        mindcore_sqlite::entry::activate(&fixture.store.connection()).await,
        "activate the tenant",
    );
    let repos = Arc::new(TenantRepos::new(Arc::clone(&fixture.tenants)));
    let routed = Arc::new(mindcore_sqlite::RoutedKnowledgeStore::new(Arc::clone(
        &fixture.tenants,
    )));
    let split = mindcore_runtime::spoke::entry::split::SplitKnowledgePort::new(
        Arc::clone(&fixture.tenants),
        routed,
        Arc::clone(&repos),
    );
    let mut scope = request_scope(SPACE, None);
    mindcore_sqlite::bind_caller(&mut scope, PRINCIPAL, TENANT, M25_SESSION);
    let put = |entry: KnowledgeEntry, base: Option<u64>| {
        <mindcore_runtime::spoke::entry::split::SplitKnowledgePort as spoke_operations::ScopedKnowledgePort>::put_scoped_knowledge_entry(
            &split,
            &scope,
            entry,
            base,
        )
    };
    for (entry_id, request_id, body) in [
        ("spec.d", "req-m25-doc-d", M25_FENCE_D_ONE),
        ("spec.e", "req-m25-doc-e", M25_FENCE_E_ONE),
    ] {
        expect_ok(
            put(m25_gate_document(entry_id, request_id, body), None).await,
            "the fence fixture's version-one document",
        );
    }

    let written = expect_ok(
        put(
            m25_gate_document("spec.d", "req-m25-gate-write", M25_FENCE_D_TWO),
            Some(1),
        )
        .await,
        "the gate's version-two write",
    );
    assert_eq!(written.revision, Some(2));
    let stale = expect_reject(
        put(
            m25_gate_document("spec.d", "req-m25-gate-stale", M25_FENCE_D_TWO),
            Some(1),
        )
        .await,
        "the gate's stale fence",
    );
    assert_eq!(stale.code, SpokeRejectCode::RevisionConflict);
    assert_eq!(stale.message, "wren/spec.d is at version 2, not 1");
    let details = stale
        .details
        .as_ref()
        .expect("the gate's fence names both versions");
    assert_eq!(details.get("document"), Some(&json!("wren/spec.d")));
    assert_eq!(details.get("declared_version"), Some(&json!(1)));
    assert_eq!(details.get("current_version"), Some(&json!(2)));
    let sibling = expect_ok(
        put(
            m25_gate_document("spec.e", "req-m25-gate-sibling", M25_FENCE_E_TWO),
            Some(1),
        )
        .await,
        "the sibling's version-two write",
    );
    assert_eq!(sibling.revision, Some(2));
}

// ---------------------------------------------------------------------------------------------
// M25 QC fix T4 — the standard view and hydration vectors over the signed responder.
//
// The Mind is created through the production registry path, so its carrier keeps the
// `character` entry type the standard view serves. Every expected answer is an independent
// fixture under `crates/mindcore-runtime/tests/fixtures/m25/conformance/`, taken from this
// responder's own `payload` bytes: no test builds the expected bytes by serializing a typed
// value it also asserts on.
// ---------------------------------------------------------------------------------------------

const STANDARD_MIND: &str = "spc_standard";
const STANDARD_DOC: &str = "spec.standard";
const STANDARD_BODY: &str = "---\ncanonical_path: docs/standard.md\nsummary: the standard brief\n---\n\n# Standard\n\n## alpha {#alpha kind=policy}\n\nfirst alpha text\n\n## beta {#beta kind=policy}\n\nsecond beta text\n\n## gamma {#gamma kind=policy}\n\nthird gamma text\n";

/// The knowledge face's two flags plus the standard view: a standard request declares the view.
const STANDARD_CAPABILITIES: [&str; 3] = [
    "spoke-knowledge",
    "spoke-knowledge-scoped",
    "spoke-knowledge-view",
];

/// One signed standard session over a production-created Mind whose carrier keeps `character`.
struct StandardSession {
    session: Session,
    /// The served surface's engine: it outlives the session it composed.
    _serve: MindcoreServe,
    _dir: TempDir,
}

async fn standard_session() -> StandardSession {
    let fixture = Fixture::open().await;
    let mind = fixture.create_standard_mind(STANDARD_MIND).await;
    fixture
        .publish_document(&knowledge_collection_of(&mind), STANDARD_DOC, STANDARD_BODY)
        .await;
    let (dir, serve) = fixture.serve();
    let surface = knowledge_surface(&serve, principal_admission()).await;
    let session = connect(&surface, &STANDARD_CAPABILITIES).await;
    // The handshake's own frames precede the answer; every fixture is the answer alone.
    session.wire.drain();
    session.wire.drain_sent();
    StandardSession {
        session,
        _serve: serve,
        _dir: dir,
    }
}

fn standard_view(layers: &[&str]) -> KnowledgeViewRequest {
    serde_json::from_value(json!({ "layers": layers })).expect("view JSON matches the schema")
}

fn standard_scope() -> Scope {
    request_scope(STANDARD_MIND, None)
}

fn standard_ids(entries: &[KnowledgeViewEntry]) -> Vec<&str> {
    entries
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect()
}

fn standard_item<'a>(entries: &'a [KnowledgeViewEntry], entry_id: &str) -> &'a KnowledgeViewEntry {
    entries
        .iter()
        .find(|entry| entry.entry_id == entry_id)
        .unwrap_or_else(|| panic!("the standard item {entry_id}"))
}

fn hydrate_request(handles: Vec<HydrationHandle>) -> KnowledgeHydrateRequest {
    serde_json::from_value(json!({ "handles": handles })).expect("hydrate request JSON")
}

/// The document's sections as the compiler reads them: id and exact UTF-8 span text.
fn compiled_sections(body: &str) -> Vec<(String, String)> {
    let compilation = CanonicalCompiler
        .compile(body.as_bytes())
        .expect("the fixture document compiles");
    compilation
        .sections
        .iter()
        .map(|section| {
            (
                section.id.clone(),
                String::from_utf8(body.as_bytes()[section.span.clone()].to_vec())
                    .expect("the fixture sections are UTF-8"),
            )
        })
        .collect()
}

/// The sha256 hex the standard handle's digest carries: the exact section-byte hash.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The issued handles of the standard document, in outline order.
fn document_handles(entries: &[KnowledgeViewEntry]) -> Vec<HydrationHandle> {
    standard_item(entries, &v1(STANDARD_MIND, STANDARD_DOC))
        .outline
        .clone()
        .expect("the document outline")
}

/// V1: the signed l0 list is the carrier and one document card under v1 ids, ASCII ordered, with
/// no outline; its payload equals the committed fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_l0_list_matches_the_standard_golden() {
    let standard = standard_session().await;
    let entries = expect_ok(
        standard
            .session
            .adapter
            .list_knowledge_entries_view(&standard_scope(), standard_view(&["l0"]))
            .await,
        "V1's signed l0 list",
    );
    let payload = take_answer_payload(&standard.session, "V1's l0 list");
    m25_assert_golden("v1-standard-l0-list.json", &payload, "V1's l0 list");

    let carrier = v1(STANDARD_MIND, mindcore_sqlite::minds::CARRIER_ENTRY_ID);
    assert_eq!(
        standard_ids(&entries),
        vec![carrier.as_str(), v1(STANDARD_MIND, STANDARD_DOC).as_str()],
        "V1: the carrier and the document card, sorted by v1 id"
    );
    for entry in &entries {
        assert_eq!(
            entry.layers,
            vec![KnowledgeViewEntryLayersItem::L0],
            "V1: an l0 item"
        );
        assert!(entry.outline.is_none(), "V1: l0 carries no outline");
    }
    assert_eq!(
        standard_item(&entries, &carrier).entry_type,
        "character",
        "V1: the production carrier keeps its entry type"
    );
}

/// V2: the signed l0+l1 list decodes, every handle carries the real section-byte sha256 and the
/// pinned coordinates, and its payload equals the committed fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_l1_list_decodes_and_reencodes_the_standard_golden() {
    let standard = standard_session().await;
    let entries = expect_ok(
        standard
            .session
            .adapter
            .list_knowledge_entries_view(&standard_scope(), standard_view(&["l0", "l1"]))
            .await,
        "V2's signed l0+l1 list",
    );
    let payload = take_answer_payload(&standard.session, "V2's l0+l1 list");
    m25_assert_golden("v2-standard-l1-list.json", &payload, "V2's l0+l1 list");

    let document_id = v1(STANDARD_MIND, STANDARD_DOC);
    let sections = compiled_sections(STANDARD_BODY);
    let document = standard_item(&entries, &document_id);
    assert_eq!(
        document.layers,
        vec![
            KnowledgeViewEntryLayersItem::L0,
            KnowledgeViewEntryLayersItem::L1
        ]
    );
    assert_eq!(document.revision, 1);
    assert_eq!(document.summary.as_deref(), Some("the standard brief"));
    let outline = document.outline.as_ref().expect("V2's outline");
    assert_eq!(outline.len(), sections.len(), "one handle per section");
    for (handle, (section_id, text)) in outline.iter().zip(sections.iter()) {
        assert_eq!(handle.entry_id, document_id);
        assert_eq!(handle.section_id.as_str(), section_id.as_str());
        assert_eq!(handle.revision, 1);
        assert!(!handle.label.as_str().is_empty(), "the navigation text");
        assert_eq!(
            handle.byte_size as usize,
            text.len(),
            "the handle's UTF-8 length"
        );
        let range = handle
            .byte_range
            .as_ref()
            .expect("a standard handle carries its byte range");
        assert_eq!(range.end - range.start, handle.byte_size);
        assert_eq!(
            &STANDARD_BODY.as_bytes()[usize::try_from(range.start).expect("a non-negative start")
                ..usize::try_from(range.end).expect("a non-negative end")],
            text.as_bytes(),
            "the pinned range is the exact section bytes"
        );
        let digest = handle
            .digest
            .as_ref()
            .expect("a standard handle carries a digest");
        assert_eq!(
            serde_json::to_value(digest.algorithm).expect("serializes"),
            json!("sha256")
        );
        assert_eq!(
            digest.value.as_str(),
            sha256_hex(text.as_bytes()),
            "the digest is the real section-byte sha256"
        );
    }
    let carrier = standard_item(
        &entries,
        &v1(STANDARD_MIND, mindcore_sqlite::minds::CARRIER_ENTRY_ID),
    );
    assert_eq!(
        carrier.outline.as_ref().map(Vec::len),
        Some(0),
        "an entry with no sections carries an explicit empty outline"
    );
}

/// V3: the signed standard get equals the l1 list's item for the same document, and its payload
/// equals the committed fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_document_get_matches_the_l1_list_item() {
    let standard = standard_session().await;
    let entries = expect_ok(
        standard
            .session
            .adapter
            .list_knowledge_entries_view(&standard_scope(), standard_view(&["l0", "l1"]))
            .await,
        "V3's list",
    );
    take_answer_payload(&standard.session, "V3's list");

    let document_id = v1(STANDARD_MIND, STANDARD_DOC);
    let get = expect_ok(
        standard
            .session
            .adapter
            .get_knowledge_entry_view(
                &document_id,
                standard_view(&["l1"]),
                Some(&standard_scope()),
            )
            .await,
        "V3's signed get",
    );
    let payload = take_answer_payload(&standard.session, "V3's document get");
    m25_assert_golden(
        "v3-standard-document-get.json",
        &payload,
        "V3's document get",
    );
    assert_eq!(get.entry_id, document_id);
    assert_eq!(
        serde_json::to_value(&get).expect("serializes"),
        serde_json::to_value(standard_item(&entries, &document_id)).expect("serializes"),
        "V3: the get equals the list's item"
    );
}

/// V4: hydration echoes every issued handle member and the exact pinned section text; its payload
/// equals the committed fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_hydrate_echoes_the_issued_handle_and_text() {
    let standard = standard_session().await;
    let entries = expect_ok(
        standard
            .session
            .adapter
            .list_knowledge_entries_view(&standard_scope(), standard_view(&["l0", "l1"]))
            .await,
        "V4's issued list",
    );
    take_answer_payload(&standard.session, "V4's issued list");

    let handle = document_handles(&entries)[1].clone();
    let response = expect_ok(
        standard
            .session
            .adapter
            .hydrate_knowledge(&hydrate_request(vec![handle.clone()]))
            .await,
        "V4's hydrate",
    );
    let payload = take_answer_payload(&standard.session, "V4's hydrate");
    m25_assert_golden("v4-standard-hydrate.json", &payload, "V4's hydrate");

    assert_eq!(response.spans.len(), 1);
    assert_eq!(
        serde_json::to_value(&response.spans[0].handle).expect("serializes"),
        serde_json::to_value(&handle).expect("serializes"),
        "V4: every handle member is echoed"
    );
    assert_eq!(
        response.spans[0].text,
        compiled_sections(STANDARD_BODY)[1].1,
        "V4: the exact pinned section text"
    );
}

/// V5: a canonical v1 id the session never issued succeeds with `spans: []`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_unissued_v1_handle_answers_empty_spans() {
    let standard = standard_session().await;
    let entries = expect_ok(
        standard
            .session
            .adapter
            .list_knowledge_entries_view(&standard_scope(), standard_view(&["l0", "l1"]))
            .await,
        "V5's issued list",
    );
    take_answer_payload(&standard.session, "V5's issued list");

    let mut unissued = document_handles(&entries)[1].clone();
    unissued.entry_id = v1(STANDARD_MIND, "absent");
    let response = expect_ok(
        standard
            .session
            .adapter
            .hydrate_knowledge(&hydrate_request(vec![unissued]))
            .await,
        "V5's unissued handle",
    );
    assert!(
        response.spans.is_empty(),
        "V5: an unissued handle is the standard's one generic absence"
    );
}

/// V6: the empty set and 1001 distinct handles are `INVALID_INPUT` naming `handles`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_empty_or_over_limit_handle_set_is_invalid_input() {
    let standard = standard_session().await;
    let entries = expect_ok(
        standard
            .session
            .adapter
            .list_knowledge_entries_view(&standard_scope(), standard_view(&["l0", "l1"]))
            .await,
        "V6's issued list",
    );
    take_answer_payload(&standard.session, "V6's issued list");
    let issued = document_handles(&entries)[1].clone();

    let over_limit: Vec<HydrationHandle> = (0..1001)
        .map(|index| {
            let mut handle = issued.clone();
            handle.entry_id = v1(STANDARD_MIND, &format!("absent-{index}"));
            handle
        })
        .collect();
    for (handles, context) in [
        (Vec::new(), "V6's empty handle set"),
        (over_limit, "V6's 1001 handles"),
    ] {
        let reject = expect_reject(
            standard
                .session
                .adapter
                .hydrate_knowledge(&hydrate_request(handles))
                .await,
            context,
        );
        standard.session.wire.drain();
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{context}");
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("field")),
            Some(&json!("handles")),
            "{context}"
        );
    }
}

/// V22: the production `character` carrier's own get carries a v1 id and an empty outline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_carrier_get_has_an_empty_outline() {
    let standard = standard_session().await;
    let carrier_id = v1(STANDARD_MIND, mindcore_sqlite::minds::CARRIER_ENTRY_ID);
    let carrier = expect_ok(
        standard
            .session
            .adapter
            .get_knowledge_entry_view(
                &carrier_id,
                standard_view(&["l0", "l1"]),
                Some(&standard_scope()),
            )
            .await,
        "V22's carrier get",
    );
    take_answer_payload(&standard.session, "V22's carrier get");
    assert_eq!(carrier.entry_id, carrier_id);
    assert_eq!(carrier.entry_type, "character");
    assert_eq!(
        carrier.layers,
        vec![
            KnowledgeViewEntryLayersItem::L0,
            KnowledgeViewEntryLayersItem::L1
        ],
        "V22: the declared layers are canonical, l1 includes l0"
    );
    assert_eq!(
        carrier.outline.as_ref().map(Vec::len),
        Some(0),
        "V22: a section-less carrier carries an explicit empty outline"
    );
    assert_eq!(carrier.revision, 1);
}

/// V18: a peer that did not negotiate `spoke-knowledge-view` gets the pinned denial before the
/// ports probe, admission or any provider call, and no `details`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unnegotiated_standard_view_gets_the_pinned_capability_denial() {
    let fixture = Fixture::open().await;
    let mind = fixture.create_standard_mind(STANDARD_MIND).await;
    fixture
        .publish_document(&knowledge_collection_of(&mind), STANDARD_DOC, STANDARD_BODY)
        .await;
    let (_dir, serve) = fixture.serve();
    // The knowledge face is composed, so the answer is `capability_missing`, never
    // `capability_port_missing`; every entry into its serve path counts here.
    let probes = Arc::new(AtomicUsize::new(0));
    let mut serve_faces = faces(
        hello("runtime", &KNOWLEDGE_CAPABILITIES),
        None,
        MindProviders::default(),
    );
    serve_faces.knowledge = true;
    serve_faces.principals = counting_admission(Arc::clone(&probes));
    let surface = surface(&serve, serve_faces).await;
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_scoped_knowledge()
            .is_some(),
        "V18: the knowledge face is composed"
    );

    let (client, session_id) = raw_wire::open_raw_session(&surface, &KNOWLEDGE_CAPABILITIES).await;
    let answer = raw_wire::invoke(
        &client,
        &session_id,
        0,
        "port.scope.list_knowledge_entries",
        json!({
            "scope": { "scope_id": STANDARD_MIND },
            "knowledge_view": { "layers": ["l0"] },
        }),
    )
    .await;
    assert_eq!(
        answer.get("error").and_then(|error| error.get("code")),
        Some(&json!("capability_missing")),
        "V18: the pinned wire code: {answer}"
    );
    assert_eq!(
        answer
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str),
        Some("op port.scope.list_knowledge_entries requires capability spoke-knowledge-view for its declared knowledge_view"),
        "V18: the pinned message: {answer}"
    );
    assert!(
        answer
            .get("error")
            .and_then(|error| error.get("details"))
            .is_none(),
        "V18: the denial carries no details: {answer}"
    );
    assert_eq!(
        answer
            .get("error")
            .and_then(|error| error.get("extensions")),
        Some(&json!({})),
        "V18: the signed error envelope's extensions: {answer}"
    );
    assert_eq!(
        probes.load(Ordering::SeqCst),
        0,
        "V18: no provider call reached admission or the store"
    );
}

/// The admission V18's session is offered: it counts every entry into the knowledge serve path, so
/// the denial's own answer proves nothing downstream of the capability gate ran.
fn counting_admission(probes: Arc<AtomicUsize>) -> MemoryAdmission {
    let peer = raw_wire::dialer_peer_id();
    Arc::new(move |peered: &str| {
        probes.fetch_add(1, Ordering::SeqCst);
        match peered == peer {
            true => spoke_ok(principal()),
            false => spoke_reject(
                SpokeRejectCode::NotAuthorized,
                format!("peer {peered} holds no workflow admission"),
                None,
            ),
        }
    })
}

/// V1–V4 as generated DTOs: each committed golden decodes with the pinned Rust types, re-encodes
/// and compares byte for byte. The input is the committed bytes, never a value the test typed.
#[test]
fn standard_view_golden_round_trips_through_generated_types() {
    let l0 = m25_golden("v1-standard-l0-list.json");
    let entries: Vec<KnowledgeViewEntry> =
        serde_json::from_slice(&l0).expect("V1's golden decodes as KnowledgeViewEntry");
    assert_eq!(entries.len(), 2, "V1's two items");
    assert_eq!(
        serde_json::to_vec(&entries).expect("V1 re-encodes"),
        l0,
        "V1's golden re-encodes byte for byte"
    );

    let l1 = m25_golden("v2-standard-l1-list.json");
    let entries: Vec<KnowledgeViewEntry> =
        serde_json::from_slice(&l1).expect("V2's golden decodes as KnowledgeViewEntry");
    assert_eq!(
        document_handles(&entries).len(),
        compiled_sections(STANDARD_BODY).len(),
        "V2 carries one handle per section"
    );
    assert_eq!(
        serde_json::to_vec(&entries).expect("V2 re-encodes"),
        l1,
        "V2's golden re-encodes byte for byte"
    );

    let get = m25_golden("v3-standard-document-get.json");
    let entry: KnowledgeViewEntry =
        serde_json::from_slice(&get).expect("V3's golden decodes as KnowledgeViewEntry");
    assert_eq!(entry.entry_id, v1(STANDARD_MIND, STANDARD_DOC));
    assert_eq!(
        serde_json::to_vec(&entry).expect("V3 re-encodes"),
        get,
        "V3's golden re-encodes byte for byte"
    );

    let hydrated = m25_golden("v4-standard-hydrate.json");
    let response: KnowledgeHydrateResponse =
        serde_json::from_slice(&hydrated).expect("V4's golden decodes as KnowledgeHydrateResponse");
    assert_eq!(response.spans.len(), 1, "V4's one span");
    assert_eq!(
        response.spans[0].text,
        compiled_sections(STANDARD_BODY)[1].1,
        "V4's golden carries the pinned section text"
    );
    assert_eq!(
        serde_json::to_vec(&response).expect("V4 re-encodes"),
        hydrated,
        "V4's golden re-encodes byte for byte"
    );
}
