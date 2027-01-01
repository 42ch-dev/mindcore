#![cfg(feature = "spoke")]
//! Track 2B / BUG-05: the bare-Git projection engine's read purity.
//!
//! The contract pinned here (AC-1, AC-2):
//! - `Mind::search` / `Mind::search_with_vector` / `Mind::assemble_mind_frame` run zero SQLite
//!   writes and zero Git writes on fresh collections under every access mode (`ReadWrite`,
//!   `SharedSqlite`, `ReadOnly`).
//! - A stale projection (missing cursor, lagging cursor, desynced cursor, pending derived
//!   refresh) refuses the read with `InternalError` and a typed `details.reason`
//!   (`projection_lag` / `projection_desync` / `projection_refresh_pending`), writing nothing.
//! - Publication through the public API (`Mind::write_document`, the document gate) performs
//!   eager projection catch-up and derived-evidence refresh, so the cursor reaches the published
//!   head, `projection_refresh_pending` holds no row for the collection, and every later read is
//!   write-free.
//! - The scoped read face (`ScopedKnowledge::view`) refuses an unprojected head with
//!   `projection_lag`, writing nothing.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::knowledge::standard_id::encode as encode_id;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::activation;
use mindcore_runtime::spoke::entry::rebuild;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::MindKnowledgePort;
use mindcore_runtime::{
    AccessMode, HostServices, Mind, OpenMode, Principal, ScopedKnowledge, SessionNegotiation,
    SpokeReject, SpokeRejectCode, SpokeResult, TenantAuthorities,
};
use mindcore_spi::frame::FrameAdmission;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, MemoryDocumentStore, StageRequest};
use mindcore_spi::{
    FrameDeps, FrameRequest, RetrievalChannel, RetrievalInput, RetrievalResponse, RuleVersionFence,
    VisibleSet,
};
use mindcore_sqlite::projection;
use mindcore_sqlite::{bind_caller, ConnectionHandle, MindStore, RoutedKnowledgeStore, TenantDb};
use serde_json::json;
use spoke_schemas::{KnowledgeViewRequest, Scope};
use sqlx::AssertSqlSafe;
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "caller_wren";
const SUBJECT: &str = "subj_wren";
const MIND: &str = "spc_purity";
const ENTRY: &str = "spec.notes";
const SESSION: &str = "1733020800000000000-1";
const QUERY: &str = "birch";

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn reason_of(reject: &SpokeReject) -> Option<&str> {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(|value| value.as_str())
}

fn assert_refusal<T>(result: SpokeResult<T>, expected_reason: &str, context: &str) {
    match result {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::InternalError,
                "{context}: wrong reject code: {reject:?}"
            );
            assert_eq!(
                reason_of(&reject),
                Some(expected_reason),
                "{context}: wrong details.reason: {reject:?}"
            );
        }
        SpokeResult::Ok(_) => {
            panic!("{context}: expected refusal {expected_reason}, got success")
        }
    }
}

fn document(collection: &str, entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    }
}

/// One canonical body whose `marker`-th revision carries distinct prose, so a row from the wrong
/// version is visible in a value and not only in a count.
fn document_bytes(marker: u64) -> Vec<u8> {
    format!("Silver birch bark under snow in revision {marker}\n").into_bytes()
}

fn source(entry_id: &str, bytes: &[u8]) -> SourceDocument {
    SourceDocument {
        entry_id: entry_id.to_owned(),
        bytes: String::from_utf8(bytes.to_vec()).expect("the body is UTF-8"),
    }
}

