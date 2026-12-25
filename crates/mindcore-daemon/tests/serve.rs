//! The daemon end to end over a real socket: one stored entry read by a signed dialer, one
//! `SIGTERM` that exits 0 and takes the socket with it, and one second instance refused while the
//! first holds the store's lock.
//!
//! The binary is the one Cargo builds for this package, started with `--config` exactly as an
//! operator starts it. The fixture is the library's own write path: `MindStore::open`, a Mind
//! created for the peer's principal, one entry put through the `Mind` handle, then the store
//! closed so the daemon opens the same file.
//!
//! Both keys are throwaway seeds written here, never committed material: the daemon's seed file
//! holds the responder's, and the config's `[peers]` row holds the dialer's public key.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ed25519_dalek::SigningKey;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::UnixStream;
use tokio::sync::{mpsc, Notify};

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_daemon::transport::{SessionInvokeGate, UnixSocketTransport};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::catchup::catch_up_collection;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::{Mind, MindProviders, MindcoreServe, ServeFaces, SessionPorts};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_sqlite::minds::{knowledge_collection_of, CARRIER_ENTRY_ID};
use mindcore_sqlite::{write_entry, MindStore, TenantAuthorities};
use spoke_connect::core::derive_peer_id_from_ed25519_pubkey;
use spoke_connect::remote::{
    connect_remote_adapter, connect_responder, ConnectResponder, ConnectResponderOptions,
    MemoryAdmission, RemoteAdapter, RemoteAdapterOptions, RemoteIdentity,
    RemoteScopedKnowledgeFace, RemoteServePorts, Transport, TransportError,
};
use spoke_operations::{
    spoke_ok, spoke_reject, KnowledgeQueryPort, KnowledgeViewPort, ScopedKnowledgePort,
    SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{HostCapabilityManifest, KnowledgeEntry, KnowledgeViewRequest, Scope};

const STORE_FILE: &str = "mind.db";
const SOCKET_FILE: &str = "mind.sock";
const SECOND_SOCKET_FILE: &str = "second.sock";
const SEED_FILE: &str = "daemon.seed";
const JOURNAL_DIR: &str = "journal";

const PRINCIPAL: &str = "prn_serve";
/// The tenant the configured peer serves, and whose authority the fixture seeds.
const TENANT: &str = "acme";
const ENTRY_ID: &str = "ke_north_gate";
const SUMMARY: &str = "the north gate is shut after dusk";
/// The published document the standard view serves beside the stored note.
const DOC_ENTRY: &str = "spec.standard";
const DOC_SUMMARY: &str = "the standard brief";
const DOC_BODY: &str = "---\ncanonical_path: docs/standard.md\nsummary: the standard brief\n---\n\n# Standard\n\n## alpha {#alpha kind=policy}\n\nfirst alpha text\n\n## beta {#beta kind=policy}\n\nsecond beta text\n";
/// The document's two `##` sections: the standard outline has one handle per section.
const DOC_SECTIONS: usize = 2;

const DIALER_SEED: [u8; 32] = [0x42u8; 32];
const RESPONDER_SEED: [u8; 32] = [0xA7u8; 32];

/// The knowledge face's two flags: a scoped get is negotiated, so the dialer claims both.
const KNOWLEDGE_CAPABILITIES: [&str; 2] = ["spoke-knowledge", "spoke-knowledge-scoped"];
/// The same two flags plus the standard view: the overlapping regression negotiates both paths.
const STANDARD_CAPABILITIES: [&str; 3] = [
    "spoke-knowledge",
    "spoke-knowledge-scoped",
    "spoke-knowledge-view",
];

/// How long a start may take before the test calls it a failure, and how often it re-probes.
const CONNECT_BUDGET: Duration = Duration::from_secs(10);
const CONNECT_INTERVAL: Duration = Duration::from_millis(25);
/// How long an exit may take: a drain that never returns fails the test rather than hanging it.
const EXIT_BUDGET: Duration = Duration::from_secs(10);

/// A started daemon, killed on drop so a failed assertion cannot leave one serving.
struct Daemon {
    child: Child,
}

impl Daemon {
    fn spawn(config: &Path) -> Self {
        let child = Command::new(env!("CARGO_BIN_EXE_mindcore-daemon"))
            .arg("--config")
            .arg(config)
            .spawn()
            .expect("start the daemon");
        Self { child }
    }

    fn pid(&self) -> i32 {
        i32::try_from(self.child.id()).expect("a child pid fits in i32")
    }

    /// Waits for the daemon's exit, bounded: a regression that leaves the process running fails the
    /// test on the budget instead of blocking a worker thread forever. `try_wait` is polled because
    /// a blocking `wait` in an async test is exactly the hang this bound exists to prevent.
    async fn wait(&mut self) -> ExitStatus {
        let started = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().expect("poll the daemon") {
                return status;
            }
            assert!(
                started.elapsed() < EXIT_BUDGET,
                "the daemon did not exit within {EXIT_BUDGET:?}"
            );
            tokio::time::sleep(CONNECT_INTERVAL).await;
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn ok<T>(result: SpokeResult<T>, step: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => {
            panic!("{step} refused: {}: {}", reject.code, reject.message)
        }
    }
}

fn hex(bytes: &[u8; 32]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn public_key(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

/// The entry the fixture stores: one plain knowledge entry the served get reads back by id.
fn entry() -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some(SUMMARY.to_string()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from("north gate".to_string())
            .expect("a non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: ENTRY_ID.to_string(),
        entry_type: "note".to_string(),
        extensions: std::collections::HashMap::new(),
        modules: std::collections::HashMap::new(),
        owner: None,
        revision: Some(1),
        schema_version: std::num::NonZeroU64::new(1).expect("the wire baseline is not zero"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": "docs/ke_north_gate",
                "extensions": {"mindcore": {}},
            }))
            .expect("a valid Fact source anchor"),
        ),
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

/// The store the daemon serves: one Mind owned by the peer's principal with one entry put through
/// the `Mind` handle and one published document, closed before the daemon opens the same file.
async fn seed(dir: &Path) -> MindId {
    // `store_path` is the authority root, and the daemon serves the tenant's authority under it.
    // The fixture seeds that same file, so the Mind and entry it writes are the ones the served
    // face reads.
    let root = dir.join(STORE_FILE);
    std::fs::create_dir_all(&root).expect("create the authority root");
    let tenant_dir = root.join("tenants").join(TENANT);
    std::fs::create_dir_all(&tenant_dir).expect("create the tenant directory");
    let store = MindStore::open(&tenant_dir.join("authority.sqlite3"))
        .await
        .expect("open the tenant's authority");
    let owner = CallerId::new(PRINCIPAL);
    let mind = ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Serve".to_string()),
                owner: owner.clone(),
            },
        )
        .await,
        "create the Mind",
    );
    let handle = ok(Mind::open(&store, &owner, &mind.id).await, "open the Mind");
    ok(
        handle.knowledge_put(entry(), None, "serve-entry").await,
        "store the entry",
    );
    publish_document(&store, &root, &mind.id).await;
    store.close().await;
    mind.id
}

