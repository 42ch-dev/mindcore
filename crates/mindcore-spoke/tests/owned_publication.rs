//! The publication worker's own regressions: a fence the deadline stops must answer a typed refusal
//! instead of unwinding, the single document's I2 must run on the lease the worker still holds, and
//! a refused publication must release on that same lease.
//!
//! The host seams are the tests' own composition — [`HostServices`] is composed explicitly at the
//! boundary, and the cache that opens the store carries that same value — so a job runs on a thread
//! this suite controls. A second SQLite connection to the same database is the independent writer a
//! real daemon would meet.

use std::any::Any;
use std::future::Future;
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::{Duration, Instant};

use mindcore_spi::knowledge::{DocumentHead, DocumentRef};
use mindcore_spi::{Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, HostServices, Timer};
use mindcore_spoke::entry::gate::{self, GateRequest, Target};
use mindcore_spoke::entry::receipt::Receipt;
use mindcore_spoke::entry::{activation, TenantRepos};
use mindcore_sqlite::{ConnectionHandle, LocalExecutor, StoreError, TenantAuthorities};
use spoke_operations::SpokeResult;
use sqlx::sqlite::{SqliteConnectOptions, SqliteConnection};
use sqlx::{Connection as _, Row as _};

struct Fixture {
    _temp: tempfile::TempDir,
    db: Arc<mindcore_sqlite::TenantDb>,
    repos: Arc<TenantRepos>,
    store: Arc<mindcore_knowledge::store::GitDocumentStore>,
    _authorities: Arc<TenantAuthorities>,
}

/// The tenant's authority database, which a second connection opens as its own writer.
fn database(root: &Path) -> PathBuf {
    fn find(directory: &Path) -> Option<PathBuf> {
        for entry in std::fs::read_dir(directory)
            .expect("the root's entries")
            .flatten()
        {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path) {
                    return Some(found);
                }
            } else if path.extension().is_some_and(|end| end == "sqlite3") {
                return Some(path);
            }
        }
        None
    }
    find(root).expect("the tenant's database")
}

async fn fixture(around: Option<(Around, Arc<AtomicBool>)>) -> Fixture {
    let temp = tempfile::TempDir::new().expect("temporary root");
    let authorities = Arc::new(expect_ok(
        TenantAuthorities::open(temp.path().join("root")).await,
        "the authority root",
    ));
    let db = expect_ok(authorities.for_tenant("acme").await, "acme");
    expect_ok(activation::activate(&db.connection).await, "activate");
    let mut repos = TenantRepos::new(Arc::clone(&authorities));
    if let Some((around, armed)) = around {
        let services = HostServices::new(
            Arc::new(NeverTimer),
            Arc::new(Surrounding {
                path: database(temp.path()),
                connection: db.connection.clone(),
                armed,
                around,
            }),
        );
        repos = repos.with_host_services(services);
    }
    let repos = Arc::new(repos);
    let store = expect_ok(repos.for_tenant("acme").await, "the store");
    Fixture {
        _temp: temp,
        db,
        repos,
        store,
        _authorities: authorities,
    }
}

impl Fixture {
    fn services(&self) -> &HostServices {
        self.repos.services()
    }
}

fn body(collection: &str, entry_id: &str) -> Vec<u8> {
    format!(
        "---\ncanonical_path: {collection}/{entry_id}\nsummary: Test document\n---\n\n# Test Document\n\nOne line of prose.\n"
    )
    .into_bytes()
}

fn request<'a>(request_id: &'a str, digest: &'a str, entry_id: &'a str) -> GateRequest<'a> {
    GateRequest {
        principal_id: "prn_1",
        session_id: "sess_1",
        request_id,
        request_digest: digest,
        tool: "docs.put",
        targets: vec![Target {
            collection: "docs".to_owned(),
            entry_id: entry_id.to_owned(),
            base: None,
            bytes: body("docs", entry_id),
        }],
        dependencies: None,
        lease_expires_at: "2027-01-01T00:00:00.000Z",
    }
}