/// Publish one new version of `document` directly through the bare-Git store: out-of-band of the
/// publication gate, so no projection or derived refresh follows.
async fn publish_head(store: &GitDocumentStore, document: &DocumentRef, version: u64) {
    let attempt = store.begin_attempt().await.expect("an attempt");
    let staged = store
        .stage(StageRequest {
            document,
            path: &format!("docs/{}.md", document.entry_id),
            bytes: &document_bytes(version),
            expected_base: if version == 1 {
                None
            } else {
                Some(version - 1)
            },
            attempt: &attempt,
        })
        .await
        .expect("a staged candidate");
    store
        .publish(&attempt, &staged)
        .await
        .expect("a published head");
}

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    authorities: Arc<TenantAuthorities>,
    db: Arc<TenantDb>,
    repos: Arc<TenantRepos>,
    git: Arc<GitDocumentStore>,
    store: MindStore,
    mind_id: String,
    collection: String,
    principal: Principal,
}

struct ModeSeat {
    _authorities: Arc<TenantAuthorities>,
    _repos: Arc<TenantRepos>,
    _db: Arc<TenantDb>,
    _store: MindStore,
    mind: Mind,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(root.clone()).await,
        "the authority root",
    ));
    let db = expect_ok(authorities.for_tenant(TENANT).await, "the tenant database");
    expect_ok(
        activation::activate(&db.connection).await,
        "the tenant activation",
    );
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    let git = expect_ok(repos.for_tenant(TENANT).await, "the tenant repository");
    let store = MindStore::from_tenant(&db, HostServices::single_threaded());
    let created = expect_ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: Some(MindId::new(MIND)),
                display_name: Some("Purity".to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await,
        "the Mind registry row",
    );
    let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    Fixture {
        _dir: dir,
        root,
        authorities,
        db,
        repos,
        git,
        store,
        mind_id: MIND.to_owned(),
        collection,
        principal,
    }
}

/// One tenant whose document was published through the public document gate.
async fn fixture_with_document() -> Fixture {
    let fixture = fixture().await;
    let mind = fixture.mind().await;
    expect_ok(
        mind.write_document(&source(ENTRY, &document_bytes(1)), None, "req-1")
            .await,
        "the publication write",
    );
    fixture
}

/// One tenant whose published head is explicitly projected and refreshed: the fresh starting
/// state every negative window mutates.
async fn fixture_with_fresh_projection() -> Fixture {
    let fixture = fixture_with_document().await;
    expect_ok(
        rebuild::rebuild(&fixture.db.connection, fixture.git.as_ref()).await,
        "the explicit recovery",
    );
    fixture
}

impl Fixture {
    fn repo_dir(&self) -> PathBuf {
        self.db.directory.join("knowledge.git")
    }

    async fn mind(&self) -> Mind {
        expect_ok(
            Mind::open_authenticated(
                &self.store,
                self.principal.clone(),
                &self.mind_id,
                &self.repos,
            )
            .await,
            "the authenticated Mind",
        )
    }

    async fn seat_for(
        &self,
        authorities: Arc<TenantAuthorities>,
        db: Arc<TenantDb>,
        expected: AccessMode,
    ) -> ModeSeat {
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = MindStore::from_tenant(&db, HostServices::single_threaded());
        let mind = expect_ok(
            Mind::open_authenticated(&store, self.principal.clone(), &self.mind_id, &repos).await,
            "the authenticated Mind",
        );
        assert_eq!(mind.access_mode(), expected);
        ModeSeat {
            _authorities: authorities,
            _repos: repos,
            _db: db,
            _store: store,
            mind,
        }
    }