/// One published document into the Mind's own collection, its disclosure row, and the projection
/// walk: the standard view's L1 catalog reads exactly this head.
async fn publish_document(store: &MindStore, root: &Path, mind: &MindId) {
    let tenants = Arc::new(ok(
        TenantAuthorities::open(root.to_path_buf()).await,
        "the authority root",
    ));
    let repos = TenantRepos::new(Arc::clone(&tenants));
    let documents = ok(repos.for_tenant(TENANT).await, "the tenant repository");
    let collection = knowledge_collection_of(mind);
    let document = DocumentRef {
        collection: collection.clone(),
        entry_id: DOC_ENTRY.to_owned(),
    };
    let attempt = documents.begin_attempt().await.expect("an attempt");
    let staged = documents
        .stage(StageRequest {
            document: &document,
            path: &format!("docs/{DOC_ENTRY}.md"),
            bytes: DOC_BODY.as_bytes(),
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("a staged document");
    documents
        .publish(&attempt, &staged)
        .await
        .expect("a published head");
    {
        let mut lease = store
            .connection()
            .acquire()
            .await
            .expect("the store's connection");
        let mut guard = mindcore_sqlite::TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
            .await
            .expect("begin the disclosure row");
        ok(
            write_entry(
                &mut guard,
                &collection,
                KnowledgeEntry {
                    adoption_anchor: None,
                    body: Default::default(),
                    canonical_name: DOC_ENTRY.try_into().expect("a non-empty canonical name"),
                    created_at: None,
                    disclosure: None,
                    entry_id: DOC_ENTRY.to_owned(),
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
            .await,
            "the document's disclosure row",
        );
        guard.commit().await.expect("commit the disclosure row");
    }
    ok(
        catch_up_collection(&store.connection(), documents.as_ref(), &collection).await,
        "the projection walk",
    );
}

/// The config the daemon reads, written where a host would put it: one store, one socket, the
/// responder's seed file, the journal root and the one admitted peer.
fn config_text(dir: &Path, socket: &Path) -> String {
    let dialer = derive_peer_id_from_ed25519_pubkey(&public_key(&DIALER_SEED));
    format!(
        r#"
store_path = "{}"
socket_path = "{}"
host_id = "host-serve"

[identity]
seed_file = "{}"

[journal]
dir = "{}"

[peers."{dialer}"]
public_key = "{}"
principal = "{PRINCIPAL}"
tenant = "{TENANT}"
"#,
        dir.join(STORE_FILE).display(),
        socket.display(),
        dir.join(SEED_FILE).display(),
        dir.join(JOURNAL_DIR).display(),
        hex(&public_key(&DIALER_SEED)),
    )
}

fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, text).expect("write the file");
    path
}

/// Waits for the daemon to bind, and answers the stream that reached it: the successful probe is
/// the session's own stream, so no second connection is opened only to be abandoned.
async fn wait_for_socket(path: &Path) -> UnixStream {
    let started = Instant::now();
    loop {
        let fault = match UnixStream::connect(path).await {
            Ok(stream) => return stream,
            Err(fault) => fault,
        };
        assert!(
            started.elapsed() < CONNECT_BUDGET,
            "the daemon did not bind {} within {CONNECT_BUDGET:?}: {fault}",
            path.display()
        );
        tokio::time::sleep(CONNECT_INTERVAL).await;
    }
}

fn hello(capabilities: &[&str]) -> HostCapabilityManifest {
    serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": "serve-dialer",
        "roles": ["data-store"],
        "capabilities": capabilities,
        "namespaces": [],
        "extensions": {},
    }))
    .expect("the dialer's manifest matches the schema")
}