fn head(fixture: &Fixture, entry_id: &str) -> Option<DocumentHead> {
    fixture
        .store
        .head_sync(&DocumentRef {
            collection: "docs".to_owned(),
            entry_id: entry_id.to_owned(),
        })
        .expect("a head read")
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

/// A timer nothing waits on: these cases observe no host deadline of their own.
struct NeverTimer;

impl Timer for NeverTimer {
    fn sleep(&self, _duration: Duration) -> DeadlineTimer {
        DeadlineTimer::new(Box::pin(std::future::pending()))
    }
}

/// What the worker does around the job it is handed.
#[derive(Clone)]
enum Around {
    /// Hold SQLite's write fence for the whole job, as an independent writer would.
    Contend {
        connection: Arc<Mutex<Option<SqliteConnection>>>,
    },
    /// Read this request's intent row the instant the job returns, before the caller resumes.
    Probe {
        connection: Arc<Mutex<Option<SqliteConnection>>>,
        request_id: String,
        seen: Arc<Mutex<Option<(String, String)>>>,
    },
}

/// A host worker that runs each job on a thread of its own and surrounds it as [`Around`] says.
struct Surrounding {
    path: PathBuf,
    /// The tenant's connection, which tells this seam whether the job it was handed is the
    /// publication's: that job is the only one submitted while the caller holds the lease.
    connection: ConnectionHandle,
    /// Whether the independent writer still takes the fence: a test disarms it once the refusal it
    /// measures has been answered, so the recovery write runs against the database alone.
    armed: Arc<AtomicBool>,
    around: Around,
}

impl Surrounding {
    fn publication_in_flight(&self) -> bool {
        match LocalExecutor::run(
            self.connection
                .acquire_with_timeout(Duration::from_millis(5)),
        ) {
            Err(StoreError::AcquireTimeout) => true,
            Ok(lease) => {
                drop(lease);
                false
            }
            Err(_) => false,
        }
    }
}

impl Blocking for Surrounding {
    fn call(
        &self,
        job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
    ) -> BlockingOutcome<Box<dyn Any + Send>> {
        let slot = Arc::new(OutcomeSlot::default());
        let writer = Arc::clone(&slot);
        let path = self.path.clone();
        let around = self.around.clone();
        let publication = self.publication_in_flight();
        let hostile = publication
            && self.armed.load(Ordering::SeqCst)
            && matches!(around, Around::Contend { .. });
        std::thread::spawn(move || {
            if hostile {
                hold_write_fence(&around, &path);
            }
            let outcome =
                std::panic::catch_unwind(AssertUnwindSafe(job)).map_err(BlockingJoin::new);
            if hostile {
                release_write_fence(&around);
            }
            if let Around::Probe {
                connection,
                request_id,
                seen,
            } = &around
            {
                if publication {
                    if let Some(row) = read_intent(connection, &path, request_id) {
                        *seen.lock().expect("the probe slot") = Some(row);
                    }
                }
            }
            writer.set(outcome);
        });
        BlockingOutcome::new(Box::pin(SlotFuture { slot }))
    }
}

fn with_connection<T>(
    slot: &Arc<Mutex<Option<SqliteConnection>>>,
    path: &Path,
    run: impl FnOnce(&mut SqliteConnection) -> T,
) -> T {
    let mut slot = slot.lock().expect("the independent connection");
    if slot.is_none() {
        let options = SqliteConnectOptions::new().filename(path);
        *slot = Some(
            LocalExecutor::run(SqliteConnection::connect_with(&options))
                .expect("open the independent connection"),
        );
    }
    run(slot.as_mut().expect("an opened connection"))
}

fn hold_write_fence(around: &Around, path: &Path) {
    let Around::Contend { connection } = around else {
        return;
    };
    with_connection(connection, path, |connection| {
        LocalExecutor::run(sqlx::query("BEGIN IMMEDIATE").execute(&mut *connection))
            .expect("the independent writer takes the fence");
    });
}

fn release_write_fence(around: &Around) {
    let Around::Contend { connection } = around else {
        return;
    };
    let mut slot = connection.lock().expect("the independent connection");
    let connection = slot.as_mut().expect("an opened connection");
    LocalExecutor::run(sqlx::query("ROLLBACK").execute(&mut *connection))
        .expect("the independent writer releases the fence");
}

/// The intent row this request owns, read from the independent connection.
fn read_intent(
    connection: &Arc<Mutex<Option<SqliteConnection>>>,
    path: &Path,
    request_id: &str,
) -> Option<(String, String)> {
    with_connection(connection, path, |connection| {
        let row = LocalExecutor::run(
            sqlx::query(
                "SELECT state, COALESCE(receipt, '') AS receipt FROM write_intents \
                 WHERE request_id = ?",
            )
            .bind(request_id)
            .fetch_optional(&mut *connection),
        )
        .expect("read the intent row")?;
        Some((row.get::<String, _>(0), row.get::<String, _>(1)))
    })
}

/// One job's erased answer, written by its thread and read by the host's future.
#[derive(Default)]
struct OutcomeSlot {
    state: Mutex<SlotState>,
}

#[derive(Default)]
struct SlotState {
    outcome: Option<Result<Box<dyn Any + Send>, BlockingJoin>>,
    waker: Option<Waker>,
}

impl OutcomeSlot {
    fn set(&self, outcome: Result<Box<dyn Any + Send>, BlockingJoin>) {
        let mut state = self.state.lock().expect("the outcome slot");
        state.outcome = Some(outcome);
        let waker = state.waker.take();
        drop(state);
        if let Some(waker) = waker {
            waker.wake();
        }
    }
}

struct SlotFuture {
    slot: Arc<OutcomeSlot>,
}

impl Future for SlotFuture {
    type Output = Result<Box<dyn Any + Send>, BlockingJoin>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let mut state = self.slot.state.lock().expect("the outcome slot");
        if let Some(outcome) = state.outcome.take() {
            return Poll::Ready(outcome);
        }
        state.waker = Some(context.waker().clone());
        Poll::Pending
    }
}