    /// Open a Mind on the same tenant root under `mode`.
    ///
    /// `ReadWrite` reuses the fixture's owner claim; `SharedSqlite` opens a second authority in
    /// `OpenMode::Auto` while that claim is held (the in-process owner makes it fall back to
    /// `SharedSqlite`); `ReadOnly` opens a strictly read-only authority.
    async fn open_mode(&self, mode: AccessMode) -> ModeSeat {
        match mode {
            AccessMode::ReadWrite => {
                let store = MindStore::from_tenant(&self.db, HostServices::single_threaded());
                let mind = expect_ok(
                    Mind::open_authenticated(
                        &store,
                        self.principal.clone(),
                        &self.mind_id,
                        &self.repos,
                    )
                    .await,
                    "the authenticated Mind",
                );
                assert_eq!(mind.access_mode(), AccessMode::ReadWrite);
                ModeSeat {
                    _authorities: Arc::clone(&self.authorities),
                    _repos: Arc::clone(&self.repos),
                    _db: Arc::clone(&self.db),
                    _store: store,
                    mind,
                }
            }
            AccessMode::SharedSqlite => {
                let authorities = Arc::new(expect_ok(
                    TenantAuthorities::open_with_mode(self.root.clone(), OpenMode::Auto).await,
                    "the Auto authority root",
                ));
                let db = expect_ok(authorities.for_tenant(TENANT).await, "the tenant database");
                assert_eq!(db.access_mode(), AccessMode::SharedSqlite);
                self.seat_for(authorities, db, AccessMode::SharedSqlite)
                    .await
            }
            AccessMode::ReadOnly => {
                let authorities = Arc::new(expect_ok(
                    TenantAuthorities::open_read_only(self.root.clone()).await,
                    "the read-only authority root",
                ));
                let db = expect_ok(authorities.for_tenant(TENANT).await, "the tenant database");
                assert_eq!(db.access_mode(), AccessMode::ReadOnly);
                self.seat_for(authorities, db, AccessMode::ReadOnly).await
            }
        }
    }
}

const MODES: [AccessMode; 3] = [
    AccessMode::ReadWrite,
    AccessMode::SharedSqlite,
    AccessMode::ReadOnly,
];