/// One signed session over `stream`, the dialer claiming the knowledge face's two flags.
async fn dial(stream: UnixStream) -> Arc<RemoteAdapter> {
    dial_claiming(stream, &KNOWLEDGE_CAPABILITIES).await
}

/// A dialer whose hello negotiates exactly `capabilities`, so a test can ask for a tool id too.
async fn dial_claiming(stream: UnixStream, capabilities: &[&str]) -> Arc<RemoteAdapter> {
    let responder_pubkey = public_key(&RESPONDER_SEED);
    connect_remote_adapter(RemoteAdapterOptions {
        transport: Arc::new(UnixSocketTransport::from_stream(stream)),
        local_identity: RemoteIdentity { seed: DIALER_SEED },
        local_manifest: hello(capabilities),
        remote_pubkey: responder_pubkey,
        allowlist: vec![derive_peer_id_from_ed25519_pubkey(&responder_pubkey)],
        invoke_timeout_ms: Some(10_000),
        capability_token: None,
    })
    .await
    .expect("the signed session must establish")
}

/// The responder's seed file, owner-only: the daemon refuses a seed group or other can read.
fn write_seed(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let seed = dir.join(SEED_FILE);
    std::fs::write(&seed, hex(&RESPONDER_SEED)).expect("write the seed");
    std::fs::set_permissions(&seed, std::fs::Permissions::from_mode(0o600))
        .expect("make the seed owner-only");
}

fn scope_of(scope_id: &str) -> Scope {
    serde_json::from_value(json!({ "scope_id": scope_id })).expect("scope JSON matches the schema")
}

/// The lock file inside the authority root: the daemon leaves it in place, and the root holds
/// exactly one file named `lock`.
fn lock_file(dir: &Path) -> PathBuf {
    let root = dir.join(STORE_FILE);
    let locks: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("read the authority root")
        .map(|entry| entry.expect("a directory entry").path())
        .filter(|path| path.file_name().and_then(|name| name.to_str()) == Some("lock"))
        .collect();
    assert_eq!(locks.len(), 1, "one lock file inside the root: {locks:?}");
    locks.into_iter().next().expect("one lock file")
}

