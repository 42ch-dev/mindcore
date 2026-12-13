//! The Mind registry operations: `create`'s four writes in one transaction and the refusals a
//! taken coordinate answers, `list` and `get` under the caller's live grants, freezing as
//! deactivation, and identity across a reopen.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::path::Path;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{MindId, SpaceId};
use mindcore_base::ir::{MemoryGrantRow, MemoryRepository, MemorySpaceRow};
use mindcore_sqlite::minds::{
    self, primary_subject_of, read_profile, save_profile, CreateMind, Mind, MindProfile,
    MindStatus, ProfileInput, CARRIER_ENTRY_ID, MIND_ALREADY_EXISTS,
    MIND_CARRIER_CANNOT_BE_SUPERSEDED, MIND_COLLECTION_OCCUPIED, MIND_ID_INVALID,
    PROFILE_ALREADY_SAVED, PROFILE_SUBJECT_OCCUPIED,
};
use mindcore_sqlite::{
    write_entry, ConnectionHandle, ConnectionLease, MindStore, SqliteMemoryRepository,
};
use serde_json::{Map, Number};
use spoke_operations::{KnowledgeEntryPort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::KnowledgeEntry;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};

const TIME: &str = "2026-11-26T00:00:00.000Z";

async fn open_store(path: &Path) -> MindStore {
    MindStore::open(path).await.expect("open store")
}

fn request(mind_id: Option<&str>, owner: &str) -> CreateMind {
    CreateMind {
        mind_id: mind_id.map(MindId::new),
        display_name: Some("Wren".to_string()),
        owner: CallerId::new(owner),
    }
}

/// Holds the store's one connection for the caller's transaction.
async fn hold(store: &MindStore) -> ConnectionLease {
    store
        .connection()
        .acquire()
        .await
        .expect("the store's connection")
}

fn reject<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

async fn count(connection: &ConnectionHandle, table: &str) -> i64 {
    sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
        .fetch_one(&mut *hold_connection(connection).await)
        .await
        .expect("count rows")
}

/// Holds a handle's connection for one fixture statement.
async fn hold_connection(connection: &ConnectionHandle) -> ConnectionLease {
    connection.acquire().await.expect("the store's connection")
}

fn space_row(space_id: &str) -> MemorySpaceRow {
    MemorySpaceRow {
        space_id: SpaceId::new(space_id),
        display_name: Some(space_id.to_string()),
        authority_host_id: "mindcore".to_string(),
        authority_generation: 1,
        status: "active".to_string(),
        revision: Number::from(1),
        created_at: TIME.to_string(),
        pending_receipts: 0,
    }
}

async fn insert_space(connection: &ConnectionHandle, space_id: &str) {
    let repo = SqliteMemoryRepository;
    let mut lease = hold_connection(connection).await;
    let mut tx = lease.begin().await.expect("begin");
    repo.insert_space(&mut tx, &space_row(space_id))
        .await
        .expect("insert space");
    tx.commit().await.expect("commit");
}

fn grant_row(
    grant_id: &str,
    space_id: &str,
    principal: &str,
    expires_at: Option<&str>,
) -> MemoryGrantRow {
    MemoryGrantRow {
        grant_id: grant_id.to_string(),
        space_id: SpaceId::new(space_id),
        subject_id: None,
        principal_id: CallerId::new(principal),
        capabilities: vec!["recall".to_string()],
        context_ids: Vec::new(),
        shared_access: false,
        expires_at: expires_at.map(str::to_string),
        revoked_at: None,
        revision: Number::from(1),
        created_at: TIME.to_string(),
        extensions: Map::new(),
    }
}

async fn insert_grant(connection: &ConnectionHandle, row: &MemoryGrantRow) {
    let repo = SqliteMemoryRepository;
    let mut lease = hold_connection(connection).await;
    let mut tx = lease.begin().await.expect("begin");
    repo.insert_grant(&mut tx, row).await.expect("insert grant");
    tx.commit().await.expect("commit");
}