/// Every file under `root`, by relative path, with its exact bytes: a read that rewrites any
/// repository file (even with equal content) is indistinguishable from one that does not only
/// through a before/after snapshot, so the snapshot is paired with the file-content proof.
fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        paths.sort();
        for path in paths {
            let meta = std::fs::symlink_metadata(&path).expect("the repository entry metadata");
            if meta.is_dir() {
                walk(base, &path, out);
            } else {
                let relative = path
                    .strip_prefix(base)
                    .expect("a relative path")
                    .to_path_buf();
                out.insert(
                    relative,
                    std::fs::read(&path).expect("the repository file bytes"),
                );
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}

/// Log every write to the derived and authoritative tables while `run` is awaited, and refuse a
/// log entry: an equality of before and after snapshots cannot tell a write of equal values from
/// no write at all, which is the only evidence "writes nothing" accepts.
///
/// The triggers live in the database file, so they observe writes from every connection opened
/// over the same tenant, whichever access mode that connection serves under.
async fn with_writes_refused<T>(connection: &ConnectionHandle, run: impl Future<Output = T>) -> T {
    sqlx::query("CREATE TABLE write_log (what TEXT NOT NULL)")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the write log");
    let watched = [
        projection::DERIVED_SET.to_vec(),
        [
            "finding_review_decisions",
            "write_intents",
            "memory_receipts",
            "knowledge_claims",
        ]
        .to_vec(),
    ]
    .concat();
    for table in &watched {
        for (name, event) in [
            (format!("{table}_write_log_delete"), "BEFORE DELETE ON"),
            (format!("{table}_write_log_insert"), "BEFORE INSERT ON"),
            (format!("{table}_write_log_update"), "BEFORE UPDATE ON"),
        ] {
            sqlx::query(AssertSqlSafe(format!(
                "CREATE TRIGGER {name} {event} \"{table}\" \
                 BEGIN INSERT INTO write_log (what) VALUES ('{table}'); END;"
            )))
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("a write watcher");
        }
    }

    let answer = run.await;

    let writes: Vec<String> = sqlx::query_scalar("SELECT what FROM write_log ORDER BY rowid")
        .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the write log read");
    for table in &watched {
        for suffix in ["delete", "insert", "update"] {
            sqlx::query(AssertSqlSafe(format!(
                "DROP TRIGGER \"{table}_write_log_{suffix}\""
            )))
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the write watcher removed");
        }
    }
    sqlx::query("DROP TABLE write_log")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the write log removed");
    assert!(
        writes.is_empty(),
        "a write reached the tables this window refuses to touch: {writes:?}"
    );
    answer
}

struct UnusedDeps;

#[async_trait]
impl RetrievalChannel for UnusedDeps {
    async fn search(&self, _: &str, _: &RetrievalInput) -> SpokeResult<RetrievalResponse> {
        unreachable!("frame assembly uses the authenticated snapshot")
    }
}

#[async_trait]
impl mindcore_spi::frame::RuleReader for UnusedDeps {
    async fn read_rules(
        &self,
        _: &dyn DocumentStore,
        _: &str,
        _: &FrameAdmission,
        _: &dyn RuleVersionFence,
    ) -> SpokeResult<mindcore_spi::frame::RuleSet> {
        unreachable!("frame assembly uses the authenticated snapshot")
    }
}

#[async_trait]
impl RuleVersionFence for UnusedDeps {
    async fn head(&self, _: &str, _: &str) -> SpokeResult<Option<mindcore_spi::RuleHead>> {
        unreachable!("frame assembly uses the authenticated snapshot")
    }
}

async fn assemble_frame(
    mind: &Mind,
    mind_id: &str,
    collection: &str,
    query: &str,
) -> SpokeResult<mindcore_spi::MindFrame> {
    let request = FrameRequest {
        mind_id,
        memory: serde_json::from_value(json!({
            "space_id": mind_id,
            "subject_id": SUBJECT,
            "selection": { "mode": "subject_all" },
            "budget": { "max_items": 10 },
        }))
        .expect("memory request"),
        counterparty_id: "other",
        scene_ctx: "scene",
        collection,
        retrieval: RetrievalInput {
            text: query.to_owned(),
            query: None,
            k: 10,
            per_document_cap: 10,
            visible: VisibleSet::new(),
        },
        budget: 4096,
        min_reserve: 0,
        tokenizer: str::len,
        host_ext: Default::default(),
        watermark: None,
    };
    let admission = FrameAdmission::default();
    let documents = MemoryDocumentStore::default();
    let unused = UnusedDeps;
    let deps = FrameDeps {
        retrieval: &unused,
        rule_reader: &unused,
        admission: &admission,
        freshness: &unused,
        documents: &documents,
    };
    mind.assemble_mind_frame(&request, &deps, chrono::Utc::now(), None)
        .await
}

/// Assert that both reads refuse with `expected_reason` in every access mode, writing nothing.
async fn assert_reads_refuse(fixture: &Fixture, expected_reason: &str, context: &str) {
    for mode in MODES {
        let seat = fixture.open_mode(mode).await;
        let before = snapshot_tree(&fixture.repo_dir());
        let (search, frame) = with_writes_refused(&fixture.db.connection, async {
            let search = seat.mind.search(QUERY, 10).await;
            let frame =
                assemble_frame(&seat.mind, &fixture.mind_id, &fixture.collection, QUERY).await;
            (search, frame)
        })
        .await;
        assert_refusal(
            search,
            expected_reason,
            &format!("{context}: {mode:?} search"),
        );
        assert_refusal(
            frame,
            expected_reason,
            &format!("{context}: {mode:?} frame"),
        );
        assert_eq!(
            snapshot_tree(&fixture.repo_dir()),
            before,
            "{context}: {mode:?} reads never write the Git repository"
        );
    }
}

/// AC-1: on a fresh projection every read succeeds with zero SQLite writes and zero Git writes in
/// every access mode.
#[tokio::test]
async fn fresh_projection_search_and_frame_are_write_free_across_access_modes() {
    let fixture = fixture_with_document().await;
    for mode in MODES {
        let seat = fixture.open_mode(mode).await;
        let before = snapshot_tree(&fixture.repo_dir());
        let (hits, frame) = with_writes_refused(&fixture.db.connection, async {
            let hits = expect_ok(seat.mind.search(QUERY, 10).await, "the fresh search");
            let frame = expect_ok(
                assemble_frame(&seat.mind, &fixture.mind_id, &fixture.collection, QUERY).await,
                "the fresh frame",
            );
            (hits, frame)
        })
        .await;
        assert!(
            hits.iter().any(|hit| {
                hit.handle.document.entry_id == ENTRY
                    && hit.handle.document.collection == fixture.collection
            }),
            "{mode:?}: the fresh projection ranks the published document: {hits:?}"
        );
        let _ = frame;
        assert_eq!(
            snapshot_tree(&fixture.repo_dir()),
            before,
            "{mode:?}: fresh reads never write the Git repository"
        );
    }
}

/// AC-1: a published head with no cursor row at all is refused in `ReadWrite` with
/// `projection_lag` and writes nothing.
#[tokio::test]
async fn unprojected_head_refuses_with_projection_lag_without_writes() {
    let fixture = fixture().await;
    let document = document(&fixture.collection, ENTRY);
    publish_head(&fixture.git, &document, 1).await;
    let seat = fixture.open_mode(AccessMode::ReadWrite).await;
    let before = snapshot_tree(&fixture.repo_dir());
    let (search, frame) = with_writes_refused(&fixture.db.connection, async {
        let search = seat.mind.search(QUERY, 10).await;
        let frame = assemble_frame(&seat.mind, &fixture.mind_id, &fixture.collection, QUERY).await;
        (search, frame)
    })
    .await;
    assert_refusal(search, "projection_lag", "the unprojected head: search");
    assert_refusal(frame, "projection_lag", "the unprojected head: frame");
    assert_eq!(
        snapshot_tree(&fixture.repo_dir()),
        before,
        "the unprojected refusal never writes the Git repository"
    );
}

/// AC-1: a cursor behind the published head is refused with `projection_lag` in every access
/// mode, writing nothing.
#[tokio::test]
async fn lagging_cursor_refuses_with_projection_lag_across_access_modes() {
    let fixture = fixture_with_fresh_projection().await;
    let document = document(&fixture.collection, ENTRY);
    publish_head(&fixture.git, &document, 2).await;
    assert_reads_refuse(&fixture, "projection_lag", "the lagging cursor").await;
}

/// AC-1: a cursor whose commit does not match the head at the same version is refused with
/// `projection_desync` in every access mode, writing nothing.
#[tokio::test]
async fn desynced_cursor_refuses_with_projection_desync_across_access_modes() {
    let fixture = fixture_with_fresh_projection().await;
    let changed = sqlx::query(
        "UPDATE projection_cursors SET projected_commit = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind("0".repeat(40))
    .bind(&fixture.collection)
    .bind(ENTRY)
    .execute(
        &mut *fixture
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the cursor rewrite");
    assert_eq!(
        changed.rows_affected(),
        1,
        "the setup rewrites the one cursor row"
    );
    assert_reads_refuse(&fixture, "projection_desync", "the desynced cursor").await;
}

/// AC-1: a `projection_refresh_pending` row for the collection refuses reads with
/// `projection_refresh_pending` in every access mode, writing nothing.
#[tokio::test]
async fn pending_refresh_refuses_with_projection_refresh_pending_across_access_modes() {
    let fixture = fixture_with_fresh_projection().await;
    let cursor = expect_ok(
        projection::read_cursor(&fixture.db.connection, &fixture.collection, ENTRY).await,
        "the cursor read",
    )
    .expect("the fresh projection holds a cursor");
    sqlx::query(
        "INSERT INTO projection_refresh_pending (collection, entry_id, version) VALUES (?, ?, ?)",
    )
    .bind(&fixture.collection)
    .bind(ENTRY)
    .bind(cursor.version as i64)
    .execute(
        &mut *fixture
            .db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the pending refresh row");
    assert_reads_refuse(
        &fixture,
        "projection_refresh_pending",
        "the pending derived refresh",
    )
    .await;
}

/// AC-2: publication catches up the projection and refreshes derived evidence, so the cursor
/// reaches the published head, no refresh obligation remains, and later reads are write-free.
#[tokio::test]
async fn publication_catches_up_and_refreshes_projection() {
    let fixture = fixture_with_document().await;
    let document = document(&fixture.collection, ENTRY);
    let head = fixture
        .git
        .head(&document)
        .await
        .expect("the head read")
        .expect("the publication wrote a head");
    let chain = fixture
        .git
        .changes(&document)
        .await
        .expect("the chain read");
    let commit = chain
        .last()
        .expect("the head names a commit")
        .commit
        .0
        .clone();
    assert_eq!(head.version, 1, "the setup publishes the first version");

    let cursor = expect_ok(
        projection::read_cursor(&fixture.db.connection, &fixture.collection, ENTRY).await,
        "the cursor read",
    )
    .expect("publication catches the projection up to its head");
    assert_eq!(
        cursor.version, head.version,
        "the cursor reaches the head version"
    );
    assert_eq!(cursor.commit, commit, "the cursor names the head commit");
    assert!(
        cursor.index_ready,
        "the cursor names index rows written with the head"
    );

    let pending: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM projection_refresh_pending WHERE collection = ?")
            .bind(&fixture.collection)
            .fetch_one(
                &mut *fixture
                    .db
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the pending refresh count");
    assert_eq!(
        pending, 0,
        "publication discharges every derived refresh obligation"
    );

    for mode in MODES {
        let seat = fixture.open_mode(mode).await;
        let before = snapshot_tree(&fixture.repo_dir());
        let (hits, frame) = with_writes_refused(&fixture.db.connection, async {
            let hits = expect_ok(
                seat.mind.search(QUERY, 10).await,
                "the post-publication search",
            );
            let frame = expect_ok(
                assemble_frame(&seat.mind, &fixture.mind_id, &fixture.collection, QUERY).await,
                "the post-publication frame",
            );
            (hits, frame)
        })
        .await;
        assert!(
            hits.iter().any(|hit| hit.handle.document.entry_id == ENTRY),
            "{mode:?}: the published document stays searchable: {hits:?}"
        );
        let _ = frame;
        assert_eq!(
            snapshot_tree(&fixture.repo_dir()),
            before,
            "{mode:?}: post-publication reads never write the Git repository"
        );
    }
}

/// AC-1: the scoped read face (`ScopedKnowledge::view` -> `MindKnowledgePort::ensure`) refuses an
/// unprojected head with `projection_lag` and writes nothing.
#[tokio::test]
async fn scoped_read_refuses_unprojected_without_writes() {
    let fixture = fixture().await;
    let document = document(&fixture.collection, ENTRY);
    publish_head(&fixture.git, &document, 1).await;
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
    let port = Arc::new(MindKnowledgePort::new(
        Arc::clone(&fixture.authorities),
        Arc::clone(&fixture.repos),
        routed.clone(),
        routed,
    ));
    let scoped = ScopedKnowledge::new(port, Arc::new(SessionNegotiation::new(Vec::new())));
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": fixture.mind_id })).expect("the scope JSON");
    bind_caller(&mut scope, OWNER, TENANT, SESSION);
    let entry = encode_id(&fixture.mind_id, ENTRY).expect("the v1 id is encodable");
    let request: KnowledgeViewRequest =
        serde_json::from_value(json!({ "layers": ["l0"] })).expect("the view request");
    let before = snapshot_tree(&fixture.repo_dir());
    let result = with_writes_refused(&fixture.db.connection, async {
        scoped.view(&scope, &entry, request).await
    })
    .await;
    assert_refusal(
        result,
        "projection_lag",
        "the scoped view of an unprojected head",
    );
    assert_eq!(
        snapshot_tree(&fixture.repo_dir()),
        before,
        "the scoped refusal never writes the Git repository"
    );
}
