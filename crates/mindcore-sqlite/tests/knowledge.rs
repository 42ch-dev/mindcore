//! Behaviour of the scoped knowledge port over real SQLite files.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use mindcore_base::cognition::CARRIER_NAMESPACE;
use mindcore_base::knowledge::{
    adoption_anchor, AdoptionWritePort, KnowledgeScope, ADOPTION_ANCHOR_RESERVED,
    SOURCE_ANCHOR_REQUIRED,
};
use mindcore_spi::{adopt_knowledge_entry, AdoptionOutcome};
use mindcore_sqlite::{
    append_cognition, load_retirement_entry, read_entry, retirement_successors_of, write_entry,
    ConnectionHandle, ConnectionLease, MindStore, ScopedKnowledgeStore,
    SERVED_KNOWLEDGE_LIST_LIMIT,
};
use serde_json::{json, Map, Value};
use spoke_operations::{
    resolve_retirement_chain, spoke_reject, KnowledgeEntryPort, RetirementChainEntry,
    RetirementTerminal, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::{
    ExtensionKey, KnowledgeEntryBody, KnowledgeEntryCanonicalName, KnowledgeEntryDisclosure,
    KnowledgeEntryModulesKey, KnowledgeEntryModulesValue, KnowledgeEntryOwner, Shared3,
};
use spoke_schemas::KnowledgeEntry;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, Sqlite, SqliteConnection};
use tokio::sync::Barrier;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The scope id naming the shared source collection these adoption proofs read from.
const SHARED_SCOPE: &str = "spc_shared";

fn database_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before the epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "mindcore-knowledge-{}-{label}-{nanos}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

fn remove_database(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm"] {
        let mut sibling = path.as_os_str().to_os_string();
        sibling.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(sibling));
    }
}

/// A test-owned connection on the same file: an independent reader or writer.
async fn second_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .busy_timeout(Duration::from_secs(5))
        .connect()
        .await
        .expect("open second connection")
}

async fn foreign_keys_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true)
        .connect()
        .await
        .expect("open foreign-key connection")
}

/// Holds the store's one connection for one fixture statement.
async fn hold(store: &MindStore) -> ConnectionLease {
    store
        .connection()
        .acquire()
        .await
        .expect("the store's connection")
}

fn entry_with(entry_id: &str, summary: &str) -> KnowledgeEntry {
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
        entry_type: "location".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        // A Fact put is admitted only with its source anchor; the carrier and adoption paths
        // write through `write_entry` instead and stay anchor-less by design.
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

fn namespace(key: &str) -> ExtensionKey {
    ExtensionKey::try_from(key).expect("valid extension key")
}

fn summary_of(entry: &KnowledgeEntry) -> Option<&str> {
    entry.body.summary.as_deref()
}

fn as_json(entry: &KnowledgeEntry) -> Value {
    serde_json::to_value(entry).expect("entry serializes")
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeRejectCode {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
        SpokeResult::Reject(reject) => reject.code,
    }
}

fn cognition_module_key() -> KnowledgeEntryModulesKey {
    KnowledgeEntryModulesKey::try_from("cognition").expect("valid module key")
}

fn cognition_module_value(module: Value) -> KnowledgeEntryModulesValue {
    KnowledgeEntryModulesValue::from(
        module
            .as_object()
            .expect("module fixture is an object")
            .clone(),
    )
}

/// An entry submitting the cognition envelope with `records` inline.
fn cognition_entry(entry_id: &str, summary: &str, records: Vec<Value>) -> KnowledgeEntry {
    let mut entry = entry_with(entry_id, summary);
    entry.modules.insert(
        cognition_module_key(),
        cognition_module_value(json!({
            "records": records,
            "world_facts": [],
            "extensions": {},
        })),
    );
    entry
}

fn belief(holder: &str, record_id: &str) -> Value {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "id": holder,
            "namespace": CARRIER_NAMESPACE,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "id": "ke_shared_north_gate",
                "namespace": CARRIER_NAMESPACE,
            },
            "target_id": "prop_north_gate_closed",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "knowledge_entry",
            "id": holder,
            "namespace": CARRIER_NAMESPACE,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{
                "kind": "memory_record",
                "id": "mem_hearsay",
                "namespace": CARRIER_NAMESPACE,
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
    })
}

fn module_of(entry: &KnowledgeEntry) -> Option<&Map<String, Value>> {
    match entry.modules.get(&cognition_module_key()) {
        Some(KnowledgeEntryModulesValue::Object(module)) => Some(module),
        _ => None,
    }
}

fn record_ids(entry: &KnowledgeEntry) -> Vec<String> {
    module_of(entry)
        .and_then(|module| module.get("records"))
        .and_then(Value::as_array)
        .map(|records| {
            records
                .iter()
                .filter_map(|record| {
                    record
                        .get("record_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The preimage rows of one entry, in revision order.
async fn revision_rows<'e, E>(
    executor: E,
    entry_id: &str,
) -> Vec<(i64, String, Option<i64>, String)>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT revision, payload, cognition_head_seq, recorded_at \
         FROM knowledge_entry_revisions \
         WHERE collection = 'wren' AND entry_id = ? ORDER BY revision ASC",
    )
    .bind(entry_id)
    .fetch_all(executor)
    .await
    .expect("preimage rows")
}

/// Every cognition record row of one entry, in storage order.
async fn record_rows<'e, E>(executor: E, entry_id: &str) -> Vec<(i64, String, String, Option<i64>)>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT append_seq, record_id, payload, append_prior_shape FROM cognition_records \
         WHERE collection = 'wren' AND entry_id = ? ORDER BY append_seq ASC",
    )
    .bind(entry_id)
    .fetch_all(executor)
    .await
    .expect("record rows")
}

async fn stored_updated_at<'e, E>(executor: E, entry_id: &str) -> String
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT updated_at FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind(entry_id)
    .fetch_one(executor)
    .await
    .expect("stored updated_at")
}

async fn stored_shape<'e, E>(executor: E, entry_id: &str, append_seq: i64) -> Option<i64>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT append_prior_shape FROM cognition_records \
         WHERE collection = 'wren' AND entry_id = ? AND append_seq = ?",
    )
    .bind(entry_id)
    .bind(append_seq)
    .fetch_one(executor)
    .await
    .expect("stored append shape")
}

/// One dedicated append through its own write transaction, as the workflow's commit does.
async fn append(
    connection: &mut SqliteConnection,
    entry_id: &str,
    expected: u64,
    record_id: &str,
) -> u64 {
    let mut tx = connection
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin append");
    let assigned = expect_ok(
        append_cognition(
            &mut tx,
            "wren",
            entry_id,
            expected,
            &belief(entry_id, record_id),
        )
        .await,
        "dedicated append",
    );
    tx.commit().await.expect("commit append");
    assigned
}

fn expect_revision_not_found<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::KnowledgeEntryNotFound,
                "{context}"
            );
            assert_eq!(
                reject.message, "knowledge entry revision not found",
                "{context}"
            );
            assert!(
                reject.details.is_none(),
                "{context}: an absent revision carries no details"
            );
        }
    }
}

/// One marking through the local CAS operation.
async fn supersede(
    port: &ScopedKnowledgeStore,
    entry_id: &str,
    expected: u64,
    target: &str,
) -> SpokeResult<u64> {
    port.supersede_entry(entry_id, expected, target).await
}

/// The adoption destination as production composes it: it writes the anchor-less copy through
/// `write_entry`, not through the Fact put seam, so the copy's exemption belongs to the operation.
struct AdoptionDestination<'a> {
    store: &'a MindStore,
    collection: &'a str,
}

fn adoption_destination<'a>(store: &'a MindStore, collection: &'a str) -> AdoptionDestination<'a> {
    AdoptionDestination { store, collection }
}

#[async_trait]
impl KnowledgeEntryPort for AdoptionDestination<'_> {
    async fn get_knowledge_entry(&self, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.store.connection().acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                return spoke_reject(SpokeRejectCode::InternalError, "begin failed", None);
            }
        };
        let mut tx = match lease.begin().await {
            Ok(tx) => tx,
            Err(_) => {
                return spoke_reject(SpokeRejectCode::InternalError, "begin failed", None);
            }
        };
        read_entry(&mut tx, self.collection, entry_id).await
    }

    async fn put_knowledge_entry(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.store.connection().acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                return spoke_reject(SpokeRejectCode::InternalError, "begin failed", None);
            }
        };
        let mut tx = match lease.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(_) => {
                return spoke_reject(SpokeRejectCode::InternalError, "begin failed", None);
            }
        };
        let written =
            match write_entry(&mut tx, self.collection, entry, expected_base_revision).await {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(written),
            Err(_) => spoke_reject(SpokeRejectCode::InternalError, "commit failed", None),
        }
    }
}

/// The adoption seam: the copy is created on this destination's internal write, never the
/// public Fact put gate.
#[async_trait::async_trait]
impl AdoptionWritePort for AdoptionDestination<'_> {
    async fn write_adopted_entry(&self, entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry> {
        self.put_knowledge_entry(entry, None).await
    }
}

async fn stored_payload<'e, E>(executor: E, entry_id: &str) -> String
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT payload FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind(entry_id)
    .fetch_one(executor)
    .await
    .expect("stored payload")
}

async fn stored_marker<'e, E>(executor: E, entry_id: &str) -> Option<String>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT superseded_by FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind(entry_id)
    .fetch_one(executor)
    .await
    .expect("stored marker")
}

async fn stored_revision<'e, E>(executor: E, entry_id: &str) -> i64
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar(
        "SELECT revision FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind(entry_id)
    .fetch_one(executor)
    .await
    .expect("stored revision")
}

/// Everything a refused write must leave untouched: the payload, the marker, the revision, the
/// preimages and the record rows.
async fn stored_state(
    connection: &mut SqliteConnection,
    entry_id: &str,
) -> (
    String,
    Option<String>,
    i64,
    Vec<(i64, String, Option<i64>, String)>,
    Vec<(i64, String, String, Option<i64>)>,
) {
    (
        stored_payload(&mut *connection, entry_id).await,
        stored_marker(&mut *connection, entry_id).await,
        stored_revision(&mut *connection, entry_id).await,
        revision_rows(&mut *connection, entry_id).await,
        record_rows(&mut *connection, entry_id).await,
    )
}

async fn stored_revoked_at<'e, E>(executor: E, entry_id: &str) -> Option<String>
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_scalar("SELECT revoked_at FROM knowledge_entries WHERE entry_id = ?1")
        .bind(entry_id)
        .fetch_one(executor)
        .await
        .expect("the revoked_at marker")
}

/// An owner-private entry: the viewpoint-free disclosure predicate hides it.
fn private_entry(entry_id: &str, summary: &str) -> KnowledgeEntry {
    let mut entry = entry_with(entry_id, summary);
    entry.disclosure =
        Some(KnowledgeEntryDisclosure::from_str("owner-private").expect("non-empty disclosure"));
    entry.owner = Some(KnowledgeEntryOwner::try_from("kb_mira").expect("non-empty owner"));
    entry
}

/// An entry carrying an adoption anchor naming `shared_id` in the shared source scope.
fn adopted_entry(entry_id: &str, shared_id: &str, revision: u64) -> KnowledgeEntry {
    let mut entry = entry_with(entry_id, "adopted copy");
    // The adoption contract leaves the copy's `source_anchor` unset: its provenance is the anchor.
    entry.source_anchor = None;
    entry.adoption_anchor = adoption_anchor(SHARED_SCOPE, shared_id, revision);
    entry
}

/// An entry carrying an adoption anchor that names the same entry in another source scope.
fn adopted_elsewhere(entry_id: &str, shared_id: &str, revision: u64) -> KnowledgeEntry {
    let mut entry = adopted_entry(entry_id, shared_id, revision);
    entry.adoption_anchor = adoption_anchor("spc_elsewhere", shared_id, revision);
    entry
}

/// Resolve `requested`'s retirement chain over real rows in one read transaction, the way the
/// adoption port's two closures share theirs.
async fn resolve_chain(store: &MindStore, requested: &str) -> SpokeResult<RetirementTerminal> {
    let mut lease = hold(store).await;
    let mut tx = lease.begin().await.expect("begin chain read");
    let cell = tokio::sync::Mutex::new(&mut tx);
    let requested = {
        let mut guard = cell.lock().await;
        expect_ok(
            load_retirement_entry(&mut guard, "wren", "wren", requested).await,
            "the requested entry read",
        )
    };
    let Some(requested) = requested else {
        panic!("the requested entry is present");
    };
    resolve_retirement_chain(
        requested,
        |current: &RetirementChainEntry| {
            let cell = &cell;
            let entry_id = current.entry_id.clone();
            async move {
                let mut guard = cell.lock().await;
                expect_ok(
                    retirement_successors_of(&mut guard, "wren", &entry_id).await,
                    "the successor read",
                )
            }
        },
        |entry_id: &str| {
            let cell = &cell;
            let entry_id = entry_id.to_string();
            async move {
                let mut guard = cell.lock().await;
                expect_ok(
                    load_retirement_entry(&mut guard, "wren", "wren", &entry_id).await,
                    "a chain entry read",
                )
            }
        },
    )
    .await
}

/// The `retirement_chain` ids a `SOURCE_RETIRED` rejection carries.
fn expect_source_retired(result: SpokeResult<RetirementTerminal>) -> Vec<String> {
    let SpokeResult::Reject(reject) = result else {
        panic!("expected SOURCE_RETIRED, got {result:?}");
    };
    assert_eq!(reject.code, SpokeRejectCode::SourceRetired);
    let chain = reject
        .details
        .as_ref()
        .and_then(|details| details.get("retirement_chain"))
        .expect("a retired chain names its visited ids");
    chain
        .as_array()
        .expect("the chain is an array")
        .iter()
        .map(|id| id.as_str().expect("an id is a string").to_string())
        .collect()
}