fn plain_carrier(entry_id: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} carrier"))
            .expect("non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: "character".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: Some(1),
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: None,
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

/// A test-owned connection on the same file without the migrator or the foreign-key
/// enforcement, copied from `store_migrations.rs`.
async fn raw_connection(path: &Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(false)
        .connect()
        .await
        .expect("open a raw connection on the store file")
}

#[tokio::test]
async fn create_with_a_named_id_writes_space_carrier_record_and_grant() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let caller = CallerId::new("caller_wren");

    let mind = ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    assert_eq!(mind.id, MindId::new("wren"));
    assert_eq!(mind.display_name.as_deref(), Some("Wren"));
    assert_eq!(mind.status, MindStatus::Active);
    assert_eq!(mind.knowledge.collection, "mind:wren");
    assert_eq!(mind.carrier_entry_id, CARRIER_ENTRY_ID);

    let repo = SqliteMemoryRepository;
    let space_id = SpaceId::new("wren");
    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin");
    let space = repo
        .space(&mut tx, &space_id)
        .await
        .expect("read space")
        .expect("the space row exists");
    assert_eq!(space.status, "active");
    assert_eq!(space.display_name.as_deref(), Some("Wren"));
    assert_eq!(space.authority_host_id, "mindcore");
    assert_eq!(space.authority_generation, 1);
    assert_eq!(space.revision, Number::from(1));
    let grants = repo
        .list_grants(&mut tx, &space_id, Some("caller_wren"))
        .await
        .expect("read grants");
    tx.commit().await.expect("commit");
    drop(lease);
    assert_eq!(grants.len(), 1, "exactly one grant for the owner");
    let grant = &grants[0];
    let specified: std::collections::BTreeSet<&str> = [
        "recall",
        "capture",
        "review",
        "records_write",
        "knowledge_read",
        "knowledge_write",
        "admin",
    ]
    .into_iter()
    .collect();
    let actual: std::collections::BTreeSet<&str> =
        grant.capabilities.iter().map(String::as_str).collect();
    assert_eq!(actual, specified);
    assert!(grant.subject_id.is_none());
    assert!(grant.expires_at.is_none());
    assert!(grant.context_ids.is_empty());

    let entry = ok(store
        .knowledge(mind.knowledge.clone())
        .get_knowledge_entry(CARRIER_ENTRY_ID)
        .await);
    assert_eq!(entry.revision, Some(1));
    assert_eq!(entry.entry_type, "character");
    assert!(entry.modules.is_empty());

    let minds_row: (String, String) = sqlx::query_as(
        "SELECT knowledge_collection, carrier_entry_id FROM minds WHERE space_id = ?",
    )
    .bind("wren")
    .fetch_one(&mut *hold(&store).await)
    .await
    .expect("the minds row exists");
    assert_eq!(minds_row.0, "mind:wren");
    assert_eq!(minds_row.1, CARRIER_ENTRY_ID);

    let subjects =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM memory_subjects WHERE space_id = ?")
            .bind("wren")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("count subjects");
    assert_eq!(subjects, 0, "create establishes no subject");

    let seen = ok(store.get_mind(&caller, &MindId::new("wren")).await);
    assert_eq!(mind, seen, "the returned Mind is what get answers");
}

#[tokio::test]
async fn create_without_a_named_id_assigns_one() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let caller = CallerId::new("caller_wren");

    let first = ok(store.create_mind(&request(None, "caller_wren")).await);
    assert!(first.id.as_str().starts_with("spc_"));
    assert!(!first.id.as_str().is_empty());
    let second = ok(store.create_mind(&request(None, "caller_wren")).await);
    assert_ne!(first.id, second.id, "each call assigns a different id");
    let seen_first = ok(store.get_mind(&caller, &first.id).await);
    let seen_second = ok(store.get_mind(&caller, &second.id).await);
    assert_eq!(first, seen_first);
    assert_eq!(second, seen_second);
}

#[tokio::test]
async fn create_refuses_an_empty_id_or_owner() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;

    let refused = reject(store.create_mind(&request(Some(""), "caller_wren")).await);
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    let refused = reject(
        store
            .create_mind(&CreateMind {
                owner: CallerId::new(""),
                ..request(Some("wren"), "caller_wren")
            })
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);

    let connection = store.connection();
    for table in [
        "memory_spaces",
        "knowledge_entries",
        "minds",
        "memory_grants",
    ] {
        assert_eq!(
            count(&connection, table).await,
            0,
            "nothing written in {table}"
        );
    }
}

#[tokio::test]
async fn a_taken_space_is_refused_and_writes_nothing() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    insert_space(&connection, "wren").await;

    let refused = reject(
        store
            .create_mind(&request(Some("wren"), "caller_wren"))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(MIND_ALREADY_EXISTS)
    );
    for table in ["knowledge_entries", "minds", "memory_grants"] {
        assert_eq!(
            count(&connection, table).await,
            0,
            "nothing written in {table}"
        );
    }
    let listed = ok(store.list_minds(&CallerId::new("caller_wren")).await);
    assert!(listed.is_empty());
}