/// A fence the deadline stops answers a typed refusal and never unwinds the caller; the pending
/// intent stays recoverable, so the same request publishes once the independent writer is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_publication_fence_the_deadline_stops_answers_a_refusal() {
    let armed = Arc::new(AtomicBool::new(true));
    let fixture = fixture(Some((
        Around::Contend {
            connection: Arc::new(Mutex::new(None)),
        },
        Arc::clone(&armed),
    )))
    .await;
    // The single window bounds the lease and the fence; the connection's own five-second policy
    // would let a busy `BEGIN` wait far longer than the assertion below allows.
    fixture
        .db
        .connection
        .set_acquire_timeout(Duration::from_millis(200))
        .expect("a short window");
    let started = Instant::now();
    let document = request(
        "req-contended",
        "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
        "spec.contended",
    );
    let answer = gate::write(
        &fixture.db.connection,
        &fixture.store,
        &document,
        fixture.services(),
    )
    .await;
    let elapsed = started.elapsed();
    assert!(
        matches!(answer, SpokeResult::Reject(_)),
        "a fence the deadline stopped is a refusal, never a panic: {answer:?}"
    );
    assert!(
        elapsed >= Duration::from_millis(150),
        "the fence waited for its deadline instead of failing before it: {elapsed:?}"
    );
    assert!(
        elapsed <= Duration::from_secs(2),
        "the fence did not outlive its deadline: {elapsed:?}"
    );
    assert!(
        head(&fixture, "spec.contended").is_none(),
        "a fence that never opened moved no head"
    );

    // The independent writer is gone with its job; the request whose fence failed is recoverable, and
    // the same request publishes once nothing holds the database.
    armed.store(false, Ordering::SeqCst);
    let replayed = gate::write(
        &fixture.db.connection,
        &fixture.store,
        &document,
        fixture.services(),
    )
    .await;
    assert!(
        matches!(replayed, SpokeResult::Ok(_)),
        "the request whose fence failed is recoverable: {replayed:?}"
    );
    assert!(
        head(&fixture, "spec.contended").is_some(),
        "the recovered write moved its head"
    );
}