#[tokio::test]
async fn a_retirement_chain_resolves_to_its_live_terminal() {
    let path = database_path("retirement-chain");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    for (entry_id, summary) in [
        ("ke_live", "the terminal"),
        ("ke_one", "retired once"),
        ("ke_e0", "three edges, first"),
        ("ke_e1", "three edges, second"),
        ("ke_e2", "three edges, third"),
        ("ke_e3", "three edges, terminal"),
    ] {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, summary), None)
                .await,
            "create the chain entry",
        );
    }

    let live = expect_ok(resolve_chain(&store, "ke_live").await, "a live source");
    assert_eq!(
        live,
        RetirementTerminal {
            source_scope_id: "wren".to_string(),
            source_entry_id: "ke_live".to_string(),
            source_revision: 1,
        },
        "a live source resolves to itself"
    );

    expect_ok(
        supersede(&port, "ke_one", 1, "ke_live").await,
        "retire the one-edge source",
    );
    let one_edge = expect_ok(resolve_chain(&store, "ke_one").await, "one edge");
    assert_eq!(
        one_edge,
        RetirementTerminal {
            source_scope_id: "wren".to_string(),
            source_entry_id: "ke_live".to_string(),
            source_revision: 1,
        },
        "one edge reaches the live terminal"
    );

    expect_ok(
        supersede(&port, "ke_e0", 1, "ke_e1").await,
        "retire the first of three edges",
    );
    expect_ok(
        supersede(&port, "ke_e1", 1, "ke_e2").await,
        "retire the second of three edges",
    );
    expect_ok(
        supersede(&port, "ke_e2", 1, "ke_e3").await,
        "retire the third of three edges",
    );
    let three_edges = expect_ok(resolve_chain(&store, "ke_e0").await, "three edges");
    assert_eq!(
        three_edges,
        RetirementTerminal {
            source_scope_id: "wren".to_string(),
            source_entry_id: "ke_e3".to_string(),
            source_revision: 1,
        },
        "three edges reach the live terminal"
    );

    let long: Vec<String> = (0..=33).map(|index| format!("ke_c{index:02}")).collect();
    for (index, entry_id) in long.iter().enumerate() {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, "long chain"), None)
                .await,
            "create a long-chain entry",
        );
        if index > 0 {
            expect_ok(
                supersede(&port, &long[index - 1], 1, entry_id).await,
                "retire the long-chain predecessor",
            );
        }
    }
    let refused = expect_source_retired(resolve_chain(&store, "ke_c00").await);
    assert_eq!(refused.len(), 33, "a 33rd edge is refused with 33 ids");
    assert_eq!(refused.first().map(String::as_str), Some("ke_c00"));
    assert_eq!(
        refused.last().map(String::as_str),
        Some("ke_c32"),
        "the successor beyond the rejected edge is never listed"
    );

    for entry_id in ["ke_a", "ke_b"] {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, "cycle member"), None)
                .await,
            "create a cycle member",
        );
    }
    let mut lease = hold(&store).await;
    let mut seed = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin cycle seed");
    for (entry_id, successor) in [("ke_a", "ke_b"), ("ke_b", "ke_a")] {
        sqlx::query(
            "UPDATE knowledge_entries SET superseded_by = ? \
             WHERE collection = 'wren' AND entry_id = ?",
        )
        .bind(successor)
        .bind(entry_id)
        .execute(&mut *seed)
        .await
        .expect("seed the cycle marker");
    }
    seed.commit().await.expect("commit the cycle seed");
    drop(lease);
    assert_eq!(
        expect_source_retired(resolve_chain(&store, "ke_a").await),
        vec!["ke_a".to_string(), "ke_b".to_string(), "ke_a".to_string()],
        "a two-node cycle repeats the first id last"
    );

    store.close().await;
    remove_database(&path);
}