#[tokio::test]
async fn a_taken_carrier_slot_leaves_no_row() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin");
    match write_entry(&mut tx, "mind:wren", plain_carrier(CARRIER_ENTRY_ID), None).await {
        SpokeResult::Ok(_) => {}
        SpokeResult::Reject(reject) => panic!("seed the carrier slot: {reject:?}"),
    }
    tx.commit().await.expect("commit");
    drop(lease);

    let refused = reject(
        store
            .create_mind(&request(Some("wren"), "caller_wren"))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(MIND_COLLECTION_OCCUPIED)
    );
    assert!(
        !refused.message.contains(CARRIER_ENTRY_ID),
        "the refusal does not leak the internal carrier id: {}",
        refused.message
    );
    for table in ["memory_spaces", "minds", "memory_grants"] {
        assert_eq!(
            count(&connection, table).await,
            0,
            "nothing written in {table}"
        );
    }
}

#[tokio::test]
async fn a_taken_registry_row_leaves_no_row() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    store.close().await;

    let mut raw = raw_connection(&path).await;
    sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
    )
    .bind("wren")
    .bind("mind:elsewhere")
    .bind("ke_elsewhere")
    .execute(&mut raw)
    .await
    .expect("write the orphan registry row");
    raw.close().await.expect("close the raw connection");

    let store = open_store(&path).await;
    let refused = reject(
        store
            .create_mind(&request(Some("wren"), "caller_wren"))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(MIND_ALREADY_EXISTS)
    );
    let connection = store.connection();
    assert_eq!(count(&connection, "memory_spaces").await, 0);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM knowledge_entries WHERE collection = ?")
            .bind("mind:wren")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("count the carrier entries"),
        0,
        "the carrier the refused create wrote is rolled back"
    );
    assert_eq!(count(&connection, "memory_grants").await, 0);
    assert_eq!(
        count(&connection, "minds").await,
        1,
        "the orphan row is untouched"
    );
}

#[tokio::test]
async fn a_grant_named_like_a_mind_in_another_space_does_not_block_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    insert_space(&connection, "spc_other").await;
    insert_grant(
        &connection,
        &grant_row("grt_wren", "spc_other", "caller_other", None),
    )
    .await;

    let mind = ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    assert_eq!(mind.id, MindId::new("wren"));
    let grant_ids: Vec<String> =
        sqlx::query_scalar("SELECT grant_id FROM memory_grants WHERE space_id = ?")
            .bind("wren")
            .fetch_all(&mut *hold(&store).await)
            .await
            .expect("read the wren grants");
    assert_eq!(grant_ids.len(), 1, "exactly one default grant row");
    assert_ne!(
        grant_ids[0], "grt_wren",
        "the grant id does not derive from the Mind id"
    );
    let seen = ok(store
        .get_mind(&CallerId::new("caller_wren"), &MindId::new("wren"))
        .await);
    assert_eq!(mind, seen);
}

#[tokio::test]
async fn the_borrowed_create_commits_only_with_the_callers_transaction() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();

    let mut lease = hold(&store).await;
    let mut tx = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the write");
    ok(minds::create(&mut tx, &request(Some("wren"), "caller_wren")).await);
    tx.rollback().await.expect("roll back");
    drop(lease);
    for table in [
        "memory_spaces",
        "knowledge_entries",
        "minds",
        "memory_grants",
    ] {
        assert_eq!(count(&connection, table).await, 0, "rolled back in {table}");
    }

    let mut lease = hold(&store).await;
    let mut tx = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the write");
    ok(minds::create(&mut tx, &request(Some("wren"), "caller_wren")).await);
    tx.commit().await.expect("commit");
    drop(lease);
    for table in [
        "memory_spaces",
        "knowledge_entries",
        "minds",
        "memory_grants",
    ] {
        assert_eq!(count(&connection, table).await, 1, "committed in {table}");
    }
}

#[tokio::test]
async fn list_answers_the_minds_the_caller_holds_a_live_grant_in() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    ok(store
        .create_mind(&request(Some("studio"), "caller_studio"))
        .await);

    let wren = CallerId::new("caller_wren");
    let studio = CallerId::new("caller_studio");
    let third = CallerId::new("caller_third");
    let names = |minds: &[Mind]| {
        minds
            .iter()
            .map(|mind| mind.id.as_str().to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&ok(store.list_minds(&wren).await)), vec!["wren"]);
    assert_eq!(names(&ok(store.list_minds(&studio).await)), vec!["studio"]);
    assert!(ok(store.list_minds(&third).await).is_empty());

    sqlx::query("UPDATE memory_grants SET revoked_at = ? WHERE space_id = ?")
        .bind(TIME)
        .bind("wren")
        .execute(&mut *hold(&store).await)
        .await
        .expect("revoke the wren grant");
    assert!(ok(store.list_minds(&wren).await).is_empty());

    insert_grant(
        &connection,
        &grant_row(
            "grt_expired",
            "studio",
            "caller_expired",
            Some("2020-01-01T00:00:00+08:00"),
        ),
    )
    .await;
    assert!(ok(store.list_minds(&CallerId::new("caller_expired")).await).is_empty());

    insert_grant(
        &connection,
        &grant_row(
            "grt_future",
            "studio",
            "caller_future",
            Some("2099-01-01T00:00:00+08:00"),
        ),
    )
    .await;
    assert_eq!(
        names(&ok(store.list_minds(&CallerId::new("caller_future")).await)),
        vec!["studio"]
    );

    insert_grant(
        &connection,
        &grant_row("grt_both_wren", "wren", "caller_both", None),
    )
    .await;
    insert_grant(
        &connection,
        &grant_row("grt_both_studio", "studio", "caller_both", None),
    )
    .await;
    assert_eq!(
        names(&ok(store.list_minds(&CallerId::new("caller_both")).await)),
        vec!["studio", "wren"]
    );
}