/// The first thing a dialer does after its hello is invoke a tool the daemon advertises. The
/// daemon's gate holds the hello until `Surface::register` has run, so this cannot land in an empty
/// handler registry: the answer must come from the served path, never `op_unsupported`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_invoked_right_after_the_handshake_is_served() {
    let dir = TempDir::new().expect("a scratch directory");
    seed(dir.path()).await;
    write_seed(dir.path());
    let socket = dir.path().join(SOCKET_FILE);
    let config = write(dir.path(), "daemon.toml", &config_text(dir.path(), &socket));

    let _daemon = Daemon::spawn(&config);
    let adapter = dial_claiming(
        wait_for_socket(&socket).await,
        &[
            "spoke-knowledge",
            "spoke-knowledge-scoped",
            "tools.mindcore.recall_context",
        ],
    )
    .await;

    let answered = tokio::time::timeout(
        Duration::from_secs(10),
        adapter.invoke_tool("tools.mindcore.recall_context", json!({})),
    )
    .await
    .expect("an immediate tool invoke must answer, not hang");

    match answered {
        SpokeResult::Reject(reject) => {
            let text = format!("{reject:?}");
            assert!(
                !text.contains("op_unsupported") && !text.contains("no handler registered"),
                "the handler must be registered before the hello: {text}"
            );
        }
        SpokeResult::Ok(_) => {}
    }
}

/// The daemon's socket is owner-only whatever the umask of the shell that started it was: who may
/// connect is part of the process contract, and an integration test is the only place the real
/// binary's mode is observable.
#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_daemon_binds_an_owner_only_socket() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("a scratch directory");
    seed(dir.path()).await;
    write_seed(dir.path());
    let socket = dir.path().join(SOCKET_FILE);
    let config = write(dir.path(), "daemon.toml", &config_text(dir.path(), &socket));

    let daemon = Daemon::spawn(&config);
    wait_for_socket(&socket).await;

    let mode = std::fs::metadata(&socket)
        .expect("stat the socket")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600, "the socket is {mode:o}, not owner-only");
    drop(daemon);
}

/// A signed dialer reads a stored entry out of the daemon's own store, over the socket the daemon
/// bound: `get` answers the entry the fixture wrote, in the Mind the caller's grant admits it to.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_signed_dialer_reads_a_stored_entry_over_the_socket() {
    let dir = TempDir::new().expect("a scratch directory");
    let mind = seed(dir.path()).await;
    write_seed(dir.path());
    let socket = dir.path().join(SOCKET_FILE);
    let config = write(dir.path(), "daemon.toml", &config_text(dir.path(), &socket));

    let _daemon = Daemon::spawn(&config);
    let adapter = dial(wait_for_socket(&socket).await).await;

    let read = ok(
        adapter
            .get_knowledge_entry_in_scope(ENTRY_ID, Some(&scope_of(mind.as_str())))
            .await,
        "a get in the admitted Mind",
    );
    assert_eq!(read.entry_id, ENTRY_ID);
    assert_eq!(
        read.body.summary.as_deref(),
        Some(SUMMARY),
        "the daemon answered the entry the store holds"
    );
}

/// The process contract: a second daemon on the same store is refused with exit code 2 and binds
/// nothing, and the first takes `SIGTERM` as an exit 0 that removes its socket and keeps its lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_instance_is_refused_and_sigterm_stops_the_first() {
    let dir = TempDir::new().expect("a scratch directory");
    let _mind = seed(dir.path()).await;
    write_seed(dir.path());
    let socket = dir.path().join(SOCKET_FILE);
    let config = write(dir.path(), "daemon.toml", &config_text(dir.path(), &socket));

    let mut daemon = Daemon::spawn(&config);
    wait_for_socket(&socket).await;
    let lock = lock_file(dir.path());

    let second_socket = dir.path().join(SECOND_SOCKET_FILE);
    let second_config = write(
        dir.path(),
        "second.toml",
        &config_text(dir.path(), &second_socket),
    );
    let mut second = Daemon::spawn(&second_config);
    let refused = second.wait().await;
    assert_eq!(refused.code(), Some(2), "a held lock exits 2: {refused:?}");
    assert!(
        !second_socket.exists(),
        "the refused instance binds no socket"
    );

    let signalled = unsafe { libc::kill(daemon.pid(), libc::SIGTERM) };
    assert_eq!(signalled, 0, "SIGTERM reaches the daemon");
    let stopped = daemon.wait().await;
    assert!(stopped.success(), "the drain exits 0: {stopped:?}");
    assert!(
        !socket.exists(),
        "the drained daemon removes the socket it bound"
    );
    assert!(
        lock.exists(),
        "the lock file outlives the process: {}",
        lock.display()
    );
}
/// The session every in-process overlap test serves: the ports are composed per connection, so one
/// adapter, one gate and one responder share it.
const SESSION: &str = "1733020800000000000-1";
/// The bound on every coordination wait: a broken harness fails instead of hanging the worker.
const OVERLAP_BUDGET: Duration = Duration::from_secs(10);
/// The window request 2 must stay out of the provider while request 1 is blocked there.
const PROVIDER_WINDOW: Duration = Duration::from_secs(1);

