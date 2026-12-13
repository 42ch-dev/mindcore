//! The library entry points `create`, `list` and `get` in `mindcore_runtime::minds`, run
//! end to end against a real SQLite store opened through the production `MindStore::open`
//! path: a creation the owner reads back, refusals for a caller without a grant and an id
//! never created, and identity across a reopen.

use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _};

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::minds::{self, CreateMind, ProfileInput};
use mindcore_sqlite::{MindStore, SchemaRefusalKind, StoreError};
use spoke_operations::{SpokeRejectCode, SpokeResult};
use tempfile::TempDir;

const OWNER: &str = "caller_wren";

struct Fixture {
    dir: TempDir,
    store: MindStore,
}

impl Fixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let store = MindStore::open(&dir.path().join("minds.db"))
            .await
            .expect("open store");
        Fixture { dir, store }
    }

    fn path(&self) -> std::path::PathBuf {
        self.dir.path().join("minds.db")
    }
}

fn request(owner: &str) -> CreateMind {
    CreateMind {
        mind_id: None,
        display_name: Some("Wren".to_string()),
        owner: CallerId::new(owner),
    }
}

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

#[tokio::test]
async fn create_list_and_get_run_through_the_runtime() {
    let fixture = Fixture::open().await;
    let owner = CallerId::new(OWNER);

    let mind = ok(minds::create(&fixture.store, &request(OWNER)).await);
    assert_eq!(mind.display_name.as_deref(), Some("Wren"));

    let listed = ok(minds::list(&fixture.store, &owner).await);
    assert_eq!(listed, vec![mind.clone()]);

    let read = ok(minds::get(&fixture.store, &owner, &mind.id).await);
    assert_eq!(read, mind);

    let other = CallerId::new("caller_else");
    assert!(ok(minds::list(&fixture.store, &other).await).is_empty());
}

#[tokio::test]
async fn get_answers_not_found_through_the_runtime() {
    let fixture = Fixture::open().await;
    let mind = ok(minds::create(&fixture.store, &request(OWNER)).await);

    let outsider = CallerId::new("caller_else");
    assert_eq!(
        reject_code(minds::get(&fixture.store, &outsider, &mind.id).await),
        SpokeRejectCode::NotFound
    );

    let owner = CallerId::new(OWNER);
    let never = MindId::new("spc_never_created");
    assert_eq!(
        reject_code(minds::get(&fixture.store, &owner, &never).await),
        SpokeRejectCode::NotFound
    );
}

#[tokio::test]
async fn get_returns_the_same_mind_after_reopen_through_the_runtime() {
    let fixture = Fixture::open().await;
    let owner = CallerId::new(OWNER);
    let mind = ok(minds::create(&fixture.store, &request(OWNER)).await);
    let path = fixture.path();
    fixture.store.close().await;

    let reopened = MindStore::open(&path).await.expect("reopen store");
    let read = ok(minds::get(&reopened, &owner, &mind.id).await);
    assert_eq!(read, mind);
}

/// A direct caller tells a schema refusal apart from a storage failure at `open`, and reads the
/// version it names, instead of inspecting error text.
#[tokio::test]
async fn a_newer_store_refuses_by_name_at_the_runtime_boundary() {
    let dir = TempDir::new().expect("temporary directory");
    let path = dir.path().join("minds.db");
    MindStore::open(&path)
        .await
        .expect("create store")
        .close()
        .await;

    // A test-owned connection on the same file: the store is closed, so this one is the only
    // writer while the version row is recorded.
    let mut raw = SqliteConnectOptions::new()
        .filename(&path)
        .create_if_missing(true)
        .connect()
        .await
        .expect("open a raw connection on the store file");
    sqlx::query(
        "INSERT INTO _sqlx_migrations \
         (version, description, success, checksum, execution_time) \
         VALUES (9999, 'newer than this build', TRUE, x'00', -1)",
    )
    .execute(&mut raw)
    .await
    .expect("record a version this build does not embed");
    raw.close()
        .await
        .expect("close the raw connection on the store file");

    match MindStore::open(&path).await {
        Err(StoreError::Schema(refusal)) => {
            assert_eq!(refusal.kind, SchemaRefusalKind::NewerSchema);
            assert_eq!(refusal.kind.as_str(), "schema_newer");
            assert_eq!(refusal.version, Some(9999));
        }
        Ok(_) => panic!("a store this build cannot serve must not open"),
        Err(error) => panic!("expected a typed schema refusal, got {error:?}"),
    }
}

fn profile() -> ProfileInput {
    ProfileInput {
        name: "白湖科考站".to_string(),
        tags: vec!["station".to_string()],
        description: Some("A collective perspective.".to_string()),
        aliases: vec!["White Lake".to_string()],
    }
}