#[tokio::test]
async fn get_answers_not_found_for_an_unseen_or_unknown_mind() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    let unseen = reject(
        store
            .get_mind(&CallerId::new("caller_third"), &MindId::new("wren"))
            .await,
    );
    assert_eq!(unseen.code, SpokeRejectCode::NotFound);
    let unknown = reject(
        store
            .get_mind(&CallerId::new("caller_wren"), &MindId::new("never"))
            .await,
    );
    assert_eq!(unknown.code, SpokeRejectCode::NotFound);
}

#[tokio::test]
async fn a_frozen_space_freezes_the_mind_and_unfreezing_reactivates_it() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    let caller = CallerId::new("caller_wren");

    let connection = store.connection();
    let repo = SqliteMemoryRepository;
    let space_id = SpaceId::new("wren");
    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin");
    let mut space = repo
        .space(&mut tx, &space_id)
        .await
        .expect("read space")
        .expect("the space row exists");
    let observed = space.revision.clone();
    space.status = "frozen".to_string();
    space.revision = Number::from(2);
    assert!(
        repo.update_space(&mut tx, &space, &observed)
            .await
            .expect("freeze the space"),
        "the freeze applies"
    );
    tx.commit().await.expect("commit");
    drop(lease);

    let frozen = ok(store.get_mind(&caller, &MindId::new("wren")).await);
    assert_eq!(frozen.status, MindStatus::Frozen);
    let listed = ok(store.list_minds(&caller).await);
    assert_eq!(listed.len(), 1, "a frozen Mind stays listed");
    assert_eq!(listed[0].status, MindStatus::Frozen);

    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin");
    let mut space = repo
        .space(&mut tx, &space_id)
        .await
        .expect("read space")
        .expect("the space row exists");
    let observed = space.revision.clone();
    space.status = "active".to_string();
    space.revision = Number::from(3);
    assert!(
        repo.update_space(&mut tx, &space, &observed)
            .await
            .expect("unfreeze the space"),
        "the unfreeze applies"
    );
    tx.commit().await.expect("commit");
    drop(lease);

    let active = ok(store.get_mind(&caller, &MindId::new("wren")).await);
    assert_eq!(active.status, MindStatus::Active);
    assert_eq!(
        count(&connection, "minds").await,
        1,
        "one registry row throughout"
    );
}

#[tokio::test]
async fn a_populated_collection_is_refused_and_the_seed_survives() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin");
    match write_entry(&mut tx, "mind:wren", plain_carrier("ke_foreign"), None).await {
        SpokeResult::Ok(_) => {}
        SpokeResult::Reject(reject) => panic!("seed the foreign entry: {reject:?}"),
    }
    tx.commit().await.expect("commit");
    drop(lease);

    let refused = reject(
        store
            .create_mind(&request(Some("wren"), "caller_wren"))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(MIND_COLLECTION_OCCUPIED)
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?"
        )
        .bind("mind:wren")
        .bind("ke_foreign")
        .fetch_one(&mut *hold(&store).await)
        .await
        .expect("count the seeded entry"),
        1,
        "the seeded entry is untouched"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM knowledge_entries WHERE collection = ?")
            .bind("mind:wren")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("count the collection"),
        1,
        "no carrier joined the populated collection"
    );
    for table in ["memory_spaces", "minds", "memory_grants"] {
        assert_eq!(
            count(&connection, table).await,
            0,
            "nothing written in {table}"
        );
    }
}

#[tokio::test]
async fn an_id_the_schema_cannot_hold_is_invalid_input() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;

    let refused = reject(
        store
            .create_mind(&request(Some("\0wren"), "caller_wren"))
            .await,
    );
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(MIND_ID_INVALID),
        "the refusal names the invalid id, not internal storage"
    );

    let long_id = "x".repeat(4096);
    let request = CreateMind {
        mind_id: Some(MindId::new(long_id.clone())),
        display_name: None,
        owner: CallerId::new("caller_wren"),
    };
    let mind = ok(store.create_mind(&request).await);
    assert_eq!(mind.id.as_str(), long_id);

    let connection = store.connection();
    for table in [
        "memory_spaces",
        "knowledge_entries",
        "minds",
        "memory_grants",
    ] {
        assert_eq!(
            count(&connection, table).await,
            1,
            "exactly the successful create's row in {table}"
        );
    }
}