/// The real scoped store, observed: the first list call is blocked and every provider entry is
/// announced, so a test can prove which request the store is serving.
struct ObservedScopedKnowledge {
    inner: Arc<dyn ScopedKnowledgePort + Send + Sync>,
    /// One signal per `list` call, carrying its 1-based entry index.
    entries: mpsc::UnboundedSender<usize>,
    /// The first list call is now blocked here.
    blocked: mpsc::UnboundedSender<()>,
    release: Notify,
    holding: AtomicBool,
    lists: AtomicUsize,
}

/// The receiving ends the test coordinates on.
struct ProviderSignals {
    entries: mpsc::UnboundedReceiver<usize>,
    blocked: mpsc::UnboundedReceiver<()>,
}

impl ObservedScopedKnowledge {
    fn new(inner: Arc<dyn ScopedKnowledgePort + Send + Sync>) -> (Self, ProviderSignals) {
        let (entries, entry_rx) = mpsc::unbounded_channel();
        let (blocked, blocked_rx) = mpsc::unbounded_channel();
        (
            Self {
                inner,
                entries,
                blocked,
                release: Notify::new(),
                holding: AtomicBool::new(false),
                lists: AtomicUsize::new(0),
            },
            ProviderSignals {
                entries: entry_rx,
                blocked: blocked_rx,
            },
        )
    }

    /// Let the blocked first request into the store.
    fn release(&self) {
        self.release.notify_one();
    }
}

#[async_trait::async_trait]
impl ScopedKnowledgePort for ObservedScopedKnowledge {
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
        self.inner
            .put_scoped_knowledge_entry(scope, entry, expected_base_revision)
            .await
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        let index = self.lists.fetch_add(1, Ordering::SeqCst) + 1;
        let _ = self.entries.send(index);
        if index == 1 && !self.holding.swap(true, Ordering::SeqCst) {
            let _ = self.blocked.send(());
            self.release.notified().await;
        }
        self.inner.list_scoped_knowledge_entries(scope).await
    }
}

/// The session's real ports, with only the scoped store observed: the real face's admission still
/// guards every call, and the view provider is the runtime's own so the standard projection runs.
struct ObservedPorts {
    inner: Arc<SessionPorts>,
    observed: Arc<ObservedScopedKnowledge>,
}

impl RemoteServePorts for ObservedPorts {
    fn as_scoped_knowledge(&self) -> Option<Arc<RemoteScopedKnowledgeFace>> {
        let face = self.inner.as_scoped_knowledge()?;
        Some(Arc::new(RemoteScopedKnowledgeFace {
            store: Arc::clone(&self.observed) as Arc<dyn ScopedKnowledgePort + Send + Sync>,
            admission: Arc::clone(&face.admission),
        }))
    }

    fn as_knowledge_view(&self) -> Option<&(dyn KnowledgeViewPort + Send + Sync)> {
        self.inner.as_knowledge_view()
    }
}

/// Reports every inbound invoke frame the responder reads, numbered in read order, so the test can
/// tell request 1's read from request 2's. It never holds or rewrites a frame.
struct ObservedTransport {
    inner: UnixSocketTransport,
    reads: mpsc::UnboundedSender<usize>,
    received: AtomicUsize,
}

/// Whether `frame` is an inbound invoke: the pinned five-field discriminator with a string `op`.
fn is_invoke(frame: &[u8]) -> bool {
    serde_json::from_slice::<Value>(frame).is_ok_and(|doc| {
        ["session_id", "sequence", "request_id", "op", "payload"]
            .iter()
            .all(|key| doc.get(key).is_some())
            && doc["op"].is_string()
    })
}

#[async_trait::async_trait]
impl Transport for ObservedTransport {
    async fn send(&self, envelope: &[u8]) -> Result<(), TransportError> {
        self.inner.send(envelope).await
    }

    async fn recv(&self) -> Result<Vec<u8>, TransportError> {
        let frame = self.inner.recv().await?;
        if is_invoke(&frame) {
            let index = self.received.fetch_add(1, Ordering::SeqCst) + 1;
            let _ = self.reads.send(index);
        }
        Ok(frame)
    }

    async fn close(&self) -> Result<(), TransportError> {
        self.inner.close().await
    }
}

/// One in-process signed session over a real socket pair. `gated` puts the production
/// `SessionInvokeGate` in the chain; `false` bypasses it, which is the fails-first control's shape.
struct Overlap {
    adapter: Arc<RemoteAdapter>,
    responder: Arc<ConnectResponder>,
    provider: Arc<ObservedScopedKnowledge>,
    provider_signals: ProviderSignals,
    reads: mpsc::UnboundedReceiver<usize>,
    _serve: MindcoreServe,
}

