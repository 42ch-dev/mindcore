//! A fence's window never includes the host's queue.
//!
//! The fixture installs a `Blocking` seam that queues every job for longer than the connection's
//! acquisition deadline, while SQLite itself is uncontended. A fence that inherited a deadline
//! created before the job ran would refuse on an idle database; a fence whose window starts when
//! the job runs answers the write. The connection is acquired in the frame, so no job blocks on it.

use std::any::Any;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sqlx::Connection as _;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::spoke::entry::gate::remaining_fence_window;
use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::MindKnowledgePort;
use mindcore_spi::host::{
    Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, HostServices, Timer,
};
use mindcore_sqlite::minds::CreateMind;
use mindcore_sqlite::{bind_caller, RoutedKnowledgeStore, TenantAuthorities};
use spoke_operations::{ScopedKnowledgePort, SpokeResult};
use spoke_schemas::{KnowledgeEntry, Scope};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const OWNER: &str = "p_wren";
const SESSION: &str = "1733020800000000000-1";

/// The window every fence in the fixture gets: short enough that the queue delay below outlasts it.
const WINDOW: Duration = Duration::from_millis(200);
/// How long each job waits in the host's queue before it runs: longer than the fence window.
const QUEUE: Duration = Duration::from_millis(300);

/// A worker whose queue is deliberately slower than the fence window.
#[derive(Default)]
struct DelayedQueue {
    submitted: AtomicUsize,
}

impl Blocking for DelayedQueue {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        self.submitted.fetch_add(1, Ordering::SeqCst);
        // A real worker thread per job, so the job runs off the awaiting caller's thread and the
        // queue delay is the only thing between the submission and the work.
        let (sender, receiver) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            std::thread::sleep(QUEUE);
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                .map_err(BlockingJoin::new);
            let _ = sender.send(outcome);
        });
        BlockingOutcome::new(Box::pin(async move {
            match receiver.await {
                Ok(outcome) => outcome,
                Err(_) => Err(BlockingJoin::new(Box::new("the delayed worker was lost"))),
            }
        }))
    }
}

/// A clock that only reads the host's time, like the bare host's: none of these paths sleeps.
struct Clock;

impl Timer for Clock {
    fn sleep(&self, _duration: Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(std::future::poll_fn(|_cx: &mut Context<'_>| {
            Poll::<()>::Pending
        })))
    }
}

struct Harness {
    _dir: TempDir,
    connection: mindcore_sqlite::ConnectionHandle,
    port: MindKnowledgePort,
    queue: Arc<DelayedQueue>,
}

impl Harness {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let authority = ok(authorities.for_tenant(TENANT).await, "the tenant");
        let connection = authority.connection.clone();
        {
            let mut lease = connection.acquire().await.expect("the tenant's connection");
            let mut tx = lease
                .begin_with("BEGIN IMMEDIATE")
                .await
                .expect("the Mind transaction");
            ok(
                mindcore_sqlite::minds::create(
                    &mut tx,
                    &CreateMind {
                        mind_id: Some(MindId::new(MIND)),
                        display_name: None,
                        owner: CallerId::new(OWNER),
                    },
                )
                .await,
                "the Mind registry row",
            );
            tx.commit().await.expect("commit the Mind");
        }
        ok(
            mindcore_runtime::spoke::entry::activation::activate(&connection).await,
            "activation",
        );
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{MIND}_{OWNER}"))
        .bind(MIND)
        .bind(OWNER)
        .bind(serde_json::to_string(&json!(["knowledge_read", "knowledge_write"])).expect("caps"))
        .bind("2026-12-03T00:00:00.000Z")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("seed the grant");
        // The gate's own window: every fence below runs under this deadline.
        connection
            .set_acquire_timeout(WINDOW)
            .expect("the fixture's window");

        let queue = Arc::new(DelayedQueue::default());
        let services = HostServices::new(Arc::new(Clock), queue.clone());
        let repos =
            Arc::new(TenantRepos::new(Arc::clone(&authorities)).with_host_services(services));
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            routed.clone(),
            Arc::clone(&repos),
        ));
        let port = MindKnowledgePort::new(Arc::clone(&authorities), repos, split, routed);
        Self {
            _dir: dir,
            connection,
            port,
            queue,
        }
    }
}

fn ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn bound(principal: &str, mind: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": mind })).expect("scope JSON matches the schema");
    bind_caller(&mut scope, principal, TENANT, SESSION);
    scope
}

fn document_entry(entry_id: &str, request_id: &str) -> KnowledgeEntry {
    let body = format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: the queued revision\n---\n\n\
         # {entry_id}\n\n## rule {{#rule kind=policy}}\n\nkeep three days.\n"
    );
    let mut host = serde_json::Map::new();
    host.insert("request_id".to_owned(), json!(request_id));
    host.insert("document".to_owned(), json!(body));
    let entry = json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "spec",
        "canonical_name": entry_id,
        "status": "confirmed",
        "body": {},
        "extensions": { "mindcore": Value::Object(host) },
    });
    serde_json::from_value(entry).expect("the document entry matches the schema")
}