#[tokio::test]
async fn a_malformed_expiry_hides_the_mind() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    insert_grant(
        &connection,
        &grant_row(
            "grt_broken",
            "wren",
            "caller_broken",
            Some("not-a-timestamp"),
        ),
    )
    .await;
    assert!(
        ok(store.list_minds(&CallerId::new("caller_broken")).await).is_empty(),
        "an expiry that does not parse is never live"
    );
    let unseen = reject(
        store
            .get_mind(&CallerId::new("caller_broken"), &MindId::new("wren"))
            .await,
    );
    assert_eq!(unseen.code, SpokeRejectCode::NotFound);
}

#[tokio::test]
async fn an_expired_grant_before_a_live_one_lists_the_mind_once() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    insert_grant(
        &connection,
        &grant_row(
            "grt_aa_expired",
            "wren",
            "caller_pair",
            Some("2020-01-01T00:00:00Z"),
        ),
    )
    .await;
    insert_grant(
        &connection,
        &grant_row("grt_bb_live", "wren", "caller_pair", None),
    )
    .await;
    let listed = ok(store.list_minds(&CallerId::new("caller_pair")).await);
    assert_eq!(listed.len(), 1, "the Mind appears exactly once");
    assert_eq!(listed[0].id, MindId::new("wren"));
    let seen = ok(store
        .get_mind(&CallerId::new("caller_pair"), &MindId::new("wren"))
        .await);
    assert_eq!(seen.id, MindId::new("wren"));
}

#[tokio::test]
async fn two_live_grants_for_one_caller_list_the_mind_once() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    insert_grant(
        &connection,
        &grant_row("grt_cc_recall", "wren", "caller_pair", None),
    )
    .await;
    insert_grant(
        &connection,
        &grant_row("grt_dd_capture", "wren", "caller_pair", None),
    )
    .await;
    let listed = ok(store.list_minds(&CallerId::new("caller_pair")).await);
    assert_eq!(listed.len(), 1, "two live grants still list one Mind");
    assert_eq!(listed[0].id, MindId::new("wren"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_grant_expiring_during_the_connection_wait_is_not_live() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let connection = store.connection();
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    let expiry = (chrono::Utc::now() + chrono::Duration::milliseconds(40))
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string();
    insert_grant(
        &connection,
        &grant_row("grt_fleeting", "wren", "caller_wait", Some(&expiry)),
    )
    .await;

    let (release, held) = tokio::sync::oneshot::channel::<()>();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::channel::<()>(1);
    let blocker_connection = connection.clone();
    let blocker = tokio::spawn(async move {
        let lease = blocker_connection
            .acquire()
            .await
            .expect("hold the connection");
        started_tx.send(()).await.expect("signal the hold");
        let _ = held.await;
        drop(lease);
    });
    started_rx
        .recv()
        .await
        .expect("the blocker holds the connection");

    let caller = CallerId::new("caller_wait");
    let releaser = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(80)).await;
        let _ = release.send(());
    });
    let listed = store.list_minds(&caller).await;
    releaser.await.expect("join the releaser");
    blocker.await.expect("join the blocker");
    let listed = ok(listed);
    assert!(
        listed.is_empty(),
        "a grant whose expiry passed during the wait is not live"
    );
    let unseen = reject(store.get_mind(&caller, &MindId::new("wren")).await);
    assert_eq!(unseen.code, SpokeRejectCode::NotFound);
}

#[tokio::test]
async fn a_registered_carrier_cannot_be_superseded() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let mind = ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    let port = store.knowledge(mind.knowledge.clone());

    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin a transaction");
    match write_entry(&mut tx, "mind:wren", plain_carrier("ke_next"), None).await {
        SpokeResult::Ok(_) => {}
        SpokeResult::Reject(reject) => panic!("seed the successor: {reject:?}"),
    }
    tx.commit().await.expect("commit");
    drop(lease);

    let refused = reject(port.supersede_entry(CARRIER_ENTRY_ID, 1, "ke_next").await);
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(MIND_CARRIER_CANNOT_BE_SUPERSEDED)
    );

    let carrier = ok(port.get_knowledge_entry(CARRIER_ENTRY_ID).await);
    assert_eq!(carrier.revision, Some(1));
    let updated = ok(port.write_carrier_entry(carrier.clone(), Some(1)).await);
    assert_eq!(updated.revision, Some(2), "the carrier still advances");
}