async fn open_overlap(dir: &Path, gated: bool) -> Overlap {
    let root = dir.join(STORE_FILE);
    let tenants = Arc::new(ok(
        TenantAuthorities::open(root.clone()).await,
        "the authority root",
    ));
    let store = MindStore::open(&root.join("tenants").join(TENANT).join("authority.sqlite3"))
        .await
        .expect("open the tenant's authority");
    let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
    let serve = match MindcoreServe::new(store, tenants, repos, false, |_targets: &[Value]| Ok(()))
    {
        SpokeResult::Ok(serve) => serve,
        SpokeResult::Reject(reject) => panic!("the serve assembly: {reject:?}"),
    };
    let faces = ServeFaces {
        manifest: hello(&STANDARD_CAPABILITIES),
        memory: None,
        knowledge: true,
        history: false,
        adoption: None,
        principals: principal_admission(),
        principal_tenants: Arc::new(
            [(PRINCIPAL.to_string(), TENANT.to_string())]
                .into_iter()
                .collect(),
        ),
        providers: MindProviders::default(),
        tools: Vec::new(),
    };
    let surface = ok(serve.surface(faces).await, "the served surface");
    let session = Arc::new(surface.ports_for_session(SESSION).await);
    let real = session
        .as_scoped_knowledge()
        .expect("the knowledge face is composed");
    let (observed, provider_signals) = ObservedScopedKnowledge::new(Arc::clone(&real.store));
    let observed = Arc::new(observed);
    let ports = Arc::new(ObservedPorts {
        inner: Arc::clone(&session),
        observed: Arc::clone(&observed),
    });

    let (client, server) = UnixStream::pair().expect("a socket pair");
    let (reads, read_rx) = mpsc::unbounded_channel();
    let transport = Arc::new(ObservedTransport {
        inner: UnixSocketTransport::from_stream(server),
        reads,
        received: AtomicUsize::new(0),
    });
    let chain: Arc<dyn Transport> = match gated {
        true => Arc::new(SessionInvokeGate::new(
            Arc::clone(&transport) as Arc<dyn Transport>,
            {
                let session = Arc::clone(&session);
                move || session.finish_request()
            },
        )),
        false => Arc::clone(&transport) as Arc<dyn Transport>,
    };
    let responder_pubkey = public_key(&RESPONDER_SEED);
    let responder = connect_responder(ConnectResponderOptions {
        transport: chain,
        identity: RemoteIdentity {
            seed: RESPONDER_SEED,
        },
        manifest: surface.manifest.clone(),
        allowlist: vec![derive_peer_id_from_ed25519_pubkey(&public_key(
            &DIALER_SEED,
        ))],
        peer_keys: HashMap::from([(
            derive_peer_id_from_ed25519_pubkey(&public_key(&DIALER_SEED)),
            public_key(&DIALER_SEED),
        )]),
        ports: Some(ports as Arc<dyn RemoteServePorts + Send + Sync>),
        assemble_view_policy: Some(mindcore_runtime::assemble_view_policy()),
        invoke_timeout_ms: Some(10_000),
    })
    .await;
    session.negotiation().bind(&responder);
    ok(surface.register(&responder), "install the served handlers");

    // The signed hello, session snapshot and every later envelope are authenticated end to end:
    // the adapter verifies the responder's signatures and the responder verifies ours.
    let adapter = connect_remote_adapter(RemoteAdapterOptions {
        transport: Arc::new(UnixSocketTransport::from_stream(client)),
        local_identity: RemoteIdentity { seed: DIALER_SEED },
        local_manifest: hello(&STANDARD_CAPABILITIES),
        remote_pubkey: responder_pubkey,
        allowlist: vec![derive_peer_id_from_ed25519_pubkey(&responder_pubkey)],
        invoke_timeout_ms: Some(10_000),
        capability_token: None,
    })
    .await
    .expect("the signed handshake must establish");
    Overlap {
        adapter,
        responder,
        provider: observed,
        provider_signals,
        reads: read_rx,
        _serve: serve,
    }
}

/// Wait for one coordination signal, bounded: a harness that never reaches it fails the test
/// instead of hanging the worker.
async fn next_signal<T>(rx: &mut mpsc::UnboundedReceiver<T>, context: &str) -> T {
    tokio::time::timeout(OVERLAP_BUDGET, rx.recv())
        .await
        .unwrap_or_else(|_| panic!("{context}: no signal within {OVERLAP_BUDGET:?}"))
        .unwrap_or_else(|| panic!("{context}: the signal channel closed"))
}