/// A stored payload that does not decode is a storage fault, not absence: the entry loader answers
/// `INTERNAL_ERROR` while a missing row still answers `Ok(None)`, so the caller never reports a
/// corrupt row as `NOT_FOUND` or `SOURCE_RETIRED`.
#[tokio::test]
async fn a_retirement_payload_fault_is_not_absence() {
    let path = database_path("retirement-payload-fault");
    let store = MindStore::open(&path).await.expect("open store");
    let mut seed = second_connection(&path).await;
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES ('wren', 'ke_broken', 1, '{ not an entry', \
                 '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .execute(&mut seed)
    .await
    .expect("seed an undecodable stored payload");

    let mut seed_lease = hold(&store).await;
    let mut tx = seed_lease.begin().await.expect("begin a fault read");
    let broken = load_retirement_entry(&mut tx, "wren", "wren", "ke_broken").await;
    assert_eq!(
        expect_reject(broken, "an undecodable payload"),
        SpokeRejectCode::InternalError,
        "a payload fault is not absence"
    );
    let missing = expect_ok(
        load_retirement_entry(&mut tx, "wren", "wren", "ke_absent").await,
        "a missing entry read",
    );
    assert!(missing.is_none(), "an absent row stays absence");
    drop(tx);
    drop(seed_lease);

    seed.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

/// A failed statement answers `INTERNAL_ERROR` from both loaders instead of the `None` absence they
/// return for a missing row.
#[tokio::test]
async fn a_retirement_read_fault_is_not_absence() {
    let mut connection = SqliteConnection::connect("sqlite::memory:")
        .await
        .expect("open an empty database");

    let mut tx = connection.begin().await.expect("begin a fault read");
    let entry = load_retirement_entry(&mut tx, "wren", "wren", "ke_live").await;
    assert_eq!(
        expect_reject(entry, "a read of a missing table"),
        SpokeRejectCode::InternalError
    );
    let successors = retirement_successors_of(&mut tx, "wren", "ke_live").await;
    assert_eq!(
        expect_reject(successors, "a successor read of a missing table"),
        SpokeRejectCode::InternalError
    );
    drop(tx);
    connection.close().await.expect("close the empty database");
}

#[tokio::test]
async fn create_assigns_revision_one() {
    let path = database_path("create");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let created = expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create",
    );
    assert_eq!(created.revision, Some(1));

    let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
    assert_eq!(as_json(&fetched), as_json(&created));
    assert_eq!(summary_of(&fetched), Some("closed after dusk"));

    store.close().await;
    remove_database(&path);
}

/// A direct write bypasses the ports, so the column `CHECK` is what keeps a revision integral:
/// `INTEGER` affinity keeps a fractional value as REAL unless the constraint refuses it. The
/// history floor carries the same guard.
#[tokio::test]
async fn a_fractional_revision_is_refused_by_the_schema() {
    let path = database_path("fractional-revision");
    let store = MindStore::open(&path).await.expect("open store");
    let mut seed = second_connection(&path).await;
    let mut live = entry_with("ke_gate", "closed after dusk");
    live.revision = Some(1);
    let payload = serde_json::to_string(&live).expect("entry serializes");

    let refused = sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES ('wren', 'ke_gate', 1.5, ?, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(&payload)
    .execute(&mut seed)
    .await;
    assert!(refused.is_err(), "a fractional revision is refused");

    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES ('wren', 'ke_gate', 1, ?, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(&payload)
    .execute(&mut seed)
    .await
    .expect("seed the integral row");

    let refused = sqlx::query(
        "INSERT INTO knowledge_entry_revisions \
         (collection, entry_id, revision, payload, cognition_head_seq, recorded_at) \
         VALUES ('wren', 'ke_gate', 1.5, ?, NULL, '2026-11-21T00:00:00Z')",
    )
    .bind(&payload)
    .execute(&mut seed)
    .await;
    assert!(
        refused.is_err(),
        "a fractional preimage revision is refused"
    );

    let refused = sqlx::query(
        "UPDATE knowledge_entries SET history_floor_revision = 1.5 \
         WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .execute(&mut seed)
    .await;
    assert!(refused.is_err(), "a fractional history floor is refused");

    seed.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn create_twice_is_refused() {
    let path = database_path("create-twice");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let created = expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create",
    );
    let refused = port
        .put_knowledge_entry(entry_with("ke_gate", "open all night"), None)
        .await;
    assert_eq!(
        expect_reject(refused, "second create"),
        SpokeRejectCode::KnowledgeEntryAlreadyExists
    );

    let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
    assert_eq!(as_json(&fetched), as_json(&created));

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn conditional_update_bumps_revision() {
    let path = database_path("update");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create",
    );
    let updated = expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed from dusk to dawn"), Some(1))
            .await,
        "conditional update",
    );
    assert_eq!(updated.revision, Some(2));
    assert_eq!(summary_of(&updated), Some("closed from dusk to dawn"));

    let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
    assert_eq!(as_json(&fetched), as_json(&updated));

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn update_keeps_the_stored_creation_instant_in_the_payload() {
    let path = database_path("created-at");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let mut submitted = entry_with("ke_gate", "closed after dusk");
    submitted.created_at = Some(
        "2026-01-02T03:04:05.123456789Z"
            .parse()
            .expect("valid RFC 3339"),
    );
    expect_ok(port.put_knowledge_entry(submitted, None).await, "create");

    let mut update = entry_with("ke_gate", "closed from dusk to dawn");
    update.created_at = Some("2026-03-04T05:06:07Z".parse().expect("valid RFC 3339"));
    let updated = expect_ok(port.put_knowledge_entry(update, Some(1)).await, "update");

    let mut connection = second_connection(&path).await;
    let stored: String = sqlx::query_scalar(
        "SELECT created_at FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .fetch_one(&mut connection)
    .await
    .expect("stored creation instant");
    assert_eq!(
        as_json(&updated)["created_at"],
        json!(stored),
        "the payload and the row column agree on created_at"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn submitted_timestamps_are_persisted_verbatim() {
    let path = database_path("timestamps");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let mut submitted = entry_with("ke_gate", "closed after dusk");
    submitted.created_at = Some(
        "2026-01-02T03:04:05.123456789Z"
            .parse()
            .expect("valid RFC 3339"),
    );
    submitted.updated_at = Some("2026-02-03T04:05:06Z".parse().expect("valid RFC 3339"));

    let created = expect_ok(port.put_knowledge_entry(submitted, None).await, "create");
    let created_json = as_json(&created);
    assert_eq!(created_json["revision"], json!(1));
    assert_eq!(
        created_json["created_at"],
        json!("2026-01-02T03:04:05.123456789Z")
    );
    assert_eq!(created_json["updated_at"], json!("2026-02-03T04:05:06Z"));

    let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
    assert_eq!(as_json(&fetched), created_json);

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn stale_update_is_refused_without_change() {
    let path = database_path("stale");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create",
    );
    let current = expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed from dusk to dawn"), Some(1))
            .await,
        "first update",
    );

    let refused = port
        .put_knowledge_entry(entry_with("ke_gate", "open all night"), Some(1))
        .await;
    assert_eq!(
        expect_reject(refused, "stale update"),
        SpokeRejectCode::StoredRevisionStale
    );

    let absent = port
        .put_knowledge_entry(entry_with("ke_missing", "never written"), Some(1))
        .await;
    assert_eq!(
        expect_reject(absent, "update of absent entry"),
        SpokeRejectCode::StoredRevisionStale
    );
    let absent_get = port.get_knowledge_entry("ke_missing").await;
    assert_eq!(
        expect_reject(absent_get, "get of absent entry"),
        SpokeRejectCode::KnowledgeEntryNotFound
    );

    let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
    assert_eq!(as_json(&fetched), as_json(&current));
    assert_eq!(fetched.revision, Some(2));
    assert_eq!(summary_of(&fetched), Some("closed from dusk to dawn"));

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn entries_survive_reopen() {
    let path = database_path("reopen");

    let store = MindStore::open(&path).await.expect("open store");
    let written = expect_ok(
        store
            .knowledge(KnowledgeScope::new("wren"))
            .put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create",
    );
    store.close().await;

    let reopened = MindStore::open(&path).await.expect("reopen store");
    let fetched = expect_ok(
        reopened
            .knowledge(KnowledgeScope::new("wren"))
            .get_knowledge_entry("ke_gate")
            .await,
        "get after reopen",
    );
    assert_eq!(as_json(&fetched), as_json(&written));
    reopened.close().await;

    remove_database(&path);
}

#[tokio::test]
async fn cross_handle_cas_lets_exactly_one_writer_win() {
    let path = database_path("cross-handle");
    // One process owns this file once, so the competing writers are two ports over the owner's
    // single connection: the guarded write still lets exactly one of them land.
    let store = MindStore::open(&path).await.expect("open store");
    let left = store.knowledge(KnowledgeScope::new("wren"));
    let right = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        left.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create",
    );

    let (left_result, right_result) = tokio::join!(
        left.put_knowledge_entry(entry_with("ke_gate", "left writer"), Some(1)),
        right.put_knowledge_entry(entry_with("ke_gate", "right writer"), Some(1)),
    );
    let winner = match (left_result, right_result) {
        (SpokeResult::Ok(entry), SpokeResult::Reject(reject))
        | (SpokeResult::Reject(reject), SpokeResult::Ok(entry)) => {
            assert_eq!(reject.code, SpokeRejectCode::StoredRevisionStale);
            entry
        }
        _ => panic!("exactly one concurrent put must win"),
    };
    assert_eq!(winner.revision, Some(2));

    for port in [&left, &right] {
        let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
        assert_eq!(as_json(&fetched), as_json(&winner));
    }

    store.close().await;
    remove_database(&path);
}

/// Structural proof that `put` holds SQLite's write reservation before the claim read.
///
/// The port under test runs on a one-connection pool with `busy_timeout` zero, and a second
/// connection holds `BEGIN IMMEDIATE` — SQLite's write reservation — without writing. Any `put`
/// that asks for the reservation at `BEGIN` fails there, never reaching the revision read; a put
/// that deferred it (`BEGIN DEFERRED`) instead fails *inside* the write with a different message,
/// so the begin-boundary failure mode itself is the assertion. Not proven: the internal lock
/// sequence during `BEGIN IMMEDIATE` — only that the reservation is requested at begin, blocking
/// reads, and that a refused put leaves no row.
#[tokio::test]
async fn put_takes_the_write_reservation_before_the_claim_read() {
    let path = database_path("reservation");
    let store = MindStore::open(&path).await.expect("open store");
    {
        let mut lease = hold(&store).await;
        sqlx::query("PRAGMA busy_timeout = 0")
            .execute(&mut *lease)
            .await
            .expect("zero the port's busy timeout");
    }
    let port = ScopedKnowledgeStore::new(store.connection(), KnowledgeScope::new("wren"));

    let mut holder = second_connection(&path).await;
    let reservation = holder
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("hold the write reservation");

    let reject = match port
        .put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
        .await
    {
        SpokeResult::Ok(entry) => {
            panic!("put wrote while another connection held the write reservation: {entry:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    assert!(
        reject.message.contains("knowledge write could not begin"),
        "the put must fail at BEGIN, not at the later write: {}",
        reject.message
    );
    assert!(
        reject.message.contains("locked"),
        "the begin failure must carry SQLite's lock condition: {}",
        reject.message
    );

    assert!(expect_ok(port.list_entries().await, "list after refused put").is_empty());

    reservation
        .rollback()
        .await
        .expect("release the write reservation");
    holder.close().await.expect("close the test connection");

    let created = expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create once the reservation is released",
    );
    assert_eq!(created.revision, Some(1));
    let fetched = expect_ok(port.get_knowledge_entry("ke_gate").await, "get");
    assert_eq!(as_json(&fetched), as_json(&created));

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn same_entry_id_in_two_collections_isolation() {
    let path = database_path("collections");
    let store = MindStore::open(&path).await.expect("open store");
    let wren = store.knowledge(KnowledgeScope::new("wren"));
    let studio = store.knowledge(KnowledgeScope::new("studio"));

    expect_ok(
        wren.put_knowledge_entry(entry_with("ke_gate", "Wren gate closes at dusk"), None)
            .await,
        "create wren",
    );
    expect_ok(
        studio
            .put_knowledge_entry(entry_with("ke_gate", "Studio gate stays open"), None)
            .await,
        "create studio",
    );

    let mut wren_update = entry_with("ke_gate", "Wren gate closes at dusk and reopens at dawn");
    wren_update.owner = Some(
        KnowledgeEntryOwner::try_from("ke_wren_record_office").expect("non-empty owner entry id"),
    );
    wren_update.extensions = HashMap::from([(
        namespace("mindcore_test"),
        Map::from_iter([("viewpoint".to_string(), json!("studio"))]),
    )]);
    let updated = expect_ok(
        wren.put_knowledge_entry(wren_update, Some(1)).await,
        "update wren",
    );
    assert_eq!(updated.revision, Some(2));

    let wren_fetched = expect_ok(wren.get_knowledge_entry("ke_gate").await, "get wren");
    assert_eq!(as_json(&wren_fetched), as_json(&updated));
    assert_eq!(
        summary_of(&wren_fetched),
        Some("Wren gate closes at dusk and reopens at dawn")
    );
    assert_eq!(
        wren_fetched.owner.as_deref().map(String::as_str),
        Some("ke_wren_record_office")
    );
    assert_eq!(
        wren_fetched
            .extensions
            .get(&namespace("mindcore_test"))
            .and_then(|fields| fields.get("viewpoint")),
        Some(&json!("studio"))
    );

    let studio_fetched = expect_ok(studio.get_knowledge_entry("ke_gate").await, "get studio");
    assert_eq!(studio_fetched.revision, Some(1));
    assert_eq!(summary_of(&studio_fetched), Some("Studio gate stays open"));
    assert!(studio_fetched.owner.is_none());
    assert!(studio_fetched.extensions.is_empty());

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn list_entries_is_scoped_and_ordered() {
    let path = database_path("list");
    let store = MindStore::open(&path).await.expect("open store");
    let wren = store.knowledge(KnowledgeScope::new("wren"));
    let studio = store.knowledge(KnowledgeScope::new("studio"));

    for (entry_id, summary) in [
        ("ke_zulu", "Wren mill lane"),
        ("ke_alpha", "Wren north gate"),
    ] {
        expect_ok(
            wren.put_knowledge_entry(entry_with(entry_id, summary), None)
                .await,
            "create wren entry",
        );
    }
    expect_ok(
        studio
            .put_knowledge_entry(entry_with("ke_mid", "Studio loft"), None)
            .await,
        "create studio entry",
    );

    let listed = expect_ok(wren.list_entries().await, "list wren");
    let ids: Vec<&str> = listed.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(ids, ["ke_alpha", "ke_zulu"]);

    let studio_listed = expect_ok(studio.list_entries().await, "list studio");
    let studio_ids: Vec<&str> = studio_listed
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    assert_eq!(studio_ids, ["ke_mid"]);

    store.close().await;
    remove_database(&path);
}

#[test]
fn adoption_anchor_shape() {
    let anchor = adoption_anchor(SHARED_SCOPE, "ke_shared_north_gate", 3).expect("a named triple");

    assert_eq!(anchor.source_scope_id.as_str(), SHARED_SCOPE);
    assert_eq!(anchor.source_entry_id.as_str(), "ke_shared_north_gate");
    assert_eq!(anchor.source_revision, 3);
    assert_eq!(
        *anchor.schema_version,
        NonZeroU64::new(1).expect("non-zero")
    );
    assert!(anchor.extensions.is_empty());

    let fixture: Value = serde_json::from_str(include_str!(
        "../../../fixtures/iteration-01/shared-collection.json"
    ))
    .expect("fixture is JSON");
    assert_eq!(fixture["collection"], json!("village-facts"));
    let entries: Vec<KnowledgeEntry> = serde_json::from_value(fixture["entries"].clone())
        .expect("fixture entries are wire entries");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].entry_id, anchor.source_entry_id.as_str());
}

#[tokio::test]
async fn a_create_saves_no_preimage() {
    let path = database_path("revision-create");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create a module-less entry",
    );
    expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_signal",
                "lit at dusk",
                vec![belief("ke_signal", "cog_signal")],
            ),
            None,
        )
        .await,
        "create an entry with a record",
    );

    assert!(revision_rows(&mut reader, "ke_gate").await.is_empty());
    assert!(revision_rows(&mut reader, "ke_signal").await.is_empty());

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn every_update_saves_the_replaced_revision_in_order() {
    let path = database_path("revision-order");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    let created = expect_ok(
        port.put_knowledge_entry(
            cognition_entry("ke_gate", "closed after dusk", Vec::new()),
            None,
        )
        .await,
        "create",
    );
    let mut observed = vec![as_json(&created)];
    let mut written_at = vec![stored_updated_at(&mut reader, "ke_gate").await];
    for (base, summary) in [
        (1u64, "closed from dusk to dawn"),
        (2, "closed until the bell"),
        (3, "open all night"),
    ] {
        let updated = expect_ok(
            port.put_knowledge_entry(cognition_entry("ke_gate", summary, Vec::new()), Some(base))
                .await,
            "update",
        );
        observed.push(as_json(&updated));
        written_at.push(stored_updated_at(&mut reader, "ke_gate").await);
    }

    let rows = revision_rows(&mut reader, "ke_gate").await;
    assert_eq!(
        rows.len(),
        3,
        "each of the three updates saves one preimage"
    );
    for (index, (revision, payload, head, recorded_at)) in rows.iter().enumerate() {
        assert_eq!(
            *revision,
            index as i64 + 1,
            "preimages are keyed by the revision they held"
        );
        assert_eq!(
            serde_json::from_str::<Value>(payload).expect("stored payload is JSON"),
            observed[index],
            "the preimage keeps the exact payload revision {} observed",
            index + 1
        );
        assert_eq!(*head, None, "a headless revision stores no cognition head");
        assert_eq!(
            recorded_at, &written_at[index],
            "recorded_at is the instant the replaced state was written"
        );
    }

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn a_full_put_with_a_record_suffix_saves_its_preimage() {
    let path = database_path("revision-full-put");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    let created = expect_ok(
        port.put_knowledge_entry(
            cognition_entry("ke_gate", "closed after dusk", Vec::new()),
            None,
        )
        .await,
        "create",
    );
    let updated = expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_gate",
                "closed from dusk to dawn",
                vec![belief("ke_gate", "cog_first")],
            ),
            Some(1),
        )
        .await,
        "update with one record",
    );
    assert_eq!(updated.revision, Some(2));
    assert_eq!(record_ids(&updated), ["cog_first"]);

    let rows = revision_rows(&mut reader, "ke_gate").await;
    assert_eq!(
        rows.len(),
        1,
        "a full put is not a dedicated append even when its head advances by one"
    );
    assert_eq!(rows[0].0, 1);
    assert_eq!(
        serde_json::from_str::<Value>(&rows[0].1).expect("stored payload is JSON"),
        as_json(&created)
    );
    assert_eq!(rows[0].2, None);
    assert_eq!(
        stored_shape(&mut reader, "ke_gate", 1).await,
        None,
        "a record a full put committed carries no append classification"
    );

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn a_dedicated_append_saves_no_preimage_and_is_classified() {
    let path = database_path("revision-append");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut writer = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(
            cognition_entry("ke_gate", "closed after dusk", Vec::new()),
            None,
        )
        .await,
        "create",
    );
    assert_eq!(append(&mut writer, "ke_gate", 1, "cog_first").await, 2);

    assert!(
        revision_rows(&mut writer, "ke_gate").await.is_empty(),
        "a dedicated append displaces no revision"
    );
    assert_eq!(
        stored_shape(&mut writer, "ke_gate", 1).await,
        Some(0),
        "the module kept its records member"
    );
    let live = expect_ok(port.get_knowledge_entry("ke_gate").await, "live entry");
    assert_eq!(live.revision, Some(2));
    assert_eq!(record_ids(&live), ["cog_first"]);

    writer.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn a_refused_or_rolled_back_write_leaves_no_preimage() {
    let path = database_path("revision-refused");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut writer = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_gate",
                "closed after dusk",
                vec![belief("ke_gate", "cog_first")],
            ),
            None,
        )
        .await,
        "create with a committed record",
    );

    let invalid = port
        .put_knowledge_entry(
            cognition_entry("ke_gate", "drops the committed record", Vec::new()),
            Some(1),
        )
        .await;
    assert_eq!(
        expect_reject(invalid, "update that drops a committed record"),
        SpokeRejectCode::InvalidInput
    );

    let stale = port
        .put_knowledge_entry(
            cognition_entry(
                "ke_gate",
                "stale update",
                vec![belief("ke_gate", "cog_first")],
            ),
            Some(9),
        )
        .await;
    assert_eq!(
        expect_reject(stale, "stale update"),
        SpokeRejectCode::StoredRevisionStale
    );

    let mut tx = writer
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin caller transaction");
    expect_ok(
        write_entry(
            &mut tx,
            "wren",
            cognition_entry(
                "ke_gate",
                "rolled back",
                vec![
                    belief("ke_gate", "cog_first"),
                    belief("ke_gate", "cog_second"),
                ],
            ),
            Some(1),
        )
        .await,
        "write inside the caller transaction",
    );
    tx.rollback()
        .await
        .expect("roll back the caller transaction");

    assert!(
        revision_rows(&mut writer, "ke_gate").await.is_empty(),
        "no refused or rolled-back write leaves a preimage"
    );
    assert!(
        record_rows(&mut writer, "ke_gate")
            .await
            .iter()
            .all(|(_, record_id, _, _)| record_id != "cog_second"),
        "a rolled-back suffix leaves no record row"
    );
    let live = expect_ok(port.get_knowledge_entry("ke_gate").await, "live entry");
    assert_eq!(live.revision, Some(1));
    assert_eq!(record_ids(&live), ["cog_first"]);

    writer.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn every_assigned_revision_replays_the_dto_it_observed() {
    let path = database_path("replay");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut writer = second_connection(&path).await;

    let created = expect_ok(
        port.put_knowledge_entry(cognition_entry("ke_gate", "first", Vec::new()), None)
            .await,
        "create",
    );
    let second = expect_ok(
        port.put_knowledge_entry(cognition_entry("ke_gate", "second", Vec::new()), Some(1))
            .await,
        "second revision",
    );
    assert_eq!(append(&mut writer, "ke_gate", 2, "cog_first").await, 3);
    let third = expect_ok(
        port.get_knowledge_entry("ke_gate").await,
        "read after the first append",
    );
    assert_eq!(append(&mut writer, "ke_gate", 3, "cog_second").await, 4);
    let fourth = expect_ok(
        port.get_knowledge_entry("ke_gate").await,
        "read after the second append",
    );
    let fifth = expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_gate",
                "fifth",
                vec![
                    belief("ke_gate", "cog_first"),
                    belief("ke_gate", "cog_second"),
                    belief("ke_gate", "cog_third"),
                ],
            ),
            Some(4),
        )
        .await,
        "later full-put checkpoint",
    );
    assert_eq!(fifth.revision, Some(5));

    for (index, expected) in [&created, &second, &third, &fourth, &fifth]
        .iter()
        .enumerate()
    {
        let revision = index as u64 + 1;
        let replayed = expect_ok(
            port.get_entry_at_revision("ke_gate", revision).await,
            "replay an assigned revision",
        );
        assert_eq!(replayed.revision, Some(revision));
        assert_eq!(
            as_json(&replayed),
            as_json(expected),
            "revision {revision} replays the DTO it observed"
        );
    }

    let at_three = expect_ok(
        port.get_entry_at_revision("ke_gate", 3).await,
        "replay revision 3",
    );
    assert_eq!(record_ids(&at_three), ["cog_first"]);
    let at_four = expect_ok(
        port.get_entry_at_revision("ke_gate", 4).await,
        "replay revision 4",
    );
    assert_eq!(record_ids(&at_four), ["cog_first", "cog_second"]);

    let current = expect_ok(port.get_knowledge_entry("ke_gate").await, "current");
    let replayed_current = expect_ok(
        port.get_entry_at_revision("ke_gate", 5).await,
        "current replay",
    );
    assert_eq!(as_json(&replayed_current), as_json(&current));

    let saved_revisions = revision_rows(&mut writer, "ke_gate").await;
    let saved_records = record_rows(&mut writer, "ke_gate").await;
    for revision in 1..=5 {
        expect_ok(
            port.get_entry_at_revision("ke_gate", revision).await,
            "replay again",
        );
    }
    assert_eq!(
        revision_rows(&mut writer, "ke_gate").await,
        saved_revisions,
        "replays never rewrite saved preimages"
    );
    assert_eq!(
        record_rows(&mut writer, "ke_gate").await,
        saved_records,
        "replays never rewrite committed records"
    );

    writer.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn an_absent_revision_answers_like_a_missing_entry() {
    let path = database_path("replay-absent");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        port.put_knowledge_entry(
            cognition_entry("ke_gate", "closed after dusk", Vec::new()),
            None,
        )
        .await,
        "create",
    );

    for (entry_id, revision) in [
        ("ke_gate", 0),
        ("ke_gate", 2),
        ("ke_gate", i64::MAX as u64 + 1),
        ("ke_missing", 1),
    ] {
        expect_revision_not_found(
            port.get_entry_at_revision(entry_id, revision).await,
            "an absent revision answers like a missing entry",
        );
    }

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn replay_reverses_the_first_append_on_a_module_less_entry() {
    let path = database_path("replay-shape-one");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut writer = second_connection(&path).await;

    let created = expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "closed after dusk"), None)
            .await,
        "create a module-less entry",
    );
    assert!(module_of(&created).is_none());
    assert_eq!(append(&mut writer, "ke_gate", 1, "cog_first").await, 2);

    let replayed = expect_ok(
        port.get_entry_at_revision("ke_gate", 1).await,
        "replay before the first append",
    );
    assert_eq!(as_json(&replayed), as_json(&created));
    assert!(
        module_of(&replayed).is_none(),
        "the module the first append seeded is removed again"
    );

    let current = expect_ok(
        port.get_entry_at_revision("ke_gate", 2).await,
        "replay after the first append",
    );
    assert_eq!(record_ids(&current), ["cog_first"]);

    writer.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn replay_keeps_the_other_members_when_the_first_append_added_records() {
    let path = database_path("replay-shape-two");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut writer = second_connection(&path).await;

    let world_facts = json!([{"kind": "world_fact", "world_fact_id": "wf_gate"}]);
    let extensions = json!({"mindcore_test": {"viewpoint": "studio"}});
    let mut live = entry_with("ke_gate", "closed after dusk");
    live.revision = Some(1);
    live.modules.insert(
        cognition_module_key(),
        cognition_module_value(json!({
            "world_facts": world_facts,
            "extensions": extensions,
        })),
    );
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, cognition_head_seq, created_at, updated_at) \
         VALUES ('wren', 'ke_gate', 1, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(serde_json::to_string(&live).expect("entry serializes"))
    .execute(&mut writer)
    .await
    .expect("seed the pre-append entry");

    assert_eq!(append(&mut writer, "ke_gate", 1, "cog_first").await, 2);
    assert_eq!(
        stored_shape(&mut writer, "ke_gate", 1).await,
        Some(2),
        "the append classifies the module it found without records"
    );

    let replayed = expect_ok(
        port.get_entry_at_revision("ke_gate", 1).await,
        "replay before the first append",
    );
    assert_eq!(replayed.revision, Some(1));
    let module = module_of(&replayed).expect("the module survives");
    assert!(
        module.get("records").is_none(),
        "only the records member the append added is removed"
    );
    assert_eq!(
        module.get("world_facts"),
        Some(&world_facts),
        "the other members are kept"
    );
    assert_eq!(
        module.get("extensions"),
        Some(&extensions),
        "the extensions member is kept"
    );

    let current = expect_ok(
        port.get_entry_at_revision("ke_gate", 2).await,
        "replay the live revision",
    );
    assert_eq!(record_ids(&current), ["cog_first"]);

    writer.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn replay_refuses_a_gap_its_append_metadata_contradicts() {
    let path = database_path("replay-contradicted-gap");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut seed = second_connection(&path).await;

    let mut live = cognition_entry("ke_gate", "current", Vec::new());
    live.revision = Some(3);
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, cognition_head_seq, created_at, updated_at) \
         VALUES ('wren', 'ke_gate', 3, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(serde_json::to_string(&live).expect("entry serializes"))
    .execute(&mut seed)
    .await
    .expect("seed the live entry");
    for (append_seq, record_id, shape) in [(1, "cog_first", Some(0)), (2, "cog_second", None)] {
        sqlx::query(
            "INSERT INTO cognition_records \
             (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
             VALUES ('wren', 'ke_gate', ?, ?, ?, ?)",
        )
        .bind(append_seq)
        .bind(record_id)
        .bind(serde_json::to_string(&belief("ke_gate", record_id)).expect("record serializes"))
        .bind(shape)
        .execute(&mut seed)
        .await
        .expect("seed the record row");
    }
    sqlx::query(
        "UPDATE knowledge_entries SET cognition_head_seq = 2 \
         WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .execute(&mut seed)
    .await
    .expect("point the head at the records");

    assert_eq!(
        expect_reject(
            port.get_entry_at_revision("ke_gate", 2).await,
            "replay across a contradicted gap"
        ),
        SpokeRejectCode::InternalError
    );

    seed.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn replay_refuses_a_fractional_position_masking_a_missing_one() {
    let path = database_path("replay-fractional-gap");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut seed = second_connection(&path).await;

    let mut live = cognition_entry("ke_gate", "current", Vec::new());
    live.revision = Some(4);
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, cognition_head_seq, created_at, updated_at) \
         VALUES ('wren', 'ke_gate', 4, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(serde_json::to_string(&live).expect("entry serializes"))
    .execute(&mut seed)
    .await
    .expect("seed the live entry");
    sqlx::query(
        "INSERT INTO cognition_records \
         (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
         VALUES ('wren', 'ke_gate', ?, ?, ?, 0)",
    )
    .bind(1.5f64)
    .bind("cog_fractional")
    .bind(serde_json::to_string(&belief("ke_gate", "cog_fractional")).expect("record serializes"))
    .execute(&mut seed)
    .await
    .expect("seed the fractional record row");
    sqlx::query(
        "INSERT INTO cognition_records \
         (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
         VALUES ('wren', 'ke_gate', ?, ?, ?, 0)",
    )
    .bind(3i64)
    .bind("cog_integral")
    .bind(serde_json::to_string(&belief("ke_gate", "cog_integral")).expect("record serializes"))
    .execute(&mut seed)
    .await
    .expect("seed the record row the head points at");
    sqlx::query(
        "UPDATE knowledge_entries SET cognition_head_seq = 3 \
         WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .execute(&mut seed)
    .await
    .expect("point the head at the integral position");

    assert_eq!(
        expect_reject(
            port.get_entry_at_revision("ke_gate", 2).await,
            "replay across a fractional position"
        ),
        SpokeRejectCode::InternalError
    );

    seed.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn replay_refuses_a_fractional_position_beside_every_expected_one() {
    let path = database_path("replay-fractional-extra");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut seed = second_connection(&path).await;

    let mut live = cognition_entry("ke_gate", "current", Vec::new());
    live.revision = Some(3);
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, cognition_head_seq, created_at, updated_at) \
         VALUES ('wren', 'ke_gate', 3, ?, NULL, '2026-11-21T00:00:00Z', '2026-11-21T00:00:00Z')",
    )
    .bind(serde_json::to_string(&live).expect("entry serializes"))
    .execute(&mut seed)
    .await
    .expect("seed the live entry");
    for (append_seq, record_id) in [(1i64, "cog_first"), (2i64, "cog_second")] {
        sqlx::query(
            "INSERT INTO cognition_records \
             (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
             VALUES ('wren', 'ke_gate', ?, ?, ?, 0)",
        )
        .bind(append_seq)
        .bind(record_id)
        .bind(serde_json::to_string(&belief("ke_gate", record_id)).expect("record serializes"))
        .execute(&mut seed)
        .await
        .expect("seed the record row");
    }
    sqlx::query(
        "INSERT INTO cognition_records \
         (collection, entry_id, append_seq, record_id, payload, append_prior_shape) \
         VALUES ('wren', 'ke_gate', ?, ?, ?, 0)",
    )
    .bind(1.5f64)
    .bind("cog_fractional")
    .bind(serde_json::to_string(&belief("ke_gate", "cog_fractional")).expect("record serializes"))
    .execute(&mut seed)
    .await
    .expect("seed the fractional record row");
    sqlx::query(
        "UPDATE knowledge_entries SET cognition_head_seq = 2 \
         WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .execute(&mut seed)
    .await
    .expect("point the head at the crossed positions");

    assert_eq!(
        expect_reject(
            port.get_entry_at_revision("ke_gate", 1).await,
            "replay across an extra fractional position"
        ),
        SpokeRejectCode::InternalError
    );

    seed.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn an_exhausted_revision_space_is_refused_before_any_write() {
    let path = database_path("revision-exhausted");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut writer = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(cognition_entry("ke_gate", "first", Vec::new()), None)
            .await,
        "create",
    );
    sqlx::query(
        "UPDATE knowledge_entries SET revision = ? \
         WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .bind(i64::MAX)
    .execute(&mut writer)
    .await
    .expect("seed the last storable revision");
    let preimages = revision_rows(&mut writer, "ke_gate").await;
    let records = record_rows(&mut writer, "ke_gate").await;

    let full_put = port
        .put_knowledge_entry(
            cognition_entry(
                "ke_gate",
                "unrepresentable",
                vec![belief("ke_gate", "cog_beyond")],
            ),
            Some(i64::MAX as u64),
        )
        .await;
    assert_eq!(
        expect_reject(full_put, "full put at revision exhaustion"),
        SpokeRejectCode::InternalError
    );

    let mut tx = writer
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin append");
    let appended = append_cognition(
        &mut tx,
        "wren",
        "ke_gate",
        i64::MAX as u64,
        &belief("ke_gate", "cog_beyond"),
    )
    .await;
    assert_eq!(
        expect_reject(appended, "append at revision exhaustion"),
        SpokeRejectCode::InternalError
    );
    tx.rollback().await.expect("roll back the refused append");

    let stored: i64 = sqlx::query_scalar(
        "SELECT revision FROM knowledge_entries WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .fetch_one(&mut writer)
    .await
    .expect("stored revision");
    assert_eq!(stored, i64::MAX, "a refused write leaves the revision");
    assert_eq!(
        revision_rows(&mut writer, "ke_gate").await,
        preimages,
        "a refused write saves no preimage"
    );
    assert_eq!(
        record_rows(&mut writer, "ke_gate").await,
        records,
        "a refused write inserts no record row"
    );

    writer.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn deleting_a_headless_parent_with_history_is_refused() {
    let path = database_path("revision-parent-delete");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut enforcing = foreign_keys_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "first"), None)
            .await,
        "create",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_gate", "second"), Some(1))
            .await,
        "second revision",
    );
    let saved = revision_rows(&mut enforcing, "ke_gate").await;
    assert_eq!(saved.len(), 1, "the update saved one preimage");

    let deleted = sqlx::query(
        "DELETE FROM knowledge_entries WHERE collection = 'wren' AND entry_id = 'ke_gate'",
    )
    .execute(&mut enforcing)
    .await;
    assert!(
        deleted.is_err(),
        "the non-cascading parent key refuses the delete"
    );
    assert_eq!(
        revision_rows(&mut enforcing, "ke_gate").await,
        saved,
        "the preimage survives the refused delete"
    );

    enforcing.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn supersede_marks_only_the_source_and_saves_its_preimage() {
    let path = database_path("supersede-mark");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_old_gate",
                "the gate was closed",
                vec![belief("ke_old_gate", "cog_gate")],
            ),
            None,
        )
        .await,
        "create the source",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_new_gate", "the gate is open"), None)
            .await,
        "create the target",
    );
    let source_payload = stored_payload(&mut reader, "ke_old_gate").await;
    let source_written_at = stored_updated_at(&mut reader, "ke_old_gate").await;
    let target_payload = stored_payload(&mut reader, "ke_new_gate").await;
    let records = record_rows(&mut reader, "ke_old_gate").await;

    let assigned = expect_ok(
        supersede(&port, "ke_old_gate", 1, "ke_new_gate").await,
        "mark the source superseded",
    );
    assert_eq!(assigned, 2, "marking advances the source revision");
    assert_eq!(
        stored_marker(&mut reader, "ke_old_gate").await.as_deref(),
        Some("ke_new_gate")
    );
    assert_eq!(stored_revision(&mut reader, "ke_old_gate").await, 2);

    let marked: KnowledgeEntry =
        serde_json::from_str(&stored_payload(&mut reader, "ke_old_gate").await)
            .expect("the marked payload is an entry");
    assert_eq!(marked.revision, Some(2));
    assert_eq!(summary_of(&marked), Some("the gate was closed"));
    assert!(
        record_ids(&marked).is_empty(),
        "the payload keeps the envelope only"
    );
    assert_eq!(record_rows(&mut reader, "ke_old_gate").await, records);
    assert!(stored_updated_at(&mut reader, "ke_old_gate").await > source_written_at);

    let saved = revision_rows(&mut reader, "ke_old_gate").await;
    assert_eq!(saved.len(), 1, "marking saves one preimage");
    assert_eq!(saved[0].0, 1);
    assert_eq!(
        saved[0].1, source_payload,
        "the preimage is the replaced payload"
    );
    assert_eq!(saved[0].2, Some(1), "the preimage keeps the cognition head");
    assert_eq!(
        saved[0].3, source_written_at,
        "the preimage carries the instant the replaced state was written"
    );

    assert_eq!(stored_marker(&mut reader, "ke_new_gate").await, None);
    assert_eq!(stored_revision(&mut reader, "ke_new_gate").await, 1);
    assert_eq!(
        stored_payload(&mut reader, "ke_new_gate").await,
        target_payload
    );
    assert!(revision_rows(&mut reader, "ke_new_gate").await.is_empty());

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn supersede_refusals_change_neither_row() {
    let path = database_path("supersede-refusals");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let studio = store.knowledge(KnowledgeScope::new("studio"));
    let mut reader = second_connection(&path).await;

    for entry_id in ["ke_source", "ke_target", "ke_retired"] {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, entry_id), None)
                .await,
            "seed the served collection",
        );
    }
    expect_ok(
        studio
            .put_knowledge_entry(entry_with("ke_studio", "elsewhere"), None)
            .await,
        "seed the other collection",
    );
    expect_ok(
        supersede(&port, "ke_retired", 1, "ke_target").await,
        "mark the retired entry",
    );

    let source = stored_state(&mut reader, "ke_source").await;
    let target = stored_state(&mut reader, "ke_target").await;
    let retired = stored_state(&mut reader, "ke_retired").await;

    let stale = supersede(&port, "ke_source", 2, "ke_target").await;
    assert_eq!(
        expect_reject(stale, "stale expected revision"),
        SpokeRejectCode::StoredRevisionStale
    );
    let missing = supersede(&port, "ke_absent", 1, "ke_target").await;
    assert_eq!(
        expect_reject(missing, "absent source"),
        SpokeRejectCode::KnowledgeEntryNotFound
    );
    let foreign = supersede(&port, "ke_source", 1, "ke_studio").await;
    assert_eq!(
        expect_reject(foreign, "successor outside the collection"),
        SpokeRejectCode::KnowledgeEntryNotFound
    );
    let itself = supersede(&port, "ke_source", 1, "ke_source").await;
    assert_eq!(
        expect_reject(itself, "self reference"),
        SpokeRejectCode::InvalidInput
    );
    let remark = supersede(&port, "ke_retired", 2, "ke_target").await;
    assert_eq!(
        expect_reject(remark, "already marked source"),
        SpokeRejectCode::InvalidInput
    );
    let retired_target = supersede(&port, "ke_source", 1, "ke_retired").await;
    assert_eq!(
        expect_reject(retired_target, "marked successor"),
        SpokeRejectCode::InvalidInput
    );

    assert_eq!(stored_state(&mut reader, "ke_source").await, source);
    assert_eq!(stored_state(&mut reader, "ke_target").await, target);
    assert_eq!(stored_state(&mut reader, "ke_retired").await, retired);

    expect_ok(
        supersede(&port, "ke_source", 1, "ke_target").await,
        "mark the source",
    );
    let cycle = supersede(&port, "ke_target", 1, "ke_source").await;
    assert_eq!(
        expect_reject(cycle, "cycle-closing successor"),
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(stored_marker(&mut reader, "ke_target").await, None);
    assert_eq!(stored_revision(&mut reader, "ke_target").await, 1);

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn a_superseded_entry_refuses_puts_and_appends() {
    let path = database_path("supersede-writes");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_source",
                "the gate was closed",
                vec![belief("ke_source", "cog_gate")],
            ),
            None,
        )
        .await,
        "create the source",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_target", "the gate is open"), None)
            .await,
        "create the target",
    );
    expect_ok(
        supersede(&port, "ke_source", 1, "ke_target").await,
        "mark the source",
    );
    let marked = stored_state(&mut reader, "ke_source").await;

    let conditional = port
        .put_knowledge_entry(
            cognition_entry(
                "ke_source",
                "rewritten",
                vec![
                    belief("ke_source", "cog_gate"),
                    belief("ke_source", "cog_after"),
                ],
            ),
            Some(2),
        )
        .await;
    assert_eq!(
        expect_reject(conditional, "conditional put of a marked row"),
        SpokeRejectCode::NotAuthorized
    );
    let create = port
        .put_knowledge_entry(entry_with("ke_source", "created again"), None)
        .await;
    assert_eq!(
        expect_reject(create, "create-only put of a marked row"),
        SpokeRejectCode::NotAuthorized
    );

    let mut tx = reader
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin append");
    let appended = append_cognition(
        &mut tx,
        "wren",
        "ke_source",
        2,
        &belief("ke_source", "cog_after"),
    )
    .await;
    assert_eq!(
        expect_reject(appended, "append to a marked carrier"),
        SpokeRejectCode::InvalidInput
    );
    tx.rollback().await.expect("roll back the refused append");

    assert_eq!(
        stored_state(&mut reader, "ke_source").await,
        marked,
        "a refused write changes no row, record or preimage"
    );

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