#[tokio::test]
async fn an_unregistered_entry_in_a_minds_collection_still_supersedes() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let mind = ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    let port = store.knowledge(mind.knowledge.clone());

    for entry_id in ["ke_note", "ke_note_next"] {
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin a transaction");
        match write_entry(&mut tx, "mind:wren", plain_carrier(entry_id), None).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("seed {entry_id}: {reject:?}"),
        }
        tx.commit().await.expect("commit");
    }
    let marked = ok(port.supersede_entry("ke_note", 1, "ke_note_next").await);
    assert_eq!(marked, 2, "an unregistered entry retires as before");
}

#[tokio::test]
async fn an_entry_in_an_unregistered_collection_still_supersedes() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    let port = store.knowledge(mindcore_base::knowledge::KnowledgeScope::new("unrelated"));

    for entry_id in [CARRIER_ENTRY_ID, "ke_next"] {
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin a transaction");
        match write_entry(&mut tx, "unrelated", plain_carrier(entry_id), None).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("seed {entry_id}: {reject:?}"),
        }
        tx.commit().await.expect("commit");
    }
    let marked = ok(port.supersede_entry(CARRIER_ENTRY_ID, 1, "ke_next").await);
    assert_eq!(marked, 2, "the carrier's id in another collection retires");
}

#[tokio::test]
async fn get_returns_the_same_mind_after_reopen() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let created = ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    store.close().await;

    let store = open_store(&path).await;
    let seen = ok(store
        .get_mind(&CallerId::new("caller_wren"), &MindId::new("wren"))
        .await);
    assert_eq!(created, seen);
}

/// An undecodable grant row is invisible, not fatal: the registry's reads decode row by row, so a
/// good row sorted after a bad one still lists, gets and admits the Mind. `query_as`'s `try_map`
/// would have ended the stream at the bad row.
#[tokio::test]
async fn a_good_grant_after_an_undecodable_row_still_lists_the_mind() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let caller = CallerId::new("caller_wren");
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    sqlx::query("DELETE FROM memory_grants WHERE space_id = 'wren'")
        .execute(&mut *hold(&store).await)
        .await
        .expect("drop the created grant");
    for (grant_id, expires_at) in [
        ("grant_a_bad", "CAST(X'80' AS TEXT)"),
        ("grant_z_good", "NULL"),
    ] {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('{grant_id}', 'wren', NULL, 'caller_wren', '[\"recall\"]', '[]', 0, \
              {expires_at}, NULL, 1, '{TIME}')"
        )))
        .execute(&mut *hold(&store).await)
        .await
        .expect("insert grant");
    }

    let listed = ok(store.list_minds(&caller).await);
    assert_eq!(
        listed
            .iter()
            .map(|mind| mind.id.as_str().to_string())
            .collect::<Vec<_>>(),
        vec!["wren".to_string()],
        "the good row after the bad one still lists the Mind"
    );
    assert_eq!(
        ok(store.get_mind(&caller, &MindId::new("wren")).await).id,
        MindId::new("wren"),
        "the point read applies the same rule"
    );

    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin a transaction");
    assert_eq!(
        ok(mindcore_sqlite::minds::visible_mind_ids(&mut tx, "caller_wren").await),
        vec!["wren".to_string()],
        "the id read omits the undecodable row and keeps serving"
    );
    tx.rollback().await.expect("rollback");
}

/// List and the point read share one visibility rule: a registry row whose space row is missing
/// is invisible to `minds.list`, `minds.get` and the served list's id read alike, so the two
/// reads never disagree about a Mind's existence. The write path creates the space row with the
/// Mind and the store never deletes one, so reaching the state takes raw SQL — the FK is
/// disabled on one connection only to drop the row by hand.
#[tokio::test]
async fn a_mind_without_its_space_row_is_invisible_to_every_visibility_read() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    let caller = CallerId::new("caller_wren");
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    {
        let mut lease = hold(&store).await;
        sqlx::query("PRAGMA foreign_keys = OFF")
            .execute(&mut *lease)
            .await
            .expect("disable the foreign keys");
        sqlx::query("DELETE FROM memory_spaces WHERE space_id = 'wren'")
            .execute(&mut *lease)
            .await
            .expect("drop the space row");
        sqlx::query("PRAGMA foreign_keys = ON")
            .execute(&mut *lease)
            .await
            .expect("restore the foreign keys");
    }

    let listed = ok(store.list_minds(&caller).await);
    assert!(
        listed.is_empty(),
        "a Mind whose space row is gone does not list"
    );
    let unseen = reject(store.get_mind(&caller, &MindId::new("wren")).await);
    assert_eq!(
        unseen.code,
        SpokeRejectCode::NotFound,
        "the point read applies the same join"
    );

    let mut lease = hold(&store).await;
    let mut tx = lease.begin().await.expect("begin a transaction");
    assert!(
        ok(mindcore_sqlite::minds::visible_mind_ids(&mut tx, "caller_wren").await).is_empty(),
        "the served list's id read applies the same join"
    );
    tx.rollback().await.expect("rollback");
}