/// The host admission the in-process surface serves: the dialer's authenticated peer.
fn principal_admission() -> MemoryAdmission {
    let peer = derive_peer_id_from_ed25519_pubkey(&public_key(&DIALER_SEED));
    Arc::new(move |peered: &str| match peered == peer {
        true => spoke_ok(
            serde_json::from_value(json!({
                "principal_id": PRINCIPAL,
                "extensions": { "mindcore": { "tenant": TENANT } },
            }))
            .expect("the principal JSON matches the schema"),
        ),
        false => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peered} holds no workflow admission"),
            None,
        ),
    })
}

/// One session, coordinated overlap: request 1 is held *inside the provider* and request 2 is read
/// by the same session, over the same seeding and synchronization either way. `gated` selects
/// whether the production `SessionInvokeGate` sits in the chain: gated, request 2 must stay out of
/// the provider until request 1's signed response is sent, so the overlap covers the dispatch
/// interval the gate protects and both answers keep their own shape; bypassed, the same body proves
/// request 2 enters the provider while request 1 is blocked, and that its dispatch resets the
/// session-wide view-routing bit while request 1's standard view is in flight — the race the gate
/// prevents.
async fn assert_overlap(gated: bool) {
    let dir = TempDir::new().expect("a scratch directory");
    let mind = seed(dir.path()).await;
    let mut overlap = open_overlap(dir.path(), gated).await;
    let scope = scope_of(mind.as_str());
    let view: KnowledgeViewRequest = serde_json::from_value(json!({ "layers": ["l0", "l1"] }))
        .expect("the standard view JSON matches the schema");

    let first = tokio::spawn({
        let adapter = Arc::clone(&overlap.adapter);
        let scope = scope.clone();
        let view = view.clone();
        async move { adapter.list_knowledge_entries_view(&scope, view).await }
    });
    // Request 1 is inside the provider and blocked there.
    assert_eq!(
        next_signal(
            &mut overlap.provider_signals.entries,
            "the first provider entry"
        )
        .await,
        1,
        "request 1 is the first list the provider serves"
    );
    next_signal(
        &mut overlap.provider_signals.blocked,
        "the first provider call is blocked",
    )
    .await;
    // Consume request 1's own read event, so the next one cannot be mistaken for it.
    assert_eq!(
        next_signal(&mut overlap.reads, "request 1's invoke was read").await,
        1,
        "request 1 is the first invoke the session read"
    );

    // Request 2 reaches the same session while request 1 is still blocked in the provider.
    let second = tokio::spawn({
        let adapter = Arc::clone(&overlap.adapter);
        let scope = scope.clone();
        async move { KnowledgeQueryPort::list_knowledge_entries(&*adapter, &scope).await }
    });
    assert_eq!(
        next_signal(&mut overlap.reads, "the session reads request 2's invoke").await,
        2,
        "the second read is request 2, not a queued event of request 1"
    );

    // The gate keeps request 2 out of the provider until request 1's answer is sent; the bypassed
    // control enters the provider while request 1 is still blocked there.
    match gated {
        true => {
            let entered =
                tokio::time::timeout(PROVIDER_WINDOW, overlap.provider_signals.entries.recv())
                    .await;
            assert!(
                entered.is_err(),
                "request 2 entered the provider while request 1 was blocked: {entered:?}"
            );
        }
        false => {
            let entered =
                tokio::time::timeout(PROVIDER_WINDOW, overlap.provider_signals.entries.recv())
                    .await
                    .unwrap_or_else(|_| {
                        panic!(
                            "a bypassed gate admits request 2 into the provider within \
                             {PROVIDER_WINDOW:?}"
                        )
                    })
                    .expect("the provider entry signal stays open");
            assert_eq!(
                entered, 2,
                "request 2 is the second list the provider serves"
            );
        }
    }

    overlap.provider.release();
    let standard = first.await.expect("the first task");
    let legacy = ok(second.await.expect("the second task"), "the legacy answer");

    if gated {
        let standard = ok(standard, "the standard answer");
        // The standard answer: v1 ids only, and the document card the view projected from the
        // published head — its compiled name and outline are values the legacy row does not carry.
        assert!(!standard.is_empty(), "the standard list");
        for item in &standard {
            assert!(
                item.entry_id.starts_with("v1:"),
                "a standard answer carries v1 ids only, got {}",
                item.entry_id
            );
        }
        let document = standard
            .iter()
            .find(|item| item.entry_type == "spec")
            .unwrap_or_else(|| panic!("the standard document card: {standard:?}"));
        assert_eq!(
            document.canonical_name.as_str(),
            "docs/standard.md",
            "the compiled document name, not the legacy row's"
        );
        assert_eq!(
            document.summary.as_deref(),
            Some(DOC_SUMMARY),
            "the compiled document summary"
        );
        assert_eq!(
            document.outline.as_ref().map(Vec::len),
            Some(DOC_SECTIONS),
            "the standard outline has one handle per section"
        );
    } else {
        // Request 2 is the legacy bare list: its dispatch probes the scoped knowledge face, and
        // that probe resets the session-wide `view_request` routing bit while request 1's standard
        // view is still in flight. Request 1's projection then finds no catalog issued for its
        // entry revision. That routing race is what the gate prevents, so the bypassed control
        // asserts the refusal where the gated run asserts the shape.
        match standard {
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::KnowledgeEntryNotFound,
                "the bypassed dispatch reset the session's view routing while request 1 was in \
                 flight: {}: {}",
                reject.code,
                reject.message
            ),
            SpokeResult::Ok(_) => panic!(
                "a bypassed gate must lose request 1's view routing: the standard shape survived"
            ),
        }
    }

    // The legacy answer: the store's own bare rows, none of them a standard id. The bare list
    // carries no document, so a document card here would be the standard answer.
    assert!(!legacy.is_empty(), "the legacy list");
    for entry in &legacy {
        assert!(
            !entry.entry_id.starts_with("v1:"),
            "a legacy answer keeps its bare ids, got {}",
            entry.entry_id
        );
        assert_ne!(
            entry.entry_id, DOC_ENTRY,
            "the bare list carries no document"
        );
    }
    for expected in [CARRIER_ENTRY_ID, ENTRY_ID] {
        assert!(
            legacy.iter().any(|entry| entry.entry_id == expected),
            "the legacy list keeps {expected}: {legacy:?}"
        );
    }

    overlap.adapter.close();
    overlap.responder.close();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn overlapping_standard_and_legacy_invokes_keep_their_own_shapes() {
    assert_overlap(true).await;
}