/// Registers one space-wide live grant for `principal`, so a test caller can see the Mind without
/// holding `admin`.
async fn grant_knowledge_read(store: &MindStore, space_id: &str, principal: &str) {
    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(format!("grt_{principal}"))
    .bind(space_id)
    .bind(principal)
    .bind("2026-12-13T00:00:00.000Z")
    .execute(&mut *lease)
    .await
    .expect("insert the viewer's grant");
}

/// A Mind starts without a profile and keeps the one it saved across a reopen; the definition is
/// descriptive, so another reader of the same Mind reads it too.
#[tokio::test]
async fn a_saved_profile_keeps_its_content_after_reopen_through_the_runtime() {
    let fixture = Fixture::open().await;
    let owner = CallerId::new(OWNER);
    let mind = ok(minds::create(&fixture.store, &request(OWNER)).await);

    assert_eq!(
        ok(minds::profile(&fixture.store, &owner, &mind.id).await),
        None,
        "a blank Mind has no definition yet"
    );

    let saved = ok(minds::save_profile(&fixture.store, &owner, &mind.id, &profile()).await);
    assert_eq!(saved.name, "白湖科考站");
    assert_eq!(saved.digest.len(), 64);

    grant_knowledge_read(&fixture.store, mind.id.as_str(), "caller_viewer").await;
    let viewer = CallerId::new("caller_viewer");
    assert_eq!(
        ok(minds::profile(&fixture.store, &viewer, &mind.id).await),
        Some(saved.clone()),
        "the definition is descriptive, not an access grant"
    );

    let path = fixture.path();
    fixture.store.close().await;
    let reopened = MindStore::open(&path).await.expect("reopen store");
    assert_eq!(
        ok(minds::profile(&reopened, &owner, &mind.id).await),
        Some(saved)
    );
}

/// Saving the definition needs the Mind's space-wide live `admin`: a visible reader is refused
/// before anything is written, while the same reader may read a saved definition.
#[tokio::test]
async fn save_profile_refuses_a_reader_without_admin() {
    let fixture = Fixture::open().await;
    let owner = CallerId::new(OWNER);
    let mind = ok(minds::create(&fixture.store, &request(OWNER)).await);
    let saved = ok(minds::save_profile(&fixture.store, &owner, &mind.id, &profile()).await);

    grant_knowledge_read(&fixture.store, mind.id.as_str(), "caller_viewer").await;
    let viewer = CallerId::new("caller_viewer");
    let mut other = profile();
    other.tags = vec!["collective".to_string()];
    assert_eq!(
        reject_code(minds::save_profile(&fixture.store, &viewer, &mind.id, &other).await),
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(
        ok(minds::profile(&fixture.store, &owner, &mind.id).await),
        Some(saved)
    );

    let outsider = CallerId::new("caller_else");
    assert_eq!(
        reject_code(minds::save_profile(&fixture.store, &outsider, &mind.id, &other).await),
        SpokeRejectCode::NotFound
    );
    assert_eq!(
        reject_code(minds::profile(&fixture.store, &outsider, &mind.id).await),
        SpokeRejectCode::NotFound
    );
}

async fn freeze(store: &MindStore, space_id: &str) {
    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    sqlx::query(
        "UPDATE memory_spaces SET status = 'frozen', revision = revision + 1 WHERE space_id = ?",
    )
    .bind(space_id)
    .execute(&mut *lease)
    .await
    .expect("freeze the space");
}

/// The entry point passes the fresh-write freeze gate on its own transaction: a frozen Mind takes
/// no first profile, while its saved definition still replays and reads.
#[tokio::test]
async fn a_frozen_mind_refuses_a_first_profile_and_keeps_a_saved_one() {
    let fixture = Fixture::open().await;
    let owner = CallerId::new(OWNER);
    let saved_mind = ok(minds::create(&fixture.store, &request(OWNER)).await);
    let saved = ok(minds::save_profile(&fixture.store, &owner, &saved_mind.id, &profile()).await);
    freeze(&fixture.store, saved_mind.id.as_str()).await;

    assert_eq!(
        ok(minds::save_profile(&fixture.store, &owner, &saved_mind.id, &profile()).await),
        saved,
        "a replay is not a fresh write and still answers on a frozen Mind"
    );
    assert_eq!(
        ok(minds::profile(&fixture.store, &owner, &saved_mind.id).await),
        Some(saved)
    );

    let fresh = ok(minds::create(&fixture.store, &request(OWNER)).await);
    freeze(&fixture.store, fresh.id.as_str()).await;
    assert_eq!(
        reject_code(minds::save_profile(&fixture.store, &owner, &fresh.id, &profile()).await),
        SpokeRejectCode::SpaceFrozen
    );
    assert_eq!(
        ok(minds::profile(&fixture.store, &owner, &fresh.id).await),
        None
    );
}