fn profile_input(name: &str) -> ProfileInput {
    ProfileInput {
        name: name.to_string(),
        tags: vec!["station".to_string()],
        description: Some("A research station.".to_string()),
        aliases: vec!["White Lake".to_string()],
    }
}

/// Runs the profile write the way the runtime does: one caller transaction the helper commits, or
/// rolls back on a refusal.
async fn save(store: &MindStore, id: &str, input: &ProfileInput) -> SpokeResult<MindProfile> {
    let mut lease = hold(store).await;
    let mut tx = lease.begin().await.expect("begin a transaction");
    let saved = save_profile(&mut tx, &MindId::new(id), input).await;
    match saved {
        SpokeResult::Ok(profile) => {
            tx.commit().await.expect("commit");
            SpokeResult::Ok(profile)
        }
        SpokeResult::Reject(reject) => {
            tx.rollback().await.expect("rollback");
            SpokeResult::Reject(reject)
        }
    }
}

async fn read(store: &MindStore, id: &str) -> SpokeResult<Option<MindProfile>> {
    let mut lease = hold(store).await;
    read_profile(&mut *lease, &MindId::new(id)).await
}

/// The saved definition survives a reopen byte for byte, and the same transaction provisioned
/// exactly one primary Subject.
#[tokio::test]
async fn a_saved_profile_reads_back_identically_after_reopen() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    let saved = ok(save(&store, "wren", &profile_input("Wren")).await);
    assert_eq!(saved.name, "Wren");
    assert_eq!(saved.digest.len(), 64, "the digest is one SHA-256 hex");
    assert_eq!(
        saved.subject_id,
        primary_subject_of(&MindId::new("wren")),
        "the saved definition names the primary Subject a run binds"
    );
    assert_eq!(ok(read(&store, "wren").await), Some(saved.clone()));

    let subject = primary_subject_of(&MindId::new("wren"));
    let connection = store.connection();
    let mut lease = hold_connection(&connection).await;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT status FROM memory_subjects WHERE space_id = 'wren' AND subject_id = ?",
    )
    .bind(&subject)
    .fetch_optional(&mut *lease)
    .await
    .expect("read the primary subject");
    drop(lease);
    assert_eq!(status.as_deref(), Some("active"));
    assert_eq!(count(&connection, "mind_profiles").await, 1);

    store.close().await;
    let store = open_store(&path).await;
    assert_eq!(
        ok(read(&store, "wren").await),
        Some(saved),
        "the definition is the stored row, not a value the store remembers"
    );
}

/// The definition is written once: the same content (whitespace aside) replays the stored row,
/// and other content is refused without rewriting anything.
#[tokio::test]
async fn other_profile_content_is_refused_and_the_same_content_replays() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);

    let saved = ok(save(&store, "wren", &profile_input("Wren")).await);
    assert_eq!(
        ok(save(&store, "wren", &profile_input("  Wren  ")).await),
        saved,
        "the same content replays the stored definition and its saved time"
    );

    let mut other = profile_input("Wren");
    other.tags = vec!["station".to_string(), "collective".to_string()];
    let refused = reject(save(&store, "wren", &other).await);
    assert_eq!(refused.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(
        refused
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(|reason| reason.as_str()),
        Some(PROFILE_ALREADY_SAVED),
        "the conflict names the reason the binding reads"
    );
    assert_eq!(ok(read(&store, "wren").await), Some(saved));
    assert_eq!(count(&store.connection(), "mind_profiles").await, 1);
}

/// A Mind without a profile reads `None`, and a refused save leaves neither the profile row nor
/// the primary Subject behind.
#[tokio::test]
async fn a_refused_save_leaves_no_row_and_a_blank_mind_reads_none() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    assert_eq!(ok(read(&store, "wren").await), None);

    let refused = reject(save(&store, "wren", &profile_input("   ")).await);
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
    assert_eq!(ok(read(&store, "wren").await), None);
    let connection = store.connection();
    assert_eq!(count(&connection, "mind_profiles").await, 0);
    assert_eq!(count(&connection, "memory_subjects").await, 0);
}

/// `status` of the primary Subject a pre-registered row carries, as the store holds it.
async fn subject_status(store: &MindStore, space_id: &str, subject_id: &str) -> Option<String> {
    let mut lease = hold(store).await;
    sqlx::query_scalar("SELECT status FROM memory_subjects WHERE space_id = ? AND subject_id = ?")
        .bind(space_id)
        .bind(subject_id)
        .fetch_optional(&mut *lease)
        .await
        .expect("read the subject row")
}