/// A retired row refuses the put before either anchor gate judges the payload: the embedded put
/// answers the served put's `NOT_AUTHORIZED`, not `SOURCE_ANCHOR_REQUIRED`, for an anchor-less
/// payload at the current revision, and the stored row is untouched.
#[tokio::test]
async fn a_retired_row_refuses_the_put_before_the_anchor_gates() {
    let path = database_path("retired-put-order");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_revoked_fact", "withdraw me"), None)
            .await,
        "create the Fact to revoke",
    );
    expect_ok(
        port.revoke_entry("ke_revoked_fact").await,
        "revoke the Fact",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_superseded_fact", "replace me"), None)
            .await,
        "create the Fact to supersede",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_successor", "the replacement"), None)
            .await,
        "create the successor",
    );
    expect_ok(
        supersede(&port, "ke_superseded_fact", 1, "ke_successor").await,
        "mark the Fact superseded",
    );

    for entry_id in ["ke_revoked_fact", "ke_superseded_fact"] {
        let before = stored_state(&mut reader, entry_id).await;
        let revoked_before = stored_revoked_at(&mut reader, entry_id).await;
        let mut entry = entry_with(entry_id, "anchor-less overwrite");
        entry.source_anchor = None;
        let reject = match port.put_knowledge_entry(entry, Some(2)).await {
            SpokeResult::Ok(value) => panic!("a retired put must be refused, got {value:?}"),
            SpokeResult::Reject(reject) => reject,
        };
        assert_eq!(
            reject.code,
            SpokeRejectCode::NotAuthorized,
            "{entry_id}: a retired row is refused before the anchor gates"
        );
        assert!(
            reject.details.is_none(),
            "{entry_id}: the retired refusal leaks no marker detail"
        );
        assert_eq!(
            stored_state(&mut reader, entry_id).await,
            before,
            "{entry_id}: the refused put changes no row"
        );
        assert_eq!(
            stored_revoked_at(&mut reader, entry_id).await,
            revoked_before,
            "{entry_id}: the refused put changes no revocation marker"
        );
    }

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn a_failed_supersede_leaves_no_marker() {
    let path = database_path("supersede-rollback");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_source", "the gate was closed"), None)
            .await,
        "create the source",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_target", "the gate is open"), None)
            .await,
        "create the target",
    );
    sqlx::query(
        "INSERT INTO knowledge_entry_revisions \
         (collection, entry_id, revision, payload, cognition_head_seq, recorded_at) \
         VALUES ('wren', 'ke_source', 1, '{}', NULL, '2026-11-20T09:00:00.000000000Z')",
    )
    .execute(&mut reader)
    .await
    .expect("seed a contradictory preimage");

    let before = stored_state(&mut reader, "ke_source").await;
    let failed = supersede(&port, "ke_source", 1, "ke_target").await;
    assert_eq!(
        expect_reject(failed, "marking against a contradictory history"),
        SpokeRejectCode::InternalError
    );
    assert_eq!(
        stored_state(&mut reader, "ke_source").await,
        before,
        "the failed marking rolls back"
    );
    assert_eq!(stored_marker(&mut reader, "ke_source").await, None);

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