/// The fails-first control: the same overlap body with the production gate bypassed admits
/// request 2 into the provider while request 1 is still blocked there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bypassed_gate_admits_the_second_invoke_into_the_provider() {
    assert_overlap(false).await;
}

/// A host database this build cannot serve fails the start with its typed schema facts: the
/// operator learns the kind and the offending version, not only the generic incompatibility text.
#[tokio::test]
async fn a_newer_host_store_names_its_schema_kind_and_version() {
    use mindcore_daemon::lock::StoreLock;
    use sqlx::Connection as _;

    let dir = TempDir::new().expect("a scratch directory");
    let root = dir.path().join(STORE_FILE);
    std::fs::create_dir_all(&root).expect("create the authority root");
    let database = mindcore_daemon::lock::host_database(&root);
    MindStore::open(&database)
        .await
        .expect("create the host store")
        .close()
        .await;
    // An outside writer's own connection: a pool would need a SQLx runtime feature the libraries
    // no longer enable, and one connection is all this seed needs.
    let mut writer = sqlx::sqlite::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new().filename(&database),
    )
    .await
    .expect("open a raw connection on the host store");
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (9999, 'newer than this build', TRUE, X'00', -1)",
    )
    .execute(&mut writer)
    .await
    .expect("record a version this build does not embed");
    writer.close().await.expect("close the outside writer");

    write_seed(dir.path());
    let socket = dir.path().join(SOCKET_FILE);
    let config = mindcore_daemon::config::load(&write(
        dir.path(),
        "daemon.toml",
        &config_text(dir.path(), &socket),
    ))
    .expect("the config loads");
    let store_path = mindcore_daemon::lock::canonical_store_path(&config.store_path)
        .expect("the canonical root");
    let lock = StoreLock::acquire(&store_path).expect("the start's lock");

    let error = mindcore_daemon::serve::run(config, store_path, lock)
        .await
        .expect_err("a newer host store must not serve");
    let mindcore_daemon::DaemonError::Store(message) = error else {
        panic!("expected a store failure, got {error:?}");
    };
    assert!(
        message.contains("schema_newer"),
        "the typed kind is named: {message}"
    );
    assert!(
        message.contains("9999"),
        "the offending version is named: {message}"
    );
    assert!(
        message.contains("applied") && message.contains("embedded"),
        "the compared sets are named: {message}"
    );
}