async fn freeze(store: &MindStore, space_id: &str) {
    sqlx::query(
        "UPDATE memory_spaces SET status = 'frozen', revision = revision + 1 WHERE space_id = ?",
    )
    .bind(space_id)
    .execute(&mut *hold(store).await)
    .await
    .expect("freeze the space");
}

/// A first save passes the freeze gate every fresh write passes; a saved definition still
/// replays and reads on the frozen Mind.
#[tokio::test]
async fn a_frozen_mind_refuses_a_first_profile_but_replays_a_saved_one() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    let saved = ok(save(&store, "wren", &profile_input("Wren")).await);
    freeze(&store, "wren").await;

    assert_eq!(
        ok(save(&store, "wren", &profile_input(" Wren ")).await),
        saved,
        "a replay is not a fresh write and still answers on a frozen Mind"
    );
    assert_eq!(ok(read(&store, "wren").await), Some(saved));

    ok(store
        .create_mind(&request(Some("frost"), "caller_wren"))
        .await);
    freeze(&store, "frost").await;
    let refused = reject(save(&store, "frost", &profile_input("Frost")).await);
    assert_eq!(refused.code, SpokeRejectCode::SpaceFrozen);
    assert_eq!(ok(read(&store, "frost").await), None);
    assert_eq!(
        count(&store.connection(), "mind_profiles").await,
        1,
        "only the saved Mind's row exists"
    );
}

/// A Subject registered under the derived id before the profile bound it belongs to another
/// binding: the first save refuses atomically instead of adopting, reviving or fencing it.
#[tokio::test]
async fn a_registered_subject_under_the_primary_id_is_not_adopted() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;

    for (id, status) in [
        ("held_active", "active"),
        ("held_fenced", "fenced"),
        ("held_archived", "archived"),
    ] {
        ok(store.create_mind(&request(Some(id), "caller_wren")).await);
        let subject = primary_subject_of(&MindId::new(id));
        sqlx::query(
            "INSERT INTO memory_subjects (space_id, subject_id, status, revision, created_at) \
             VALUES (?, ?, ?, 1, ?)",
        )
        .bind(id)
        .bind(&subject)
        .bind(status)
        .bind(TIME)
        .execute(&mut *hold(&store).await)
        .await
        .expect("pre-register the subject");

        let refused = reject(save(&store, id, &profile_input("Held")).await);
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            refused
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(|reason| reason.as_str()),
            Some(PROFILE_SUBJECT_OCCUPIED)
        );
        assert_eq!(
            ok(read(&store, id).await),
            None,
            "no profile row was written"
        );
        assert_eq!(
            subject_status(&store, id, &subject).await.as_deref(),
            Some(status),
            "the pre-registered Subject is untouched"
        );
    }
    assert_eq!(
        count(&store.connection(), "mind_profiles").await,
        0,
        "every refusal rolled back"
    );
}

/// A stored row whose digest does not match its bytes, or whose Subject is not the one derived
/// from the Mind, is refused rather than served as a perspective definition.
#[tokio::test]
async fn a_profile_row_that_disagrees_with_its_bytes_or_subject_is_not_served() {
    let temp = tempfile::tempdir().expect("private temporary root");
    let path = temp.path().join("mindcore.db");
    let store = open_store(&path).await;
    ok(store
        .create_mind(&request(Some("wren"), "caller_wren"))
        .await);
    let saved = ok(save(&store, "wren", &profile_input("Wren")).await);

    sqlx::query("UPDATE mind_profiles SET profile_digest = ? WHERE space_id = 'wren'")
        .bind("0".repeat(64))
        .execute(&mut *hold(&store).await)
        .await
        .expect("corrupt the digest");
    assert_eq!(
        reject(read(&store, "wren").await).code,
        SpokeRejectCode::InternalError
    );

    sqlx::query("UPDATE mind_profiles SET profile_digest = ? WHERE space_id = 'wren'")
        .bind(&saved.digest)
        .execute(&mut *hold(&store).await)
        .await
        .expect("restore the digest");
    assert_eq!(
        ok(read(&store, "wren").await),
        Some(saved.clone()),
        "the row serves again once the digest matches"
    );

    sqlx::query("UPDATE mind_profiles SET subject_id = ? WHERE space_id = 'wren'")
        .bind("subj_other")
        .execute(&mut *hold(&store).await)
        .await
        .expect("move the stored subject");
    assert_eq!(
        reject(read(&store, "wren").await).code,
        SpokeRejectCode::InternalError
    );
}