/// The single document's receipt is already terminal when the publication worker returns: I2 ran on
/// the lease the worker still held, before the caller could see the answer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_publication_settles_its_receipt_inside_the_worker() {
    let seen = Arc::new(Mutex::new(None));
    let fixture = fixture(Some((
        Around::Probe {
            connection: Arc::new(Mutex::new(None)),
            request_id: "req-settled".to_owned(),
            seen: Arc::clone(&seen),
        },
        Arc::new(AtomicBool::new(true)),
    )))
    .await;

    let document = request(
        "req-settled",
        "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        "spec.settled",
    );
    let receipt = expect_ok(
        gate::write(
            &fixture.db.connection,
            &fixture.store,
            &document,
            fixture.services(),
        )
        .await,
        "the fresh publication",
    );
    match receipt {
        Receipt::Committed(outcomes) => assert!(outcomes[0].published),
        other => panic!("the publication answered {other:?}"),
    }
    assert_eq!(
        seen.lock().expect("the probe slot").clone(),
        Some(("settled".to_owned(), "committed".to_owned())),
        "the receipt is written by the worker, before it answers its caller"
    );
}

/// A refused publication runs the ordered release on the lease the same job holds, and the claim it
/// released lets the document be published by a later request.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_refused_publication_releases_on_the_lease_it_holds() {
    let fixture = fixture(None).await;
    let created = request(
        "req-first",
        "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc",
        "spec.release",
    );
    expect_ok(
        gate::write(
            &fixture.db.connection,
            &fixture.store,
            &created,
            fixture.services(),
        )
        .await,
        "the create",
    );
    // A second create of the same document is refused inside the worker, which rolls the fence back
    // and runs the release on that same lease before it answers.
    let refused = request(
        "req-refused",
        "dddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddddd",
        "spec.release",
    );
    let answer = gate::write(
        &fixture.db.connection,
        &fixture.store,
        &refused,
        fixture.services(),
    )
    .await;
    assert!(
        matches!(answer, SpokeResult::Reject(_)),
        "the second create is refused: {answer:?}"
    );
    assert!(
        !fixture.db.connection.is_closed(),
        "the refusal left the connection serving"
    );
    let third = request(
        "req-after",
        "eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee",
        "spec.after",
    );
    expect_ok(
        gate::write(
            &fixture.db.connection,
            &fixture.store,
            &third,
            fixture.services(),
        )
        .await,
        "a publish after the refusal",
    );
}

/// `close` waits for the lease a publication worker holds, so it cannot overtake the worker's own
/// cleanup or its receipt.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_waits_for_the_held_lease() {
    let fixture = fixture(None).await;
    let lease = fixture
        .db
        .connection
        .acquire()
        .await
        .expect("the only lease");
    let closer = fixture.db.connection.clone();
    let handle = tokio::spawn(async move { closer.close().await });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!handle.is_finished(), "close must wait for the lease");
    drop(lease);
    handle.await.expect("the close join").expect("the close");
    let document = request(
        "req-closed",
        "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
        "spec.closed",
    );
    let answer = gate::write(
        &fixture.db.connection,
        &fixture.store,
        &document,
        fixture.services(),
    )
    .await;
    assert!(
        matches!(answer, SpokeResult::Reject(_)),
        "a closed handle refuses new work: {answer:?}"
    );
}