/// The CAS reads the stored revision column: a payload that disagrees with it is corrupt stored
/// state and refuses before any write, so the marking cannot skip the trigger's preimage.
#[tokio::test]
async fn the_supersede_cas_reads_the_stored_revision_column() {
    let path = database_path("supersede-drift");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_target", "the gate is open"), None)
            .await,
        "create the target",
    );
    let mut drifted = entry_with("ke_drift", "the gate was closed");
    drifted.revision = Some(1);
    let payload = serde_json::to_string(&drifted).expect("entry serializes");
    sqlx::query(
        "INSERT INTO knowledge_entries \
         (collection, entry_id, revision, payload, created_at, updated_at) \
         VALUES ('wren', 'ke_drift', 2, ?, \
                 '2026-11-20T09:00:00.000000000Z', '2026-11-20T09:00:00.000000000Z')",
    )
    .bind(&payload)
    .execute(&mut reader)
    .await
    .expect("seed a drifted row");

    let before = stored_state(&mut reader, "ke_drift").await;
    let refused = supersede(&port, "ke_drift", 1, "ke_target").await;
    assert_eq!(
        expect_reject(refused, "stored revision column and payload disagree"),
        SpokeRejectCode::InternalError
    );
    assert_eq!(
        stored_state(&mut reader, "ke_drift").await,
        before,
        "a refused marking changes nothing"
    );
    assert_eq!(stored_marker(&mut reader, "ke_drift").await, None);
    assert_eq!(
        stored_revision(&mut reader, "ke_drift").await,
        2,
        "the column stays as stored"
    );
    assert!(
        revision_rows(&mut reader, "ke_drift").await.is_empty(),
        "the refused marking saves no preimage"
    );

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn default_reads_and_the_list_hide_a_superseded_entry() {
    let path = database_path("supersede-visibility");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_alpha", "north gate"), None)
            .await,
        "seed the live successor",
    );
    expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_mid",
                "old north gate notes",
                vec![belief("ke_mid", "cog_mid")],
            ),
            None,
        )
        .await,
        "seed the superseded entry",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_zulu", "mill lane"), None)
            .await,
        "seed the later entry",
    );
    expect_ok(
        supersede(&port, "ke_mid", 1, "ke_alpha").await,
        "mark the middle entry superseded",
    );

    match port.get_knowledge_entry("ke_mid").await {
        SpokeResult::Ok(value) => {
            panic!("default read of a superseded entry returned {value:?}")
        }
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
            assert_eq!(
                reject.message,
                "no knowledge entry ke_mid in collection wren"
            );
            assert!(reject.details.is_none());
        }
    }

    let listed = expect_ok(port.list_entries().await, "list with one marked entry");
    let ids: Vec<&str> = listed.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(ids, ["ke_alpha", "ke_zulu"]);
    assert_eq!(record_ids(&listed[0]), Vec::<String>::new());
    assert_eq!(
        expect_ok(
            port.get_knowledge_entry("ke_alpha").await,
            "live entry read"
        )
        .revision,
        Some(1)
    );
    assert_eq!(
        summary_of(&expect_ok(
            port.get_knowledge_entry("ke_alpha").await,
            "live entry read"
        )),
        Some("north gate")
    );

    let mut tx = reader.begin().await.expect("begin read");
    let shared = expect_ok(
        mindcore_sqlite::list_entries_in(&mut tx, "wren").await,
        "shared list projection",
    );
    tx.commit().await.expect("commit read");
    assert_eq!(
        shared
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec!["ke_alpha", "ke_zulu"]
    );
    let header = mindcore_sqlite::read_carrier_header(&mut reader, "wren", "ke_mid").await;
    assert_eq!(
        expect_reject(header, "carrier header of a superseded entry"),
        SpokeRejectCode::KnowledgeEntryNotFound
    );
    let live = expect_ok(
        mindcore_sqlite::read_carrier_header(&mut reader, "wren", "ke_alpha").await,
        "carrier header of a live entry",
    );
    assert_eq!(live.revision, 1);

    let replayed = expect_ok(
        port.get_entry_at_revision("ke_mid", 1).await,
        "replay of the superseded entry",
    );
    assert_eq!(summary_of(&replayed), Some("old north gate notes"));
    assert_eq!(record_ids(&replayed), vec!["cog_mid"]);

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn the_explicit_read_returns_a_superseded_entry_with_its_marker() {
    let path = database_path("supersede-explicit");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_alpha", "north gate"), None)
            .await,
        "seed the live successor",
    );
    expect_ok(
        port.put_knowledge_entry(
            cognition_entry(
                "ke_mid",
                "old north gate notes",
                vec![belief("ke_mid", "cog_mid")],
            ),
            None,
        )
        .await,
        "seed the superseded entry",
    );
    expect_ok(
        supersede(&port, "ke_mid", 1, "ke_alpha").await,
        "mark the middle entry superseded",
    );

    let marked = expect_ok(
        port.get_entry_including_superseded("ke_mid").await,
        "explicit read of a superseded entry",
    );
    assert_eq!(marked.superseded_by.as_deref(), Some("ke_alpha"));
    assert_eq!(marked.entry.revision, Some(2));
    assert_eq!(summary_of(&marked.entry), Some("old north gate notes"));
    assert_eq!(
        record_ids(&marked.entry),
        vec!["cog_mid"],
        "the explicit read projects the stored records"
    );

    let live = expect_ok(
        port.get_entry_including_superseded("ke_alpha").await,
        "explicit read of a live entry",
    );
    assert_eq!(live.superseded_by, None);
    assert_eq!(live.entry.revision, Some(1));

    match port.get_entry_including_superseded("ke_absent").await {
        SpokeResult::Ok(value) => panic!("explicit read of a missing entry returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
            assert_eq!(
                reject.message,
                "no knowledge entry ke_absent in collection wren"
            );
            assert!(reject.details.is_none());
        }
    }

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn an_adoption_anchor_resolves_to_the_first_live_successor() {
    let path = database_path("supersede-anchor");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    for entry_id in ["ke_stage_one", "ke_stage_two", "ke_stage_three"] {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, entry_id), None)
                .await,
            "seed the chain",
        );
    }
    expect_ok(
        supersede(&port, "ke_stage_one", 1, "ke_stage_two").await,
        "retire the first stage",
    );
    expect_ok(
        supersede(&port, "ke_stage_two", 1, "ke_stage_three").await,
        "retire the second stage",
    );

    let one_hop = adopted_entry("ke_mine_one_hop", "ke_stage_two", 1);
    assert_eq!(
        expect_ok(
            port.resolve_adoption_anchor(&one_hop).await,
            "an anchor one hop from a live entry"
        ),
        "ke_stage_three"
    );
    let two_hops = adopted_entry("ke_mine_two_hops", "ke_stage_one", 1);
    assert_eq!(
        expect_ok(
            port.resolve_adoption_anchor(&two_hops).await,
            "an anchor two hops from a live entry"
        ),
        "ke_stage_three"
    );
    let versioned = adopted_entry("ke_mine_versioned", "ke_stage_one", 3);
    assert_eq!(
        expect_ok(
            port.resolve_adoption_anchor(&versioned).await,
            "a later-revision anchor two hops from a live entry"
        ),
        "ke_stage_three"
    );
    let current = adopted_entry("ke_mine_current", "ke_stage_three", 1);
    assert_eq!(
        expect_ok(
            port.resolve_adoption_anchor(&current).await,
            "an anchor already on a live entry"
        ),
        "ke_stage_three"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn an_unresolvable_adoption_anchor_answers_one_absence() {
    let path = database_path("supersede-anchor-absence");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_chain", "a retired entry"), None)
            .await,
        "seed the retired entry",
    );
    expect_ok(
        port.put_knowledge_entry(private_entry("ke_private", "mira's private notes"), None)
            .await,
        "seed the owner-private entry",
    );
    expect_ok(
        supersede(&port, "ke_chain", 1, "ke_private").await,
        "retire the entry behind a private successor",
    );

    for (anchored_id, source, absence) in [
        ("ke_mine_gone", "ke_gone", "ke_gone"),
        ("ke_mine_hidden_start", "ke_private", "ke_private"),
        ("ke_mine_hidden_hop", "ke_chain", "ke_chain"),
    ] {
        let anchored = adopted_entry(anchored_id, source, 1);
        match port.resolve_adoption_anchor(&anchored).await {
            SpokeResult::Ok(resolved) => {
                panic!("an unresolvable anchor answered {resolved}")
            }
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
                assert_eq!(
                    reject.message,
                    format!("no knowledge entry {absence} in collection wren"),
                    "the absence is keyed to the hop the anchor names"
                );
                assert!(
                    reject.details.is_none(),
                    "one generic absence carries no chain"
                );
            }
        }
    }

    let anonymous = entry_with("ke_mine_anonymous", "no anchor");
    assert_eq!(
        expect_reject(
            port.resolve_adoption_anchor(&anonymous).await,
            "an entry without an adoption anchor"
        ),
        SpokeRejectCode::InvalidInput
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn a_local_put_preserves_a_stored_adoption_anchor_or_refuses() {
    let path = database_path("put-anchor-gate");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    let created = adopted_entry("ke_mine", "ke_shared_north_gate", 1);
    // The copy is created on the adoption path; a public create of the same payload is refused
    // below, because a payload anchor on a create grants no exemption.
    let stored = expect_ok(
        port.write_adopted_entry(created).await,
        "create the adopted copy on the internal seam",
    );
    assert_eq!(stored.revision, Some(1));
    let before = stored_state(&mut reader, "ke_mine").await;

    for (submitted, context) in [
        (
            adopted_elsewhere("ke_mine", "ke_shared_north_gate", 1),
            "another source scope",
        ),
        (
            adopted_entry("ke_mine", "ke_shared_north_gate", 2),
            "another source revision",
        ),
        (
            adopted_entry("ke_mine", "ke_shared_other_gate", 1),
            "another source entry",
        ),
        (entry_with("ke_mine", "an adopted copy"), "a dropped anchor"),
    ] {
        match port.put_knowledge_entry(submitted, Some(1)).await {
            SpokeResult::Ok(written) => {
                panic!("{context}: a put over a stored anchor was accepted with {written:?}")
            }
            SpokeResult::Reject(reject) => {
                assert_eq!(
                    reject.code,
                    SpokeRejectCode::AdoptionAnchorImmutable,
                    "{context}"
                );
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("entry_id")),
                    Some(&json!("ke_mine")),
                    "{context}: the refusal names the destination entry"
                );
            }
        }
        assert_eq!(
            stored_state(&mut reader, "ke_mine").await,
            before,
            "{context}: a refused put leaves the row byte-identical"
        );
    }

    let mut identical = adopted_entry("ke_mine", "ke_shared_north_gate", 1);
    identical.body.summary = Some("the same anchor, edited".to_string());
    let updated = expect_ok(
        port.put_knowledge_entry(identical, Some(1)).await,
        "an anchor-less update over the stored copy passes",
    );
    assert_eq!(updated.revision, Some(2));
    assert_eq!(summary_of(&updated), Some("the same anchor, edited"));
    assert!(
        updated.source_anchor.is_none(),
        "the copy's source anchor stays unset on the update"
    );
    assert_eq!(
        adoption_anchor_json(&updated),
        adoption_anchor_json(&stored),
        "the update keeps the stored adoption anchor"
    );

    let mut plain = entry_with("ke_plain", "never adopted");
    plain.body.summary = Some("a plain entry".to_string());
    expect_ok(
        port.put_knowledge_entry(plain, None).await,
        "create an anchored regular Fact",
    );
    let mut plain_update = entry_with("ke_plain", "still never adopted");
    plain_update.body.summary = Some("a plain entry, edited".to_string());
    let rewritten = expect_ok(
        port.put_knowledge_entry(plain_update, Some(1)).await,
        "an anchored regular Fact updates without taking an adoption anchor",
    );
    assert!(rewritten.adoption_anchor.is_none());

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn a_cycle_in_stored_markers_is_a_storage_failure() {
    let path = database_path("supersede-cycle");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    for entry_id in ["ke_cycle_a", "ke_cycle_b"] {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, entry_id), None)
                .await,
            "seed the cyclic pair",
        );
    }
    for (entry_id, successor) in [("ke_cycle_a", "ke_cycle_b"), ("ke_cycle_b", "ke_cycle_a")] {
        sqlx::query(
            "UPDATE knowledge_entries SET superseded_by = ? \
             WHERE collection = 'wren' AND entry_id = ?",
        )
        .bind(successor)
        .bind(entry_id)
        .execute(&mut reader)
        .await
        .expect("seed the cyclic marker");
    }
    let anchored = adopted_entry("ke_mine_cycle", "ke_cycle_a", 1);
    match port.resolve_adoption_anchor(&anchored).await {
        SpokeResult::Ok(resolved) => panic!("a cyclic chain answered {resolved}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("cycle"),
                "the failure names the cycle: {}",
                reject.message
            );
        }
    }

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