/// AC: a job that sat in the host's queue longer than the fence window still publishes, because the
/// window starts when the job runs — and the metadata fence it leaves behind answers the same way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_queued_job_does_not_spend_the_fences_window() {
    let harness = Harness::open().await;
    let scope = bound(OWNER, MIND);
    let collection = mindcore_sqlite::minds::knowledge_collection_of(&MindId::new(MIND));

    let started = Instant::now();
    let put = ok(
        harness
            .port
            .put_scoped_knowledge_entry(&scope, document_entry("spec.queued", "put-queued"), None)
            .await,
        "the put behind a slow queue",
    );
    assert_eq!(put.revision, Some(1), "the publish fence committed");
    // The queue really was the only delay: the write outlived one window and nothing else waited.
    let elapsed = started.elapsed();
    assert!(
        elapsed >= QUEUE,
        "the fixture queued the job for {QUEUE:?}, so the whole put must last that long: {elapsed:?}"
    );
    assert!(
        harness.queue.submitted.load(Ordering::SeqCst) >= 3,
        "the put runs its head read, mint, stage, discard and metadata as separate jobs"
    );

    // Step 8 is the second fence: its row is written by a job that queued behind this one, so a
    // reconcile that inherited a spent window would have left the document without its record.
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.queued")
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the assertion's lease"),
    )
    .await
    .expect("the metadata row count");
    assert_eq!(rows, 1, "the metadata fence wrote the document's row");
}

/// AC: the acquisition's own wait is deducted from the window the fence behind it gets, so the
/// acquisition plus that fence stay inside the one window the handle handed out.
///
/// The rule is asserted directly, then exercised end to end: a lease held by a task and released
/// after `HOLD`, the acquisition behind it measuring what it spent, and the fence running under the
/// remainder. One actor, no contention.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_acquisition_wait_is_deducted_from_the_fence_window() {
    const HOLD: Duration = Duration::from_millis(60);
    const BUDGET: Duration = Duration::from_millis(400);

    // The rule: what the wait spent is gone, and only the remainder reaches the fence.
    let rule_started = Instant::now();
    tokio::time::sleep(HOLD).await;
    let remaining = remaining_fence_window(BUDGET, rule_started);
    assert!(
        remaining > Duration::ZERO && remaining < BUDGET,
        "the remainder is a smaller window, never a restarted one: {remaining:?}"
    );
    assert!(
        remaining <= BUDGET - HOLD,
        "the wait is deducted, not refunded: {remaining:?}"
    );
    // A zero window, and one whose wait already used it, leave nothing at all.
    assert_eq!(
        remaining_fence_window(Duration::ZERO, rule_started),
        Duration::ZERO
    );
    let spent_long_ago = rule_started
        .checked_sub(BUDGET)
        .expect("an instant before the window");
    assert_eq!(
        remaining_fence_window(BUDGET, spent_long_ago),
        Duration::ZERO,
        "an expired window is spent, not restarted"
    );

    // The same rule over a real acquisition, and the fence primitive under what it hands over.
    let dir = TempDir::new().expect("temporary root");
    let store = mindcore_sqlite::MindStore::open_with_acquire_timeout(
        &dir.path().join("authority.sqlite3"),
        BUDGET,
    )
    .await
    .expect("a migrated store");
    let connection = store.connection();

    let held = connection
        .acquire()
        .await
        .expect("the lease the next acquisition waits behind");
    let holder = tokio::spawn(async move {
        tokio::time::sleep(HOLD).await;
        drop(held);
    });

    let started = Instant::now();
    let mut lease = connection
        .acquire()
        .await
        .expect("the acquisition inside its own deadline");
    let spent = started.elapsed();
    let fence_window = remaining_fence_window(BUDGET, started);
    assert!(
        spent >= HOLD,
        "the acquisition waited behind the held lease: {spent:?}"
    );
    assert!(
        spent < BUDGET,
        "and stayed inside its own deadline: {spent:?}"
    );
    assert!(
        fence_window > Duration::ZERO && fence_window < BUDGET,
        "{fence_window:?}"
    );
    // The fence's deadline is that remainder from now, so it lands on the original window plus the
    // one read of the clock the rule itself makes (`spent` is measured before `now`).
    let now = Instant::now();
    let deadline = now + fence_window;
    assert!(
        deadline <= started + BUDGET + Duration::from_millis(1),
        "acquisition plus fence fit the one window: {deadline:?} against {:?}",
        started + BUDGET
    );
    let committed = lease
        .fenced_until(deadline, |_fence| true, |stands| *stands)
        .expect("the fence opened inside the remainder");
    assert!(committed, "the fence's own work committed");
    holder.await.expect("the held lease's task");
}