#[tokio::test]
async fn the_list_bound_counts_live_rows() {
    let path = database_path("supersede-bound");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    let mut tx = reader
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin seed");
    for index in 0..SERVED_KNOWLEDGE_LIST_LIMIT {
        expect_ok(
            write_entry(
                &mut tx,
                "wren",
                entry_with(&format!("ke_{index:04}"), "seeded"),
                None,
            )
            .await,
            "seed a live entry",
        );
    }
    tx.commit().await.expect("commit seed");

    expect_ok(
        supersede(&port, "ke_0000", 1, "ke_0001").await,
        "retire the first stored row",
    );
    let listed = expect_ok(
        port.list_entries().await,
        "a collection at the bound with one marked row",
    );
    assert_eq!(
        listed.len(),
        SERVED_KNOWLEDGE_LIST_LIMIT - 1,
        "the list serves the live entries only"
    );
    assert_eq!(listed[0].entry_id, "ke_0001", "the order is unchanged");

    let mut tx = reader
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin seed");
    expect_ok(
        write_entry(
            &mut tx,
            "wren",
            entry_with("ke_refill", "one live row into the freed budget"),
            None,
        )
        .await,
        "seed a live row into the freed budget",
    );
    tx.commit().await.expect("commit seed");
    let listed = expect_ok(
        port.list_entries().await,
        "stored rows past the bound with the live set at it",
    );
    assert_eq!(
        listed.len(),
        SERVED_KNOWLEDGE_LIST_LIMIT,
        "a retired row does not consume the budget"
    );
    assert_eq!(
        listed.last().map(|entry| entry.entry_id.as_str()),
        Some("ke_refill"),
        "the order is unchanged"
    );

    let mut tx = reader
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin seed");
    expect_ok(
        write_entry(
            &mut tx,
            "wren",
            entry_with("ke_over", "one live row past the bound"),
            None,
        )
        .await,
        "seed one live row past the bound",
    );
    tx.commit().await.expect("commit seed");
    let refused = match port.list_entries().await {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(listed) => panic!(
            "a live set one row past the bound must refuse the list, not serve {} entries",
            listed.len()
        ),
    };
    assert_eq!(refused.code, SpokeRejectCode::InternalError);
    let details = refused
        .details
        .as_ref()
        .expect("the over-bound refusal carries its class");
    assert_eq!(
        details.get("reason").and_then(Value::as_str),
        Some("COLLECTION_OVER_CAPACITY"),
        "the local face classifies capacity apart from a storage fault: {refused:?}"
    );
    assert_eq!(
        details.get("limit"),
        Some(&Value::from(SERVED_KNOWLEDGE_LIST_LIMIT)),
        "the refusal names the bound it crossed: {refused:?}"
    );

    store.close().await;
    reader.close().await.expect("close the test connection");
    remove_database(&path);
}

/// The marker's foreign key itself: a successor must exist in the same collection, and a
/// referenced successor cannot be deleted. Removing the key or making it cascade fails this test.
#[tokio::test]
async fn the_marker_foreign_key_binds_successors_to_the_same_collection() {
    let path = database_path("supersede-foreign-key");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));
    let studio = store.knowledge(KnowledgeScope::new("studio"));
    let mut enforcing = foreign_keys_connection(&path).await;

    for entry_id in ["ke_source", "ke_target"] {
        expect_ok(
            port.put_knowledge_entry(entry_with(entry_id, entry_id), None)
                .await,
            "seed the served collection",
        );
    }
    expect_ok(
        studio
            .put_knowledge_entry(entry_with("ke_studio", "elsewhere"), None)
            .await,
        "seed the other collection",
    );

    let foreign = sqlx::query(
        "UPDATE knowledge_entries SET superseded_by = 'ke_studio' \
         WHERE collection = 'wren' AND entry_id = 'ke_source'",
    )
    .execute(&mut enforcing)
    .await
    .expect_err("a cross-collection successor violates the foreign key");
    assert!(
        foreign
            .as_database_error()
            .is_some_and(|error| error.is_foreign_key_violation()),
        "{foreign}"
    );
    assert_eq!(stored_marker(&mut enforcing, "ke_source").await, None);

    expect_ok(
        supersede(&port, "ke_source", 1, "ke_target").await,
        "mark the source",
    );
    let deleted = sqlx::query(
        "DELETE FROM knowledge_entries WHERE collection = 'wren' AND entry_id = 'ke_target'",
    )
    .execute(&mut enforcing)
    .await
    .expect_err("deleting a referenced successor violates the foreign key");
    assert!(
        deleted
            .as_database_error()
            .is_some_and(|error| error.is_foreign_key_violation()),
        "{deleted}"
    );
    assert_eq!(
        stored_marker(&mut enforcing, "ke_source").await.as_deref(),
        Some("ke_target")
    );
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries \
         WHERE collection = 'wren' AND entry_id IN ('ke_source', 'ke_target')",
    )
    .fetch_one(&mut enforcing)
    .await
    .expect("both rows survive");
    assert_eq!(rows, 2);

    enforcing.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

async fn stored_row<'e, E>(executor: E, collection: &str, entry_id: &str) -> (i64, String)
where
    E: sqlx::Executor<'e, Database = Sqlite>,
{
    sqlx::query_as(
        "SELECT revision, payload FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(executor)
    .await
    .expect("stored row")
}

fn adoption_anchor_json(entry: &KnowledgeEntry) -> Value {
    serde_json::to_value(
        entry
            .adoption_anchor
            .as_ref()
            .expect("the adopted copy carries its anchor"),
    )
    .expect("anchor serializes")
}

fn anchor_source_revision(entry: &KnowledgeEntry) -> Option<u64> {
    adoption_anchor_json(entry)["source_revision"].as_u64()
}

/// A fixed instant, so a copy that inherited its source's timestamps would show one.
fn instant(text: &str) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(text)
        .expect("valid instant")
        .with_timezone(&Utc)
}

fn expect_source_absent(result: SpokeResult<AdoptionOutcome>, context: &str) {
    match result {
        SpokeResult::Ok(outcome) => panic!("{context}: unexpectedly adopted {outcome:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::NotFound, "{context}");
            assert_eq!(
                reject.message, "source knowledge entry not found",
                "{context}"
            );
            assert!(
                reject.details.is_none(),
                "{context}: a generic absence carries no details"
            );
        }
    }
}

#[tokio::test]
async fn adoption_writes_one_anchored_copy_and_returns_it_on_repeat() {
    let path = database_path("adopt-repeat");
    let store = MindStore::open(&path).await.expect("open store");
    let src = store.knowledge(KnowledgeScope::new("shared"));
    let mut reader = second_connection(&path).await;

    let shared_id = "ke_shared_north_gate";
    let mut shared = cognition_entry(
        shared_id,
        "The north gate is shut after dusk.",
        vec![belief(shared_id, "cog_shared_gate")],
    );
    shared.created_at = Some(instant("2026-11-01T09:00:00Z"));
    shared.updated_at = Some(Shared3(instant("2026-11-02T09:00:00Z")));
    shared.source_anchor = Some(
        serde_json::from_value(json!({
            "schema_version": 1,
            "source_id": "notes/north-gate.md",
            "label": "the gate log",
            "extensions": {"mindcore": {}},
        }))
        .expect("source anchor fixture parses"),
    );
    let seeded = expect_ok(
        src.put_knowledge_entry(shared.clone(), None).await,
        "seed the shared source",
    );
    assert!(
        seeded.created_at.is_some() && seeded.updated_at.is_some(),
        "the source carries both timestamps, so the copy's cleared ones mean something"
    );
    assert!(
        seeded.source_anchor.is_some(),
        "the source carries an ordinary provenance anchor, so the copy's cleared one means something"
    );
    let source_before = stored_row(&mut reader, "shared", shared_id).await;

    let destination_id = "ke_wren_north_gate";
    let created = match expect_ok(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            shared_id,
            destination_id,
            1,
        )
        .await,
        "first adoption",
    ) {
        AdoptionOutcome::Created(created) => created,
        other => panic!("the first adoption must create the copy, got {other:?}"),
    };
    assert_eq!(created.entry_id, destination_id);
    assert_eq!(created.revision, Some(1));
    assert_eq!(created.created_at, None);
    assert!(created.updated_at.is_none());
    assert_eq!(created.entry_type, shared.entry_type);
    assert_eq!(created.status, shared.status);
    let anchor = adoption_anchor_json(&created);
    assert_eq!(anchor["source_scope_id"], json!(SHARED_SCOPE));
    assert_eq!(anchor["source_entry_id"], json!(shared_id));
    assert_eq!(anchor_source_revision(&created), Some(1));
    assert!(
        created.source_anchor.is_none(),
        "the copy leaves the ordinary provenance pointer to its own writes"
    );
    assert!(
        module_of(&created).is_none(),
        "the copy drops the cognition module instead of keeping an emptied envelope"
    );

    assert_eq!(
        stored_row(&mut reader, "shared", shared_id).await,
        source_before
    );

    let mut advanced = shared;
    advanced.body.summary = Some("The north gate reopens at dawn.".to_string());
    let advanced = expect_ok(
        src.put_knowledge_entry(advanced, Some(1)).await,
        "advance the source",
    );
    assert_eq!(advanced.revision, Some(2));

    let repeat = match expect_ok(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            shared_id,
            destination_id,
            1,
        )
        .await,
        "repeat at the adopted revision",
    ) {
        AdoptionOutcome::AlreadyPresent(existing) => existing,
        other => panic!("a repeat at the adopted revision must return the copy, got {other:?}"),
    };
    assert_eq!(as_json(&repeat), as_json(&created));
    assert_eq!(anchor_source_revision(&repeat), Some(1));
    match adopt_knowledge_entry(
        &src,
        &adoption_destination(&store, "wren"),
        SHARED_SCOPE,
        shared_id,
        destination_id,
        2,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::RevisionConflict,
                "a request naming the advanced source revision rather than the adopted one"
            );
            assert_eq!(
                reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("adopted_revision"))
                    .and_then(Value::as_u64),
                Some(1),
                "the conflict names the revision the copy was adopted at"
            );
        }
        other => panic!("a newer request must not be answered by an older copy, got {other:?}"),
    }

    assert_eq!(
        expect_reject(
            adopt_knowledge_entry(
                &src,
                &adoption_destination(&store, "wren"),
                SHARED_SCOPE,
                shared_id,
                destination_id,
                3
            )
            .await,
            "a request naming neither revision",
        ),
        SpokeRejectCode::RevisionConflict
    );

    assert_eq!(stored_row(&mut reader, "wren", destination_id).await.0, 1);
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind(destination_id)
    .fetch_one(&mut reader)
    .await
    .expect("destination row count");
    assert_eq!(rows, 1);

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn adoption_answers_generic_absence_when_the_adopted_source_is_superseded() {
    let path = database_path("adopt-superseded-source");
    let store = MindStore::open(&path).await.expect("open store");
    let src = store.knowledge(KnowledgeScope::new("shared"));
    let dst = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    let shared_id = "ke_shared_gate";
    expect_ok(
        src.put_knowledge_entry(entry_with(shared_id, "shut after dusk"), None)
            .await,
        "seed the source",
    );
    let adopted = match expect_ok(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            shared_id,
            shared_id,
            1,
        )
        .await,
        "first adoption",
    ) {
        AdoptionOutcome::Created(created) => created,
        other => panic!("the first adoption must create the copy, got {other:?}"),
    };

    expect_ok(
        src.put_knowledge_entry(entry_with("ke_shared_successor", "open again"), None)
            .await,
        "seed the successor",
    );
    expect_ok(
        supersede(&src, shared_id, 1, "ke_shared_successor").await,
        "mark the source superseded",
    );
    let copy_before = stored_row(&mut reader, "wren", shared_id).await;

    expect_source_absent(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            shared_id,
            shared_id,
            1,
        )
        .await,
        "a repeat whose source turned superseded",
    );
    assert_eq!(
        stored_row(&mut reader, "wren", shared_id).await,
        copy_before,
        "the refused repeat leaves the adopted copy untouched"
    );
    assert_eq!(
        as_json(&expect_ok(
            dst.get_knowledge_entry(shared_id).await,
            "read the adopted copy back"
        )),
        as_json(&adopted)
    );

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn adoption_answers_one_generic_absence_for_missing_private_and_superseded_sources() {
    let path = database_path("adopt-absence");
    let store = MindStore::open(&path).await.expect("open store");
    let src = store.knowledge(KnowledgeScope::new("shared"));
    let dst = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_source_absent(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            "ke_absent",
            "ke_absent",
            1,
        )
        .await,
        "a missing source",
    );

    expect_ok(
        src.put_knowledge_entry(private_entry("ke_private", "wren only"), None)
            .await,
        "seed an owner-private source",
    );
    expect_source_absent(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            "ke_private",
            "ke_private",
            1,
        )
        .await,
        "an owner-private source",
    );

    for entry_id in ["ke_stage_one", "ke_stage_two"] {
        expect_ok(
            src.put_knowledge_entry(entry_with(entry_id, entry_id), None)
                .await,
            "seed the supersede pair",
        );
    }
    expect_ok(
        supersede(&src, "ke_stage_one", 1, "ke_stage_two").await,
        "mark the source superseded",
    );
    let superseded_before = stored_row(&mut reader, "shared", "ke_stage_one").await;
    expect_source_absent(
        adopt_knowledge_entry(
            &src,
            &adoption_destination(&store, "wren"),
            SHARED_SCOPE,
            "ke_stage_one",
            "ke_stage_one",
            1,
        )
        .await,
        "a superseded source",
    );
    assert_eq!(
        stored_row(&mut reader, "shared", "ke_stage_one").await,
        superseded_before,
        "a refused adoption writes nothing"
    );

    assert!(
        expect_ok(dst.list_entries().await, "list the destination").is_empty(),
        "no refusal claims the destination slot"
    );

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn adoption_never_overwrites_a_destination_occupant_or_adopts_a_stale_revision() {
    let path = database_path("adopt-collision");
    let store = MindStore::open(&path).await.expect("open store");
    let src = store.knowledge(KnowledgeScope::new("shared"));
    let dst = store.knowledge(KnowledgeScope::new("wren"));
    let reader = second_connection(&path).await;

    expect_ok(
        src.put_knowledge_entry(entry_with("ke_shared_gate", "shared fact"), None)
            .await,
        "seed the source",
    );

    let occupant = expect_ok(
        dst.put_knowledge_entry(entry_with("ke_shared_gate", "wren's own note"), None)
            .await,
        "seed an unrelated occupant",
    );
    match adopt_knowledge_entry(
        &src,
        &adoption_destination(&store, "wren"),
        SHARED_SCOPE,
        "ke_shared_gate",
        "ke_shared_gate",
        1,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::RevisionConflict,
                "an unrelated occupant"
            );
            assert!(
                reject.details.is_none(),
                "only a stale copy names the revision it was adopted at"
            );
        }
        other => panic!("an unrelated occupant must refuse the adoption, got {other:?}"),
    }
    assert_eq!(
        as_json(&expect_ok(
            dst.get_knowledge_entry("ke_shared_gate").await,
            "read the occupant back"
        )),
        as_json(&occupant)
    );

    expect_ok(
        src.put_knowledge_entry(entry_with("ke_other_scope_gate", "shared fact"), None)
            .await,
        "seed the other-scope source",
    );
    // An adopted-copy create is an adoption-path write, not a public put.
    let elsewhere = expect_ok(
        dst.write_adopted_entry(adopted_elsewhere(
            "ke_other_scope_gate",
            "ke_other_scope_gate",
            1,
        ))
        .await,
        "seed an occupant anchored to another source scope",
    );
    assert_eq!(
        expect_reject(
            adopt_knowledge_entry(
                &src,
                &adoption_destination(&store, "wren"),
                SHARED_SCOPE,
                "ke_other_scope_gate",
                "ke_other_scope_gate",
                1
            )
            .await,
            "an occupant anchored to another source scope",
        ),
        SpokeRejectCode::RevisionConflict
    );
    assert_eq!(
        as_json(&expect_ok(
            dst.get_knowledge_entry("ke_other_scope_gate").await,
            "read the other-scope occupant back"
        )),
        as_json(&elsewhere)
    );

    expect_ok(
        src.put_knowledge_entry(entry_with("ke_fresh_gate", "shared fact"), None)
            .await,
        "seed a fresh source",
    );
    assert_eq!(
        expect_reject(
            adopt_knowledge_entry(
                &src,
                &adoption_destination(&store, "wren"),
                SHARED_SCOPE,
                "ke_fresh_gate",
                "ke_fresh_gate",
                5
            )
            .await,
            "a stale expected revision",
        ),
        SpokeRejectCode::RevisionConflict
    );
    assert_eq!(
        expect_reject(
            dst.get_knowledge_entry("ke_fresh_gate").await,
            "the refused slot stays empty",
        ),
        SpokeRejectCode::KnowledgeEntryNotFound
    );

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn adoption_answers_occupancy_for_a_superseded_destination_occupant() {
    let path = database_path("adopt-superseded-occupant");
    let store = MindStore::open(&path).await.expect("open store");
    let src = store.knowledge(KnowledgeScope::new("shared"));
    let dst = store.knowledge(KnowledgeScope::new("wren"));
    let mut reader = second_connection(&path).await;

    expect_ok(
        src.put_knowledge_entry(entry_with("ke_shared_gate", "shared fact"), None)
            .await,
        "seed the source",
    );
    for entry_id in ["ke_shared_gate", "ke_wren_successor"] {
        expect_ok(
            dst.put_knowledge_entry(entry_with(entry_id, entry_id), None)
                .await,
            "seed the wren occupant pair",
        );
    }
    expect_ok(
        supersede(&dst, "ke_shared_gate", 1, "ke_wren_successor").await,
        "mark the wren occupant superseded",
    );
    let occupant_before = stored_state(&mut reader, "ke_shared_gate").await;

    match adopt_knowledge_entry(
        &src,
        &adoption_destination(&store, "wren"),
        SHARED_SCOPE,
        "ke_shared_gate",
        "ke_shared_gate",
        1,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
            assert_eq!(
                reject.message, "knowledge entry ke_shared_gate already exists",
                "the occupancy refusal carries no supersede diagnostic"
            );
            assert!(reject.details.is_none());
        }
        other => panic!("a superseded occupant must refuse the adoption, got {other:?}"),
    }
    assert_eq!(
        stored_state(&mut reader, "ke_shared_gate").await,
        occupant_before,
        "the superseded occupant keeps its marker, payload, revision, preimages and records"
    );

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn adoption_drops_a_cognition_module_the_copy_would_not_accept() {
    let path = database_path("adopt-invalid-copy");
    let store = MindStore::open(&path).await.expect("open store");
    let dst = store.knowledge(KnowledgeScope::new("wren"));

    let mut broken = cognition_entry("ke_broken_carrier", "shared fact", Vec::new());
    broken.revision = Some(1);
    let Some(KnowledgeEntryModulesValue::Object(module)) =
        broken.modules.get_mut(&cognition_module_key())
    else {
        panic!("the fixture entry carries an object cognition module")
    };
    module.insert("records".to_string(), Value::Null);
    let src = FixedSource(broken);

    let created = match adopt_knowledge_entry(
        &src,
        &adoption_destination(&store, "wren"),
        SHARED_SCOPE,
        "ke_broken_carrier",
        "ke_mine_carrier",
        1,
    )
    .await
    {
        SpokeResult::Ok(AdoptionOutcome::Created(created)) => created,
        other => panic!("the cognition module is dropped before the write, got {other:?}"),
    };
    assert!(
        module_of(&created).is_none(),
        "neither `null` nor `[]` lands in the non-array slot the source carries"
    );
    assert_eq!(
        module_of(&expect_ok(
            dst.get_knowledge_entry("ke_mine_carrier").await,
            "read the copy back"
        )),
        None,
        "the stored copy carries no cognition module either"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn adoption_propagates_a_destination_refusal_that_names_no_occupant() {
    let mut source = entry_with("ke_shared_gate", "shut after dusk");
    source.revision = Some(1);
    let src = FixedSource(source);
    let dst = RefusingDestination {
        message: "the copy's canonical name is not a wire name",
    };

    match adopt_knowledge_entry(
        &src,
        &dst,
        SHARED_SCOPE,
        "ke_shared_gate",
        "ke_mine_gate",
        1,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "a validation refusal is not an occupancy conflict"
            );
            assert_eq!(
                reject.message, dst.message,
                "the destination's own wording survives"
            );
            assert!(
                reject.details.is_none(),
                "an unstructured refusal gains no adopted_revision or superseded_by detail"
            );
        }
        other => panic!("a refused create must refuse the adoption, got {other:?}"),
    }
}

/// A destination port whose empty slot refuses every create with one unstructured
/// `InvalidInput`: the shape a destination adapter raises for a copy it considers invalid, which
/// the adoption must forward rather than read as an occupancy.
struct RefusingDestination {
    message: &'static str,
}

#[async_trait]
impl KnowledgeEntryPort for RefusingDestination {
    async fn get_knowledge_entry(&self, _entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        spoke_reject(
            SpokeRejectCode::KnowledgeEntryNotFound,
            "knowledge entry not found",
            None,
        )
    }

    async fn put_knowledge_entry(
        &self,
        _entry: KnowledgeEntry,
        _expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        spoke_reject(SpokeRejectCode::InvalidInput, self.message, None)
    }
}

/// The adoption seam: the copy is created on this destination's internal write, never the
/// public Fact put gate.
#[async_trait::async_trait]
impl AdoptionWritePort for RefusingDestination {
    async fn write_adopted_entry(&self, entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry> {
        self.put_knowledge_entry(entry, None).await
    }
}

/// A source port answering one fixed entry: a stored row is read back with
/// `modules.cognition.records` projected from its record rows, so only a double can hand adoption a
/// non-array member.
struct FixedSource(KnowledgeEntry);

#[async_trait]
impl KnowledgeEntryPort for FixedSource {
    async fn get_knowledge_entry(&self, _entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        SpokeResult::Ok(self.0.clone())
    }

    async fn put_knowledge_entry(
        &self,
        _entry: KnowledgeEntry,
        _expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        panic!("the source is only ever read")
    }
}

/// A destination port that parks its first absent slot read until its peer has made the same read,
/// so both adoptions observe the empty slot before either can write. Later reads — the
/// create-conflict re-read among them — pass straight through.
///
/// The two ports share one two-party [`Barrier`]: a party that already arrived is never counted
/// twice, so repolling one future cannot stand in for the missing peer and release it early.
/// shortcut: a side that never reaches its first absent read leaves the join pending; upgrade:
/// add a timeout if this test ever hangs in CI.
struct GatedDestination {
    inner: ScopedKnowledgeStore,
    /// The adoption path writes through `write_entry`, not the Fact put seam.
    connection: ConnectionHandle,
    collection: String,
    first_absent: Arc<Barrier>,
    saw_empty: AtomicBool,
}

impl GatedDestination {
    fn new(
        inner: ScopedKnowledgeStore,
        connection: ConnectionHandle,
        collection: &str,
        first_absent: Arc<Barrier>,
    ) -> Self {
        Self {
            inner,
            connection,
            collection: collection.to_string(),
            first_absent,
            saw_empty: AtomicBool::new(false),
        }
    }

    /// Whether this port has already observed the empty slot.
    fn observed_absent(&self) -> bool {
        self.saw_empty.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl KnowledgeEntryPort for GatedDestination {
    async fn get_knowledge_entry(&self, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        let read = self.inner.get_knowledge_entry(entry_id).await;
        let absent = matches!(
            &read,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound
        );
        if absent && !self.saw_empty.swap(true, Ordering::SeqCst) {
            self.first_absent.wait().await;
        }
        read
    }

    async fn put_knowledge_entry(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => {
                return spoke_reject(SpokeRejectCode::InternalError, "begin failed", None);
            }
        };
        let mut tx = match lease.begin_with("BEGIN IMMEDIATE").await {
            Ok(tx) => tx,
            Err(_) => {
                return spoke_reject(SpokeRejectCode::InternalError, "begin failed", None);
            }
        };
        let written =
            match write_entry(&mut tx, &self.collection, entry, expected_base_revision).await {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(written),
            Err(_) => spoke_reject(SpokeRejectCode::InternalError, "commit failed", None),
        }
    }
}

/// The adoption seam: the copy is created on this destination's internal write, never the
/// public Fact put gate.
#[async_trait::async_trait]
impl AdoptionWritePort for GatedDestination {
    async fn write_adopted_entry(&self, entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry> {
        self.put_knowledge_entry(entry, None).await
    }
}

#[tokio::test]
async fn two_handles_adopt_one_copy_and_agree_on_it() {
    let path = database_path("adopt-cross-handle");
    // One process owns this file once: the two handles are ports and connection clones over that
    // one owner, and the test connection beside them is raw SQLx, outside cooperative ownership.
    let store = MindStore::open(&path).await.expect("open store");
    let left_src = store.knowledge(KnowledgeScope::new("shared"));
    let right_src = store.knowledge(KnowledgeScope::new("shared"));
    let left_dst = store.knowledge(KnowledgeScope::new("wren"));
    let right_dst = store.knowledge(KnowledgeScope::new("wren"));
    let first_absent = Arc::new(Barrier::new(2));
    let left_gated = GatedDestination::new(
        store.knowledge(KnowledgeScope::new("wren")),
        store.connection(),
        "wren",
        Arc::clone(&first_absent),
    );
    let right_gated = GatedDestination::new(
        store.knowledge(KnowledgeScope::new("wren")),
        store.connection(),
        "wren",
        first_absent,
    );
    let mut reader = second_connection(&path).await;

    let shared_id = "ke_shared_gate";
    expect_ok(
        left_src
            .put_knowledge_entry(entry_with(shared_id, "shut after dusk"), None)
            .await,
        "seed the source",
    );

    let (left, right) = tokio::join!(
        adopt_knowledge_entry(
            &left_src,
            &left_gated,
            SHARED_SCOPE,
            shared_id,
            shared_id,
            1
        ),
        adopt_knowledge_entry(
            &right_src,
            &right_gated,
            SHARED_SCOPE,
            shared_id,
            shared_id,
            1
        ),
    );
    assert!(
        left_gated.observed_absent() && right_gated.observed_absent(),
        "both adoptions must have read the destination slot as empty"
    );
    let (created, present) = match (
        expect_ok(left, "left adoption"),
        expect_ok(right, "right adoption"),
    ) {
        (AdoptionOutcome::Created(created), AdoptionOutcome::AlreadyPresent(present))
        | (AdoptionOutcome::AlreadyPresent(present), AdoptionOutcome::Created(created)) => {
            (created, present)
        }
        other => panic!("exactly one concurrent adoption must create, got {other:?}"),
    };
    assert_eq!(as_json(&created), as_json(&present));

    for port in [&left_dst, &right_dst] {
        let read = expect_ok(port.get_knowledge_entry(shared_id).await, "read the copy");
        assert_eq!(as_json(&read), as_json(&created));
        assert_eq!(anchor_source_revision(&read), Some(1));
    }
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind(shared_id)
    .fetch_one(&mut reader)
    .await
    .expect("destination row count");
    assert_eq!(rows, 1);

    reader.close().await.expect("close the test connection");
    store.close().await;
    remove_database(&path);
}

/// A revocation advances the store-level `knowledge_rev` and removes the row from every live
/// surface, so a watermark taken before the revocation cannot reproduce it afterwards.
///
/// The advance rides the existing `AFTER UPDATE OF revision ON knowledge_entries` trigger:
/// `revoke_entry` writes `revoked_at`, the advanced `revision` and the payload in one UPDATE, so
/// the trigger sees the revision change and moves the counter. No second trigger is needed.
#[tokio::test]
async fn a_revocation_advances_knowledge_rev_and_hides_the_entry() {
    let path = database_path("revocation-watermark");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    expect_ok(
        port.put_knowledge_entry(entry_with("ke_revoked", "withdraw me"), None)
            .await,
        "create the entry to revoke",
    );
    expect_ok(
        port.put_knowledge_entry(entry_with("ke_live", "stay"), None)
            .await,
        "create a live entry",
    );

    let watermark: i64 = sqlx::query_scalar("SELECT rev FROM knowledge_rev WHERE id = 1")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("read the store-level watermark");
    assert_eq!(watermark, 2, "two inserts advanced the counter");

    let revision = expect_ok(port.revoke_entry("ke_revoked").await, "revoke the entry");
    assert_eq!(revision, 2, "the revocation advances the entry revision");

    let advanced: i64 = sqlx::query_scalar("SELECT rev FROM knowledge_rev WHERE id = 1")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("read the store-level watermark after revocation");
    assert_eq!(
        advanced,
        watermark + 1,
        "the existing revision trigger advanced knowledge_rev"
    );

    let listed = expect_ok(port.list_entries().await, "list live entries");
    assert!(
        listed.iter().all(|entry| entry.entry_id != "ke_revoked"),
        "a revoked entry is absent from the live list: {listed:?}"
    );
    assert_eq!(
        expect_reject(
            port.get_knowledge_entry("ke_revoked").await,
            "get the revoked entry"
        ),
        SpokeRejectCode::KnowledgeEntryNotFound,
        "a revoked entry answers as absent by id"
    );
    let pinned = expect_ok(
        port.get_entry_at_revision("ke_revoked", 1).await,
        "replay the revoked entry at its pinned revision",
    );
    assert_eq!(
        pinned.entry_id, "ke_revoked",
        "the revoked row's history stays readable at its pinned revision"
    );
    assert_eq!(
        expect_reject(port.revoke_entry("ke_revoked").await, "revoke twice"),
        SpokeRejectCode::InvalidInput,
        "an already revoked entry cannot be revoked again"
    );
    store.close().await;
}

/// PAC: a Fact put without `source_anchor.extensions.mindcore` is refused by name, and the refusal
/// stores nothing. The character carrier and the adopted copy are the exempt boundaries.
#[tokio::test]
async fn an_anchorless_fact_put_is_refused_and_stores_nothing() {
    let path = database_path("anchorless-fact");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let mut entry = entry_with("ke_unanchored", "no provenance");
    entry.source_anchor = None;
    let reject = match port.put_knowledge_entry(entry, None).await {
        SpokeResult::Ok(value) => panic!("an anchor-less Fact must be refused, got {value:?}"),
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(SOURCE_ANCHOR_REQUIRED),
        "the refusal names the missing source anchor"
    );
    // `adoption_anchor` is not payload-settable: only the adoption operation, which writes through
    // `write_entry`, may create a row carrying one.
    let mut smuggled = entry_with("ke_smuggled", "smuggled anchor");
    smuggled.source_anchor = None;
    smuggled.adoption_anchor = adoption_anchor(SHARED_SCOPE, "ke_shared_gate", 1);
    let reject = match port.put_knowledge_entry(smuggled, None).await {
        SpokeResult::Ok(value) => {
            panic!("an adopted-anchor Fact must still need its anchor, got {value:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(ADOPTION_ANCHOR_RESERVED),
        "a public put cannot introduce an adoption anchor"
    );
    // A create carrying an adoption anchor grants no exemption: the copy is an adoption-path write.
    let mut adopted_create = entry_with("ke_adopted_create", "a copy outside adoption");
    adopted_create.source_anchor = None;
    adopted_create.adoption_anchor = adoption_anchor(SHARED_SCOPE, "ke_shared_gate", 1);
    let reject = match port.put_knowledge_entry(adopted_create, None).await {
        SpokeResult::Ok(value) => {
            panic!("a create carrying an adoption anchor must still need its anchor, got {value:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(ADOPTION_ANCHOR_RESERVED),
        "a payload adoption_anchor on a create does not bypass the gate"
    );
    // A regular Fact update needs its own anchor: the stored-row exemption is only for copies.
    let anchored = expect_ok(
        port.put_knowledge_entry(entry_with("ke_anchored_fact", "provenance"), None)
            .await,
        "create the anchored Fact",
    );
    assert_eq!(anchored.revision, Some(1));
    let mut anchorless_update = entry_with("ke_anchored_fact", "edited");
    anchorless_update.source_anchor = None;
    let reject = match port.put_knowledge_entry(anchorless_update, Some(1)).await {
        SpokeResult::Ok(value) => {
            panic!("a regular Fact update without its anchor must be refused, got {value:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(SOURCE_ANCHOR_REQUIRED),
        "a regular Fact update is not an adopted copy"
    );
    // A character entry through the public seam is still a Fact put: no entry_type exempts it.
    let mut character = entry_with("ke_character", "carrier-shaped Fact");
    character.entry_type = "character".to_string();
    character.source_anchor = None;
    let reject = match port.put_knowledge_entry(character, None).await {
        SpokeResult::Ok(value) => {
            panic!("a character put must still need its anchor, got {value:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(SOURCE_ANCHOR_REQUIRED),
        "an entry_type does not exempt a public put"
    );
    for entry_id in [
        "ke_unanchored",
        "ke_smuggled",
        "ke_adopted_create",
        "ke_character",
    ] {
        let stored: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
        )
        .bind(entry_id)
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("count the entry");
        assert_eq!(stored, 0, "a refused put stored nothing for {entry_id}");
    }
    let fact = expect_ok(
        port.get_knowledge_entry("ke_anchored_fact").await,
        "read the anchored Fact",
    );
    assert_eq!(
        fact.revision,
        Some(1),
        "the refused regular-Fact update left its revision alone"
    );
    store.close().await;
    remove_database(&path);
}

/// A public create cannot mint its own adoption exemption in two writes: the create carrying both
/// anchors is refused, so no stored adoption anchor ever arrives from a public payload, and the
/// follow-up put that would strip the source anchor never has a row to exempt.
#[tokio::test]
async fn a_public_create_cannot_introduce_the_adoption_anchor() {
    let path = database_path("adoption-anchor-reserved");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let mut forged = entry_with("ke_forged_copy", "a copy no adoption made");
    forged.adoption_anchor = adoption_anchor(SHARED_SCOPE, "ke_shared_gate", 1);
    let reject = match port.put_knowledge_entry(forged.clone(), None).await {
        SpokeResult::Ok(value) => {
            panic!("a create carrying both anchors must be refused, got {value:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(ADOPTION_ANCHOR_RESERVED),
        "the refusal names the reserved anchor"
    );

    // The second write of the payload — its source anchor dropped — is refused as well, and no row
    // exists for it to preserve.
    let mut second = forged;
    second.source_anchor = None;
    let reject = match port.put_knowledge_entry(second, None).await {
        SpokeResult::Ok(value) => {
            panic!("the follow-up create must be refused, got {value:?}")
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(ADOPTION_ANCHOR_RESERVED),
        "the refused create left nothing to exempt"
    );

    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE collection = 'wren'")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("count the collection rows");
    assert_eq!(stored, 0, "no public write stored the forged copy");
    store.close().await;
    remove_database(&path);
}

/// PAC: adoption is its own operation, so an anchor-less source adopts successfully and the copy
/// keeps `source_anchor` absent, while a public put of that very payload is still refused by name.
#[tokio::test]
async fn an_anchorless_source_adopts_and_a_public_put_of_the_copy_is_still_refused() {
    let path = database_path("anchorless-adoption");
    let store = MindStore::open(&path).await.expect("open store");
    let shared = store.knowledge(KnowledgeScope::new("shared-collection"));
    let destination = store.knowledge(KnowledgeScope::new("wren"));

    let mut source = entry_with("ke_shared_gate", "the north gate is shut after dusk");
    source.source_anchor = None;
    expect_ok(
        shared.write_carrier_entry(source, None).await,
        "seed the anchor-less source",
    );

    let adopted = match expect_ok(
        adopt_knowledge_entry(
            &shared,
            &destination,
            "shared-collection",
            "ke_shared_gate",
            "ke_adopted_gate",
            1,
        )
        .await,
        "adopt the anchor-less source",
    ) {
        AdoptionOutcome::Created(copy) => copy,
        other => panic!("the first adoption must create the copy, got {other:?}"),
    };
    assert_eq!(adopted.entry_id, "ke_adopted_gate");
    assert_eq!(adopted.revision, Some(1));
    assert!(
        adopted.source_anchor.is_none(),
        "the copy's source_anchor is unset; its provenance is the adoption anchor"
    );
    assert!(
        adopted.adoption_anchor.is_some(),
        "the copy carries its adoption anchor"
    );

    // The copy itself is updatable (above); the same payload is refused as a *create*, because a
    // public put may not introduce the anchor the copy's own provenance carries.
    let mut submitted = adopted.clone();
    submitted.entry_id = "ke_adopted_gate_public".to_string();
    let reject = match destination.put_knowledge_entry(submitted, None).await {
        SpokeResult::Ok(value) => panic!("the public Fact put must refuse it, got {value:?}"),
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(ADOPTION_ANCHOR_RESERVED),
        "the public put cannot mint an adoption anchor"
    );
    let stored: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE collection = 'wren'")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("count the destination rows");
    assert_eq!(stored, 1, "the refused put stored nothing");
    store.close().await;
    remove_database(&path);
}

/// SEC-01: `write_carrier_entry` is public and reaches `write_entry` directly, so it must refuse
/// the adoption anchor itself and store nothing — the anchor's exemption belongs to the adoption
/// seam alone, which still creates the copy.
#[tokio::test]
async fn a_public_carrier_write_cannot_mint_the_adoption_anchor() {
    let path = database_path("carrier-adoption-reserved");
    let store = MindStore::open(&path).await.expect("open store");
    let port = store.knowledge(KnowledgeScope::new("wren"));

    let mut forged = entry_with("ke_carrier_forged", "a copy no adoption made");
    forged.source_anchor = None;
    forged.adoption_anchor = adoption_anchor(SHARED_SCOPE, "ke_shared_gate", 1);
    let reject = match port.write_carrier_entry(forged.clone(), None).await {
        SpokeResult::Ok(value) => {
            panic!(
                "a public carrier write carrying an adoption anchor must be refused, got {value:?}"
            )
        }
        SpokeResult::Reject(reject) => reject,
    };
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str),
        Some(ADOPTION_ANCHOR_RESERVED),
        "the refusal names the reserved adoption anchor"
    );
    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = 'wren' AND entry_id = ?",
    )
    .bind("ke_carrier_forged")
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("count the entry");
    assert_eq!(stored, 0, "the refused carrier write stored nothing");

    let mut plain = entry_with("ke_carrier_plain", "a legitimate carrier");
    plain.source_anchor = None;
    let written = expect_ok(
        port.write_carrier_entry(plain, None).await,
        "a legitimate anchor-less carrier write",
    );
    assert_eq!(written.revision, Some(1));

    let adopted = expect_ok(
        port.write_adopted_entry(forged).await,
        "the adoption seam still creates the copy",
    );
    assert_eq!(adopted.revision, Some(1));
    assert!(
        adopted.adoption_anchor.is_some(),
        "the copy carries its adoption anchor"
    );
    assert!(
        adopted.source_anchor.is_none(),
        "the copy's provenance is the adoption anchor alone"
    );
    store.close().await;
    remove_database(&path);
}
