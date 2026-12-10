#![cfg(feature = "serving")]
//! M25 wp2 three-form parity: the shared P1–P20 vectors on the in-process facade and the
//! composed SPOKE responder, plus the generated-type round trips of the wp1 conformance
//! vectors (V1–V4, V21).
//!
//! The fixture set is `tests/fixtures/m25/parity/vectors.json`; its README is the format
//! contract the Node slice will read. This harness seeds the described tenant, drives both
//! forms over one fixture database and asserts, per step, that the answers agree after
//! canonical encoding and that the vector's own expectation holds. Frame vectors also run
//! under `reflections = true`, with `frame_tool::assemble(…, true, …)` as the third form, so
//! the facade cannot silently diverge from the served tool.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ed25519_dalek::SigningKey;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_knowledge::standard_id::encode as encode_id;
use mindcore_runtime::scoped_read::{write_receipt_value, ContainerAfter};
use mindcore_runtime::tools::{
    ASSEMBLE_MIND_FRAME, DELETE_KNOWLEDGE_DOCUMENT, KNOWLEDGE_HISTORY_GET, KNOWLEDGE_WRITE_RECEIPT,
    READ_CONTAINER_VIEW,
};
use mindcore_runtime::{
    frame_tool, journal_dir, Capture, Mind, MindcoreServe, MindcoreSurface, ScopedKnowledge,
    ServeFaces, SessionNegotiation,
};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
use mindcore_spoke::carrier::{self, ViewLayer};
use mindcore_spoke::entry::catchup::catch_up_collection;
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::{MemoryAdapter, MemoryStage, MindKnowledgePort};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{
    bind_caller, write_entry, ConnectionHandle, MindStore, RoutedKnowledgeStore, TenantAuthorities,
};
use spoke_connect::core::derive_peer_id_from_ed25519_pubkey;
use spoke_connect::remote::{
    connect_remote_adapter, connect_responder, loopback_transport_pair, ConnectResponder,
    ConnectResponderOptions, MemoryAdmission, RemoteAdapter, RemoteAdapterOptions,
    RemoteAdapterState, RemoteIdentity,
};
use spoke_operations::{
    spoke_ok, KnowledgeQueryPort, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::{
    AssembleResponse, HostCapabilityManifest, KnowledgeHydrateRequest, KnowledgeHydrateResponse,
    KnowledgeViewEntry, KnowledgeViewRequest, Principal, Scope,
};
use sqlx::Row;

const SPEC: &str = include_str!("fixtures/m25/parity/vectors.json");
const CONFORMANCE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../mindcore-spoke/tests/fixtures/m25/conformance"
);
const DIALER_SEED: [u8; 32] = [0x31u8; 32];
/// The knowledge flags and every tool the parity vectors invoke.
const DIALER_CAPABILITIES: [&str; 8] = [
    "spoke-knowledge",
    "spoke-knowledge-scoped",
    "spoke-knowledge-view",
    "tools.mindcore.assemble_mind_frame",
    "tools.mindcore.read_container_view",
    "tools.mindcore.knowledge_history_get",
    "tools.mindcore.delete_knowledge_document",
    "tools.mindcore.knowledge_write_receipt",
];
const RESPONDER_SEED: [u8; 32] = [0xB4u8; 32];
const SESSION: &str = "1733020800000000000-parity";

// ---------------------------------------------------------------------------------------------
// The fixture format
// ---------------------------------------------------------------------------------------------

/// One served form's live loopback session: the dialer, the responder and the surface whose
/// handlers the responder carries.
struct Session {
    adapter: Arc<RemoteAdapter>,
    _responder: Arc<ConnectResponder>,
    _surface: MindcoreSurface,
}

#[derive(Debug, Clone, Deserialize)]
struct Spec {
    format: String,
    now: String,
    tenant: String,
    owner: String,
    subject: String,
    foreign_owner: String,
    shared_collection: String,
    minds: BTreeMap<String, String>,
    seed: SeedSpec,
    documents: Vec<DocumentSpec>,
    vectors: Vec<Vector>,
}

/// The parity-relevant seed state: every value a consumer must reproduce, not only the
/// documents. `construction` states the operation order in words; the fields are the data.
#[derive(Debug, Clone, Deserialize)]
struct SeedSpec {
    owner_grant: GrantSpec,
    carrier: Value,
    foreign_grant: GrantSpec,
    #[serde(default)]
    shared_collection_access: bool,
    activation: String,
    reflections: ReflectionSpec,
}

#[derive(Debug, Clone, Deserialize)]
struct GrantSpec {
    capabilities: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct ReflectionSpec {
    basis: BasisSpec,
    profile: ProfileSpec,
    grant: Vec<String>,
    generate: GenerateSpec,
    capture: CaptureSpec,
}

impl ReflectionSpec {
    fn grant_capabilities(&self) -> Vec<&str> {
        self.grant.iter().map(String::as_str).collect()
    }
}

#[derive(Debug, Clone, Deserialize)]
struct BasisSpec {
    record_id: String,
    kind: String,
    text: String,
}

#[derive(Debug, Clone, Deserialize)]
struct ProfileSpec {
    kind: String,
    document: Value,
}

#[derive(Debug, Clone, Deserialize)]
struct GenerateSpec {
    idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CaptureSpec {
    source_id: String,
    idempotency_key: String,
    review_idempotency_key: String,
}

#[derive(Debug, Clone, Deserialize)]
struct DocumentSpec {
    mind: String,
    collection: String,
    entry_id: String,
    /// The declared store path; the default is `docs/<entry_id>.md`.
    #[serde(default)]
    path: Option<String>,
    body: String,
    #[serde(default = "direct_write")]
    write: String,
}

impl DocumentSpec {
    fn resolved_path(&self) -> String {
        self.path
            .clone()
            .unwrap_or_else(|| format!("docs/{}.md", self.entry_id))
    }
}

fn direct_write() -> String {
    "direct".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
struct Vector {
    id: String,
    #[serde(default)]
    requires: Vec<String>,
    /// A fixture-state operation applied once, before the vector's first step on any form.
    #[serde(default)]
    prelude: Option<Prelude>,
    steps: Vec<Step>,
}

#[derive(Debug, Clone, Deserialize)]
struct Prelude {
    op: String,
    mind: String,
    entry_id: String,
    path: String,
    body: String,
}

#[derive(Debug, Clone, Deserialize)]
struct Step {
    op: String,
    #[serde(default = "default_mind")]
    mind: String,
    #[serde(default)]
    args: Value,
    #[serde(rename = "argsChecks", default)]
    args_checks: BTreeMap<String, Value>,
    #[serde(default)]
    expect: Option<Expectation>,
}

fn default_mind() -> String {
    "a".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
struct Expectation {
    kind: String,
    #[serde(default)]
    canonical: Option<Value>,
    #[serde(rename = "sameAs", default)]
    same_as: Option<String>,
    #[serde(default)]
    ignore: Vec<String>,
    #[serde(default)]
    checks: BTreeMap<String, Value>,
    #[serde(default)]
    excludes: Option<String>,
    #[serde(default)]
    code: Option<String>,
    #[serde(default)]
    details: Option<Value>,
    #[serde(rename = "detailsAbsent", default)]
    details_absent: bool,
    #[serde(rename = "messagePrefix", default)]
    message_prefix: Option<String>,
    /// A complete canonical answer read from the parity fixture directory.
    #[serde(rename = "canonicalFile", default)]
    canonical_file: Option<String>,
}

#[derive(Debug, Clone)]
enum Answer {
    Value(Value),
    Refusal {
        code: String,
        message: String,
        details: Option<Value>,
    },
}

impl Answer {
    fn from(result: SpokeResult<Value>) -> Self {
        match result {
            SpokeResult::Ok(value) => Self::Value(value),
            SpokeResult::Reject(reject) => Self::Refusal {
                code: reject.code.as_str().to_owned(),
                message: reject.message,
                details: reject.details.map(Value::Object),
            },
        }
    }

    fn value(&self) -> &Value {
        match self {
            Self::Value(value) => value,
            Self::Refusal { code, .. } => panic!("expected a value, got the {code} refusal"),
        }
    }
}

fn canonical(value: &Value) -> String {
    serde_json::to_string(value).expect("a JSON value encodes canonically")
}

/// `details` compared canonically, `None` as JSON null so absent and null stay distinct.
fn canonical_details(details: &Option<Value>) -> String {
    match details {
        Some(details) => canonical(details),
        None => "null".to_owned(),
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

// ---------------------------------------------------------------------------------------------
// Tokens
// ---------------------------------------------------------------------------------------------

#[derive(Default, Clone)]
struct VectorRun {
    args: Vec<Value>,
    answers: Vec<Answer>,
}

type Runs = HashMap<String, VectorRun>;

/// Resolve every token in `value` against the runs of one form. `current` is the vector being
/// executed, whose earlier steps are visible to later ones.
fn resolve(spec: &Spec, runs: &Runs, value: &Value) -> Value {
    match value {
        Value::Array(items) => {
            Value::Array(items.iter().map(|item| resolve(spec, runs, item)).collect())
        }
        Value::Object(object) if object.len() == 1 => {
            let (token, argument) = object.iter().next().expect("one member");
            match token.as_str() {
                "$mind" => json!(mind_id(spec, argument.as_str().expect("a logical mind"))),
                "$primary" => json!(primary_collection(
                    spec,
                    argument.as_str().expect("a logical mind")
                )),
                "$shared" => json!(spec.shared_collection),
                "$subject" => json!(spec.subject),
                "$now" => json!(spec.now),
                "$v1" => {
                    let pair = argument.as_array().expect("a [mind, entry] pair");
                    let mind = pair[0].as_str().expect("the logical mind");
                    let entry = pair[1].as_str().expect("the local entry id");
                    json!(encode_id(&mind_id(spec, mind), entry).expect("an encodable identity"))
                }
                "$args" => {
                    let object = argument.as_object().expect("$args takes an object");
                    let vector = object["vector"].as_str().expect("the source vector");
                    let mut base = runs
                        .get(vector)
                        .and_then(|run| run.args.first())
                        .cloned()
                        .unwrap_or_else(|| panic!("$args needs {vector}'s resolved arguments"));
                    if let Some(set) = object.get("set").and_then(Value::as_object) {
                        for (key, value) in set {
                            base[key] = resolve(spec, runs, value);
                        }
                    }
                    base
                }
                "$ref" => {
                    let object = argument.as_object().expect("$ref takes an object");
                    let vector = object["vector"].as_str().expect("the source vector");
                    let step = object.get("step").and_then(Value::as_u64).unwrap_or(0) as usize;
                    let path = object.get("path").and_then(Value::as_str).unwrap_or("");
                    let run = runs
                        .get(vector)
                        .unwrap_or_else(|| panic!("$ref needs {vector} to have run"));
                    let answer = run
                        .answers
                        .get(step)
                        .unwrap_or_else(|| panic!("$ref needs {vector}'s step {step} to have run"));
                    let mut target = answer
                        .value()
                        .pointer(path)
                        .unwrap_or_else(|| panic!("$ref path {path} names nothing"))
                        .clone();
                    if let Some(set) = object.get("set").and_then(Value::as_object) {
                        let object = target
                            .as_object_mut()
                            .unwrap_or_else(|| panic!("$ref path {path} names no object"));
                        for (key, value) in set {
                            object.insert(key.clone(), resolve(spec, runs, value));
                        }
                    }
                    target
                }
                _ => Value::Object(
                    object
                        .iter()
                        .map(|(key, value)| (key.clone(), resolve(spec, runs, value)))
                        .collect(),
                ),
            }
        }
        Value::Object(object) => Value::Object(
            object
                .iter()
                .map(|(key, value)| (key.clone(), resolve(spec, runs, value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

fn mind_id(spec: &Spec, key: &str) -> String {
    spec.minds
        .get(key)
        .unwrap_or_else(|| panic!("the fixture declares no Mind {key}"))
        .clone()
}

fn primary_collection(spec: &Spec, key: &str) -> String {
    knowledge_collection_of(&MindId::new(mind_id(spec, key)))
}

fn scope_of(mind: &str) -> Scope {
    serde_json::from_value(json!({ "scope_id": mind })).expect("scope JSON")
}

fn principal_of(spec: &Spec) -> Principal {
    serde_json::from_value(json!({
        "principal_id": spec.owner,
        "extensions": { "mindcore": { "tenant": spec.tenant } },
    }))
    .expect("principal JSON")
}

// ---------------------------------------------------------------------------------------------
// The fixture
// ---------------------------------------------------------------------------------------------

/// The exclusive claim one seed root carries for its lifetime: a second invocation names the
/// same directory and is refused before it writes anything.
const SEED_LOCK: &str = ".mindcore-parity-seed.lock";

/// Claim a fresh seed root: it must be absent or empty, and exactly one caller wins the claim.
///
/// The emptiness check refuses a root that already holds any output — `authority/`, `journal/`,
/// `parity-seed.json` or anything else — rather than mixing new state into it. The `create_new`
/// lock then closes the race: two callers that both saw an absent or empty root cannot both own
/// it.
fn claim_seed_root(root: &Path) -> Result<(), String> {
    if root.exists() {
        let mut entries = std::fs::read_dir(root)
            .map_err(|error| format!("the seed root {} cannot be read: {error}", root.display()))?;
        if entries.next().is_some() {
            return Err(format!(
                "the seed root {} must be empty: it already holds an entry",
                root.display()
            ));
        }
    } else {
        std::fs::create_dir_all(root).map_err(|error| {
            format!(
                "the seed root {} could not be created: {error}",
                root.display()
            )
        })?;
    }
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(root.join(SEED_LOCK))
        .map_err(|error| {
            format!(
                "the seed root {} is already claimed: {error}",
                root.display()
            )
        })?;
    Ok(())
}

struct Fixture {
    /// The throwaway root the fixture owns; `None` when the seed entrypoint named a kept root.
    _dir: Option<TempDir>,
    /// The fixture root: `<root>/authority` is the authority root and `<root>/journal` the
    /// publisher root.
    root: PathBuf,
    /// The reflection setting the fixture was opened with.
    reflections: bool,
    spec: Spec,
    /// The tenant database file, so a second serve setting can open the same state.
    db_path: std::path::PathBuf,
    tenants: Arc<TenantAuthorities>,
    connection: ConnectionHandle,
    repos: Arc<TenantRepos>,
    principal: Principal,
    minds: Vec<(String, Mind)>,
    foreign: HashMap<String, Answer>,
    /// The reflection image the fixture generated. The state is seeded identically in both serve
    /// settings, so the setting is the only variable between them.
    reflection: ReflectionSeeded,
    /// The primary served form, at the setting the fixture was opened with.
    session: Session,
}

impl Fixture {
    async fn open(spec: Spec, reflections: bool) -> Self {
        let dir = TempDir::new().expect("temporary authority root");
        let root = dir.path().to_path_buf();
        Self::open_at(spec, reflections, root, Some(dir)).await
    }

    /// Build the declared fixture under a caller-named root and keep it. The binding-form seed
    /// entrypoint uses this: the tenant stays on disk for the Node harness to open.
    async fn open_kept(spec: Spec, reflections: bool, root: PathBuf) -> Self {
        Self::open_at(spec, reflections, root, None).await
    }

    async fn open_at(spec: Spec, reflections: bool, root: PathBuf, dir: Option<TempDir>) -> Self {
        if let Err(reason) = claim_seed_root(&root) {
            panic!("{reason}");
        }
        // The reflection capture's review settles through the host's journal publisher, which
        // requires its root to exist before publication.
        std::fs::create_dir_all(root.join("journal")).expect("the journal root");
        let tenants = Arc::new(expect_ok(
            TenantAuthorities::open(root.join("authority")).await,
            "the authority root",
        ));
        let authority = expect_ok(tenants.for_tenant(&spec.tenant).await, "the tenant");
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the tenant store");
        let connection = store.connection();
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        let document_store = expect_ok(repos.for_tenant(&spec.tenant).await, "the repository");

        for (key, owner) in [
            ("a", spec.owner.as_str()),
            ("b", spec.owner.as_str()),
            ("foreign", spec.foreign_owner.as_str()),
        ] {
            create_mind(&connection, &mind_id(&spec, key), owner).await;
        }
        assert_carrier_seed(&connection, &spec).await;
        assert_owner_grant_seed(&connection, &spec).await;
        // P16's Mind is visible at the registry read (a live grant for the caller) but grants no
        // knowledge_read, so the open succeeds and the view answers the generic NOT_AUTHORIZED.
        seed_grant(
            &connection,
            &mind_id(&spec, "foreign"),
            &spec.owner,
            &spec
                .seed
                .foreign_grant
                .capabilities
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )
        .await;
        let subject = serde_json::from_value(json!({
            "principal_id": spec.owner,
            "extensions": {},
        }))
        .expect("subject principal");
        let mut lease = connection.acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin the subject");
        expect_ok(
            MemoryAdapter::new(false)
                .ensure_subject(
                    &mut tx,
                    &subject,
                    json!({ "space_id": mind_id(&spec, "a"), "subject_id": spec.subject }),
                )
                .await,
            "the fixture subject",
        );
        tx.commit().await.expect("commit the subject");
        drop(lease);

        let mut shared_seeded = false;
        for document in &spec.documents {
            let collection = match document.collection.as_str() {
                "primary" => primary_collection(&spec, &document.mind),
                "shared" => {
                    shared_seeded = true;
                    spec.shared_collection.clone()
                }
                other => panic!("the fixture names an unknown collection {other}"),
            };
            match document.write.as_str() {
                "direct" => {
                    publish_document(
                        &connection,
                        document_store.as_ref(),
                        &collection,
                        &document.entry_id,
                        &document.resolved_path(),
                        &document.body,
                    )
                    .await;
                }
                "gate" => continue,
                other => panic!("the fixture names an unknown write path {other}"),
            }
        }
        if shared_seeded {
            assert!(
                spec.seed.shared_collection_access,
                "a shared document needs the declared shared_collection_access row"
            );
            sqlx::query(
                "INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)",
            )
            .bind(&spec.shared_collection)
            .bind(mind_id(&spec, "a"))
            .execute(&mut *connection.acquire().await.expect("conn"))
            .await
            .expect("admit the shared collection");
        }
        assert!(
            spec.seed.activation == "after-direct-documents-before-gate-documents",
            "the fixture declares the activation order the harness applies"
        );
        expect_ok(
            mindcore_spoke::entry::activation::activate(&connection).await,
            "activate the tenant's claims",
        );
        for document in spec
            .documents
            .iter()
            .filter(|document| document.write == "gate")
        {
            let mut scope = scope_of(&mind_id(&spec, &document.mind));
            bind_caller(&mut scope, &spec.owner, &spec.tenant, SESSION);
            seed_gated_document(
                &tenants,
                &repos,
                &scope,
                &document.entry_id,
                &document.resolved_path(),
                &format!("parity-seed-{}", document.entry_id),
                &document.body,
            )
            .await;
        }
        seed_reflection_state(&connection, &spec).await;
        seed_grant(
            &connection,
            &mind_id(&spec, "a"),
            &spec.owner,
            &spec.seed.reflections.grant_capabilities(),
        )
        .await;

        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&tenants)));
        let port = Arc::new(MindKnowledgePort::new(
            Arc::clone(&tenants),
            Arc::clone(&repos),
            routed.clone(),
            routed,
        ));
        let principal = principal_of(&spec);
        let mut minds = Vec::new();
        let mut foreign = HashMap::new();
        for key in ["a", "b", "foreign"] {
            let id = mind_id(&spec, key);
            match Mind::open_authenticated(&store, principal.clone(), &id, &repos).await {
                SpokeResult::Ok(mind) => {
                    let scoped = Arc::new(ScopedKnowledge::new(
                        Arc::clone(&port),
                        Arc::new(SessionNegotiation::new(Vec::new())),
                    ));
                    let mind = mind
                        .with_scoped_knowledge(scoped)
                        .with_journal_publisher(journal_dir(root.join("journal")));
                    minds.push((key.to_owned(), mind));
                }
                SpokeResult::Reject(reject) => {
                    foreign.insert(
                        key.to_owned(),
                        Answer::Refusal {
                            code: reject.code.as_str().to_owned(),
                            message: reject.message,
                            details: reject.details.map(Value::Object),
                        },
                    );
                }
            }
        }

        // Equivalent state in both serve settings: the reflection is always generated through
        // the production path, so a setting comparison never confuses state with enablement.
        let reflection = seed_reflection_image(&connection, &spec, mind_by_key(&minds, "a")).await;

        let serve = expect_ok(
            MindcoreServe::new(
                store,
                Arc::clone(&tenants),
                Arc::clone(&repos),
                reflections,
                |_| Ok(()),
            ),
            "the serve assembly",
        );
        let surface = expect_ok(
            serve.surface(faces_for(&spec)).await,
            "the composed surface",
        );
        let advertised: Vec<&str> = surface
            .manifest
            .capabilities
            .iter()
            .map(|capability| capability.as_str())
            .collect();
        assert!(
            advertised.contains(&"spoke-knowledge-view"),
            "the composed face advertises the standard view: {advertised:?}"
        );
        assert!(
            !advertised.contains(&"spoke-baseline"),
            "M25 never advertises spoke-baseline: {advertised:?}"
        );
        let session = connect_session(surface).await;

        Self {
            _dir: dir,
            root,
            reflections,
            spec,
            db_path: authority.directory.join("authority.sqlite3"),
            tenants,
            connection,
            repos,
            principal,
            minds,
            foreign,
            reflection,
            session,
        }
    }

    fn mind(&self, key: &str) -> &Mind {
        mind_by_key(&self.minds, key)
    }

    fn logical_mind(&self, key: &str) -> String {
        mind_id(&self.spec, key)
    }

    /// Apply one declared fixture-state operation. A prelude runs once per fixture, before the
    /// vector's first step on any form.
    async fn apply_prelude(&self, prelude: &Prelude) {
        match prelude.op.as_str() {
            "advance_document" => {
                advance_document(
                    &self.connection,
                    &self.repos,
                    &self.spec,
                    &prelude.mind,
                    &prelude.entry_id,
                    &prelude.path,
                    &prelude.body,
                )
                .await
                .expect("the fixture prelude advances");
            }
            other => panic!("the fixture names an unknown prelude {other}"),
        }
    }
}

/// Advance one document exactly one revision from its seeded revision 1 and re-project it.
/// Shared by the reference harness and the binding form's prelude entrypoint.
async fn advance_document(
    connection: &ConnectionHandle,
    repos: &Arc<TenantRepos>,
    spec: &Spec,
    mind: &str,
    entry_id: &str,
    path: &str,
    body: &str,
) -> Result<(), String> {
    let collection = primary_collection(spec, mind);
    let document = DocumentRef {
        collection: collection.clone(),
        entry_id: entry_id.to_owned(),
    };
    let store = match repos.for_tenant(&spec.tenant).await {
        SpokeResult::Ok(store) => store,
        SpokeResult::Reject(reject) => return Err(format!("the tenant repository: {reject:?}")),
    };
    let attempt = store
        .begin_attempt()
        .await
        .map_err(|error| format!("an attempt: {error:?}"))?;
    let staged = store
        .stage(StageRequest {
            document: &document,
            path,
            bytes: body.as_bytes(),
            expected_base: Some(1),
            attempt: &attempt,
        })
        .await
        .map_err(|error| format!("a staged revision advance: {error:?}"))?;
    store
        .publish(&attempt, &staged)
        .await
        .map_err(|error| format!("a published revision advance: {error:?}"))?;
    match catch_up_collection(connection, store.as_ref(), &collection).await {
        SpokeResult::Ok(_) => {}
        SpokeResult::Reject(reject) => {
            return Err(format!(
                "the projection walk after the revision advance: {reject:?}"
            ))
        }
    }
    Ok(())
}

/// One stored knowledge row's payload, as the store holds it.
async fn stored_payload(connection: &ConnectionHandle, collection: &str, entry_id: &str) -> Value {
    let payload: String = sqlx::query_scalar(
        "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the seeded entry row");
    serde_json::from_str(&payload).expect("the stored payload decodes")
}

/// One space-wide grant's capabilities, or `None` when no live grant exists.
async fn stored_grant_capabilities(
    connection: &ConnectionHandle,
    space: &str,
    principal: &str,
) -> Option<Vec<String>> {
    let capabilities: Option<String> = sqlx::query_scalar(
        "SELECT capabilities_json FROM memory_grants \
         WHERE space_id = ? AND principal_id = ? AND subject_id IS NULL AND revoked_at IS NULL \
         ORDER BY grant_id LIMIT 1",
    )
    .bind(space)
    .bind(principal)
    .fetch_optional(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the seeded grant row");
    capabilities.map(|capabilities| {
        serde_json::from_str(&capabilities).expect("the grant capabilities decode")
    })
}

/// The collection one declared document lives in.
fn document_collection(spec: &Spec, document: &DocumentSpec) -> String {
    match document.collection.as_str() {
        "primary" => primary_collection(spec, &document.mind),
        "shared" => spec.shared_collection.clone(),
        other => panic!("the fixture names an unknown collection {other}"),
    }
}

/// Assert every declared seed fact: the carrier, the grants, the shared admission, the activation
/// marker, each document head and its disclosure row, and the generated/captured reflection. The
/// binding-form seed entrypoint leaves this state on disk; this is its proof.
async fn assert_seed_state(fixture: &Fixture) {
    let spec = &fixture.spec;
    assert_carrier_seed(&fixture.connection, spec).await;
    assert_owner_grant_seed(&fixture.connection, spec).await;

    let foreign =
        stored_grant_capabilities(&fixture.connection, &mind_id(spec, "foreign"), &spec.owner)
            .await
            .expect("the foreign Mind's declared grant");
    assert_eq!(
        foreign, spec.seed.foreign_grant.capabilities,
        "the foreign Mind grants the caller only the declared capability"
    );

    if spec
        .documents
        .iter()
        .any(|document| document.collection == "shared")
    {
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM shared_collection_access WHERE collection = ? AND space_id = ?",
        )
        .bind(&spec.shared_collection)
        .bind(mind_id(spec, "a"))
        .fetch_one(&mut *fixture.connection.acquire().await.expect("conn"))
        .await
        .expect("the shared admission row");
        assert_eq!(rows, 1, "the shared collection is admitted to Mind a");
    }

    expect_ok(
        mindcore_spoke::entry::activation::require_activated(&fixture.connection).await,
        "the activated tenant",
    );

    let store = expect_ok(
        fixture.repos.for_tenant(&spec.tenant).await,
        "the repository",
    );
    for document in &spec.documents {
        let collection = document_collection(spec, document);
        let document_ref = DocumentRef {
            collection: collection.clone(),
            entry_id: document.entry_id.clone(),
        };
        let head = store
            .head_attribution(&document_ref)
            .expect("the document head")
            .unwrap_or_else(|| panic!("{collection}/{} has a published head", document.entry_id));
        assert_eq!(
            head.head.version, 1,
            "{collection}/{} is seeded at revision 1",
            document.entry_id
        );
        assert!(
            !head.head.deleted,
            "{collection}/{} is live",
            document.entry_id
        );

        let stored = stored_payload(&fixture.connection, &collection, &document.entry_id).await;
        assert_eq!(stored["entry_type"], json!("spec"));
        assert_eq!(stored["status"], json!("confirmed"));
        assert_eq!(stored["schema_version"], json!(1));
        assert_eq!(stored["revision"], json!(1));
        assert_eq!(stored["body"], json!({}));
        // Both write paths leave the same plain metadata row; the gate's declared path is the
        // document's, compiled from its front matter, never this row's name.
        assert_eq!(stored["canonical_name"], json!(document.entry_id));
        assert_eq!(stored["extensions"], json!({}));
        assert!(
            stored.get("source_anchor").is_none(),
            "{collection}/{} disclosure row carries no source anchor",
            document.entry_id
        );
        if document.write == "gate" {
            // The gate path is observable in the commit attribution and its settled request
            // intent: a direct publish carries neither.
            let request_id = format!("parity-seed-{}", document.entry_id);
            let attribution = head.attribution.unwrap_or_else(|| {
                panic!(
                    "{collection}/{} carries its write attribution",
                    document.entry_id
                )
            });
            assert_eq!(attribution.principal, spec.owner);
            assert_eq!(attribution.request_id, request_id);
            assert_eq!(attribution.tool, "knowledge-port");
            let intents: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM write_intents \
                 WHERE collection = ? AND principal_id = ? AND request_id = ? AND state = 'settled'",
            )
            .bind(&collection)
            .bind(&spec.owner)
            .bind(&request_id)
            .fetch_one(&mut *fixture.connection.acquire().await.expect("conn"))
            .await
            .expect("the gate write intent");
            assert_eq!(
                intents, 1,
                "{collection}/{} settled through the write gate",
                document.entry_id
            );
        } else {
            assert!(
                head.attribution.is_none(),
                "{collection}/{} carries no write attribution",
                document.entry_id
            );
        }
    }

    let reflection = &fixture.reflection;
    assert!(
        !reflection.reflection_id.is_empty(),
        "the reflection has an identity"
    );
    assert!(
        reflection.body_text.starts_with("# Reflection"),
        "the production reflection body: {}",
        reflection.body_text
    );
    let content: String =
        sqlx::query_scalar("SELECT content_json FROM memory_records WHERE record_id = ?")
            .bind(&reflection.record_id)
            .fetch_one(&mut *fixture.connection.acquire().await.expect("conn"))
            .await
            .expect("the captured reflection record");
    let content: Value = serde_json::from_str(&content).expect("the captured content decodes");
    assert_eq!(
        content["text"],
        json!(reflection.body_text),
        "the captured record holds the rendered reflection body"
    );
}

/// The seed facts a binding-form consumer reads: where the tenant lives and what was seeded.
async fn seed_report(fixture: &Fixture) -> Value {
    let spec = &fixture.spec;
    let store = expect_ok(
        fixture.repos.for_tenant(&spec.tenant).await,
        "the repository",
    );
    let mut documents = Vec::new();
    for document in &spec.documents {
        let collection = document_collection(spec, document);
        let head = store
            .head_attribution(&DocumentRef {
                collection: collection.clone(),
                entry_id: document.entry_id.clone(),
            })
            .expect("the document head")
            .expect("a published head");
        documents.push(json!({
            "mind": document.mind,
            "collection": collection,
            "entry_id": document.entry_id,
            "path": document.resolved_path(),
            "write": document.write,
            "version": head.head.version,
            "commit": head.commit,
        }));
    }
    let tenant_directory = fixture
        .db_path
        .parent()
        .expect("the tenant directory")
        .to_path_buf();
    json!({
        "format": "mindcore.parity-seed.v1",
        "fixture": spec.format,
        "tenant": spec.tenant,
        "authority_root": fixture.root.join("authority").to_string_lossy(),
        "tenant_directory": tenant_directory.to_string_lossy(),
        "database": fixture.db_path.to_string_lossy(),
        "repository": tenant_directory.join("knowledge.git").to_string_lossy(),
        "journal": fixture.root.join("journal").to_string_lossy(),
        "reflections": fixture.reflections,
        "minds": &spec.minds,
        "carrier": stored_payload(&fixture.connection, &primary_collection(spec, "a"), "ke_carrier").await,
        "owner_grant": stored_grant_capabilities(&fixture.connection, &mind_id(spec, "a"), &spec.owner).await,
        "foreign_grant": stored_grant_capabilities(&fixture.connection, &mind_id(spec, "foreign"), &spec.owner).await,
        "shared_collection_access": {
            "collection": spec.shared_collection,
            "space_id": mind_id(spec, "a"),
        },
        "activation": true,
        "grant_snapshot": fixture_grant_snapshot(fixture).await,
        "documents": documents,
        "reflection": {
            "reflection_id": fixture.reflection.reflection_id,
            "record_id": fixture.reflection.record_id,
            "body_text": fixture.reflection.body_text,
        },
    })
}

/// Persist the seed report the binding form reads.
async fn write_seed_report(fixture: &Fixture) -> std::io::Result<PathBuf> {
    let report = seed_report(fixture).await;
    let path = fixture.root.join("parity-seed.json");
    std::fs::write(
        &path,
        serde_json::to_vec_pretty(&report).expect("the seed report encodes"),
    )?;
    Ok(path)
}

/// Apply one declared prelude to an already-seeded, claimed root and refresh its report.
///
/// The binding form runs its required vectors first, then invokes this entrypoint. Only a root
/// the seed entrypoint claimed (`SEED_LOCK`) with a valid `parity-seed.json` is accepted; any
/// other directory is refused before the store is touched.
async fn apply_parity_prelude(root: PathBuf, vector_id: &str) -> Result<Value, String> {
    let spec: Spec = serde_json::from_str(SPEC)
        .map_err(|error| format!("the parity fixture decodes: {error}"))?;
    if !root.join(SEED_LOCK).exists() {
        return Err(format!("{} is not a claimed seed root", root.display()));
    }
    let report_path = root.join("parity-seed.json");
    let mut report: Value = serde_json::from_slice(
        &std::fs::read(&report_path)
            .map_err(|error| format!("the seed report {}: {error}", report_path.display()))?,
    )
    .map_err(|error| format!("the seed report {} decodes: {error}", report_path.display()))?;
    if report["format"] != json!("mindcore.parity-seed.v1")
        || report["tenant"] != json!(spec.tenant)
    {
        return Err(format!(
            "{} is not a parity seed report",
            report_path.display()
        ));
    }
    let vector = spec
        .vectors
        .iter()
        .find(|vector| vector.id == vector_id)
        .ok_or_else(|| format!("the fixture declares no vector {vector_id}"))?;
    let prelude = vector
        .prelude
        .as_ref()
        .ok_or_else(|| format!("{vector_id} declares no prelude"))?;
    if prelude.op != "advance_document" {
        return Err(format!(
            "{vector_id} names an unknown prelude {}",
            prelude.op
        ));
    }

    let collection = primary_collection(&spec, &prelude.mind);
    let documents = report["documents"]
        .as_array_mut()
        .ok_or_else(|| "the seed report names no documents".to_owned())?;
    let entry = documents
        .iter_mut()
        .find(|document| {
            document["collection"] == json!(collection)
                && document["entry_id"] == json!(prelude.entry_id)
        })
        .ok_or_else(|| format!("the seed report names {collection}/{}", prelude.entry_id))?;
    if entry["version"] != json!(1) {
        return Err(format!(
            "{collection}/{} is not at the seeded revision 1",
            prelude.entry_id
        ));
    }

    let tenants = Arc::new(expect_ok(
        TenantAuthorities::open(root.join("authority")).await,
        "the authority root",
    ));
    let authority = expect_ok(tenants.for_tenant(&spec.tenant).await, "the tenant");
    let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
        .await
        .map_err(|error| format!("the seeded tenant store: {error}"))?;
    let connection = store.connection();
    let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
    let advanced = advance_document(
        &connection,
        &repos,
        &spec,
        &prelude.mind,
        &prelude.entry_id,
        &prelude.path,
        &prelude.body,
    )
    .await;
    // The caller opens the advanced file itself, so this prelude's one owner closes here: the
    // native close and the owner token's release both happen before the caller reopens.
    store.close().await;
    advanced?;

    let document_store = expect_ok(repos.for_tenant(&spec.tenant).await, "the repository");
    let head = document_store
        .head_attribution(&DocumentRef {
            collection: collection.clone(),
            entry_id: prelude.entry_id.clone(),
        })
        .map_err(|error| format!("the advanced document head: {error}"))?
        .ok_or_else(|| format!("{collection}/{} has no advanced head", prelude.entry_id))?;
    entry["version"] = json!(head.head.version);
    entry["commit"] = json!(head.commit);
    std::fs::write(
        &report_path,
        serde_json::to_vec_pretty(&report)
            .map_err(|error| format!("the seed report encodes after the prelude: {error}"))?,
    )
    .map_err(|error| format!("the seed report is refreshed: {error}"))?;
    Ok(report)
}

fn dialer_peer_id() -> String {
    derive_peer_id_from_ed25519_pubkey(
        &SigningKey::from_bytes(&DIALER_SEED)
            .verifying_key()
            .to_bytes(),
    )
}

fn hello(host_id: &str, capabilities: &[&str]) -> HostCapabilityManifest {
    serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": host_id,
        "roles": ["data-store"],
        "capabilities": capabilities,
        "namespaces": ["parity"],
        "extensions": {},
    }))
    .expect("manifest JSON")
}

fn faces_for(spec: &Spec) -> ServeFaces {
    let principal = principal_of(spec);
    let peer = dialer_peer_id();
    let admission: MemoryAdmission = Arc::new(move |candidate: &str| match candidate == peer {
        true => spoke_ok(principal.clone()),
        false => SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: format!("peer {candidate} holds no admission"),
            details: None,
        }),
    });
    ServeFaces {
        manifest: hello("parity", &[]),
        memory: None,
        knowledge: true,
        history: false,
        adoption: None,
        principals: admission,
        principal_tenants: Arc::new(
            [(spec.owner.clone(), spec.tenant.clone())]
                .into_iter()
                .collect(),
        ),
        providers: mindcore_runtime::MindProviders::default(),
        tools: Vec::new(),
    }
}

/// A second serve setting over the **same** tenant database: the setting is the only variable
/// between this session and the fixture's primary one.
async fn extra_session(fixture: &Fixture, reflections: bool) -> Session {
    let store = MindStore::open(&fixture.db_path)
        .await
        .expect("the same tenant store");
    let serve = expect_ok(
        MindcoreServe::new(
            store,
            Arc::clone(&fixture.tenants),
            Arc::clone(&fixture.repos),
            reflections,
            |_| Ok(()),
        ),
        "the serve assembly",
    );
    let surface = expect_ok(
        serve.surface(faces_for(&fixture.spec)).await,
        "the second composed surface",
    );
    connect_session(surface).await
}

async fn connect_session(surface: MindcoreSurface) -> Session {
    let pair = loopback_transport_pair();
    let dialer = dialer_peer_id();
    let responder_pubkey = SigningKey::from_bytes(&RESPONDER_SEED)
        .verifying_key()
        .to_bytes();
    let responder_peer_id = derive_peer_id_from_ed25519_pubkey(&responder_pubkey);

    let ports = surface.ports_for_session(SESSION).await;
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
    expect_ok(surface.register(&responder), "install the served handlers");

    let adapter = connect_remote_adapter(RemoteAdapterOptions {
        transport: Arc::new(pair.client),
        local_identity: RemoteIdentity { seed: DIALER_SEED },
        local_manifest: hello("parity-dialer", &DIALER_CAPABILITIES),
        remote_pubkey: responder_pubkey,
        allowlist: vec![responder_peer_id],
        invoke_timeout_ms: Some(10_000),
        capability_token: None,
    })
    .await
    .expect("the signed loopback handshake");
    assert_eq!(adapter.state(), RemoteAdapterState::Established);
    Session {
        adapter,
        _responder: responder,
        _surface: surface,
    }
}

async fn create_mind(connection: &ConnectionHandle, mind: &str, owner: &str) {
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the Mind");
    expect_ok(
        mindcore_sqlite::minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new(mind)),
                display_name: None,
                owner: CallerId::new(owner),
            },
        )
        .await,
        "the production Mind",
    );
    tx.commit().await.expect("commit the Mind");
    drop(lease);
}

async fn seed_grant(
    connection: &ConnectionHandle,
    mind: &str,
    principal: &str,
    capabilities: &[&str],
) {
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(format!("grt_parity_{mind}_{principal}"))
    .bind(mind)
    .bind(principal)
    .bind(json!(capabilities).to_string())
    .bind("2026-12-06T00:00:00.000Z")
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the grant");
}

/// Publish one document through the write gate, the way the retained V14 vector's document exists:
/// the tombstone's delete path expects a gate-written disclosure row, not a direct one.
async fn seed_gated_document(
    tenants: &Arc<TenantAuthorities>,
    repos: &Arc<TenantRepos>,
    scope: &Scope,
    entry_id: &str,
    path: &str,
    request_id: &str,
    body: &str,
) {
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(tenants)));
    let port = MindKnowledgePort::new(
        Arc::clone(tenants),
        Arc::clone(repos),
        Arc::new(mindcore_spoke::entry::split::SplitKnowledgePort::new(
            Arc::clone(tenants),
            routed.clone(),
            Arc::clone(repos),
        )),
        routed,
    );
    let entry: spoke_schemas::KnowledgeEntry = serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "spec",
        "canonical_name": path,
        "status": "confirmed",
        "body": {},
        "extensions": { "mindcore": { "request_id": request_id, "document": body } },
        "source_anchor": {
            "schema_version": 1,
            "source_id": path,
            "extensions": { "mindcore": {} },
        },
    }))
    .expect("the gated document entry");
    expect_ok(
        port.put_scoped_knowledge_entry(scope, entry, None).await,
        "the gated document",
    );
}

/// Publish one document: staged head, disclosure record, projection walk.
async fn publish_document(
    connection: &ConnectionHandle,
    store: &mindcore_knowledge::store::GitDocumentStore,
    collection: &str,
    entry_id: &str,
    path: &str,
    body: &str,
) {
    let document = DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    };
    let attempt = store.begin_attempt().await.expect("an attempt");
    let staged = store
        .stage(StageRequest {
            document: &document,
            path,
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
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the disclosure row");
    expect_ok(
        write_entry(
            &mut tx,
            collection,
            spoke_schemas::KnowledgeEntry {
                adoption_anchor: None,
                body: Default::default(),
                canonical_name: entry_id.try_into().expect("a canonical name"),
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
        .await,
        "the disclosure row",
    );
    tx.commit().await.expect("commit the disclosure row");
    drop(lease);
    expect_ok(
        catch_up_collection(connection, store, collection).await,
        "the projection walk",
    );
}

// ---------------------------------------------------------------------------------------------
// The declared seed state
// ---------------------------------------------------------------------------------------------

/// The reflection image the enabled setting produced, and the production body it rendered.
struct ReflectionSeeded {
    reflection_id: String,
    /// The memory record the reflection's rendered body was captured into.
    record_id: String,
    body_text: String,
}

fn mind_by_key<'a>(minds: &'a [(String, Mind)], key: &str) -> &'a Mind {
    minds
        .iter()
        .find(|(candidate, _)| candidate == key)
        .map(|(_, mind)| mind)
        .unwrap_or_else(|| panic!("the fixture holds no opened Mind {key}"))
}

fn canonical_answer(answer: Answer) -> String {
    match answer {
        Answer::Value(value) => canonical(&value),
        Answer::Refusal { code, message, .. } => {
            panic!("expected a value, got the {code} refusal: {message}")
        }
    }
}

fn ready_stage(stage: SpokeResult<MemoryStage>) -> Value {
    match stage {
        SpokeResult::Ok(MemoryStage::Ready(body)) => body,
        other => panic!("expected a ready memory stage, got {other:?}"),
    }
}

/// The carrier the registry create path writes: the fixture declares its exact shape.
async fn assert_carrier_seed(connection: &ConnectionHandle, spec: &Spec) {
    let collection = primary_collection(spec, "a");
    let payload: String = sqlx::query_scalar(
        "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("ke_carrier")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the seeded carrier row");
    let stored: Value = serde_json::from_str(&payload).expect("the carrier payload");
    assert_eq!(
        canonical(&stored),
        canonical(&spec.seed.carrier),
        "the fixture's carrier declaration names the seeded carrier"
    );
}

/// The create path's one default grant: the declared capability set, space-wide, owned by the
/// Mind's owner.
async fn assert_owner_grant_seed(connection: &ConnectionHandle, spec: &Spec) {
    let rows: Vec<(Option<String>, bool, String)> = sqlx::query_as(
        "SELECT subject_id, shared_access, capabilities_json FROM memory_grants \
         WHERE space_id = ? AND principal_id = ? AND revoked_at IS NULL \
         ORDER BY grant_id",
    )
    .bind(mind_id(spec, "a"))
    .bind(&spec.owner)
    .fetch_all(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the seeded owner grants");
    let mut declared = spec.seed.owner_grant.capabilities.clone();
    declared.sort();
    let mut matches = rows
        .into_iter()
        .filter_map(|(subject_id, shared_access, capabilities)| {
            let mut stored: Vec<String> =
                serde_json::from_str(&capabilities).expect("the grant capabilities");
            stored.sort();
            (stored == declared).then_some((subject_id, shared_access))
        });
    let (subject_id, shared_access) = matches
        .next()
        .expect("the declared default owner grant exists");
    assert!(
        matches.next().is_none(),
        "the create path writes one default owner grant"
    );
    assert!(subject_id.is_none(), "the created grant is space-wide");
    assert!(!shared_access, "the created grant is unshared");
}

/// The reflection basis: one live memory record and the personality profile the pinned
/// projection requires. Seeded in both settings, so the only difference is enablement.
async fn seed_reflection_state(connection: &ConnectionHandle, spec: &Spec) {
    let reflections = &spec.seed.reflections;
    let basis = &reflections.basis;
    sqlx::query(
        "INSERT INTO memory_records \
         (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
          scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
          revision, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
    )
    .bind(&basis.record_id)
    .bind(mind_id(spec, "a"))
    .bind(&spec.subject)
    .bind(&basis.kind)
    .bind(json!({ "text": basis.text }).to_string())
    .bind(
        json!({
            "source_context_ids": [],
            "anchors": [],
            "captured_by": "adapter",
            "captured_at": spec.now,
        })
        .to_string(),
    )
    .bind(&spec.now)
    .bind(&spec.now)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the reflection basis record");

    let profile = &reflections.profile;
    sqlx::query(
        "INSERT INTO memory_profiles \
         (space_id, subject_id, profile_kind, document_json, updated_by, revision, created_at, \
          updated_at) VALUES (?, ?, ?, ?, 'adapter', 1, ?, ?)",
    )
    .bind(mind_id(spec, "a"))
    .bind(&spec.subject)
    .bind(&profile.kind)
    .bind(profile.document.to_string())
    .bind(&spec.now)
    .bind(&spec.now)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("seed the reflection profile");
}

/// Generate one reflection through the enabled production path, then capture its rendered body
/// as a memory record so the frame — which has no reflection channel of its own — carries the
/// reflection's own bytes.
async fn seed_reflection_image(
    connection: &ConnectionHandle,
    spec: &Spec,
    mind: &Mind,
) -> ReflectionSeeded {
    let reflections = &spec.seed.reflections;
    let adapter = MemoryAdapter::new(true);
    let principal = principal_of(spec);
    let selection = json!({ "mode": "subject_all" });
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease
        .transaction()
        .await
        .expect("begin the reflection state");
    let state = ready_stage(
        adapter
            .get_reflection_state(
                &mut tx,
                &principal,
                json!({
                    "space_id": mind_id(spec, "a"),
                    "subject_id": spec.subject,
                    "selection": selection,
                }),
            )
            .await,
    );
    let digest = state["state_digest"]
        .as_str()
        .expect("the reflection state digest")
        .to_owned();
    let staged = adapter
        .generate_reflection(
            &mut tx,
            &principal,
            json!({
                "space_id": mind_id(spec, "a"),
                "subject_id": spec.subject,
                "selection": selection,
                "expected_state_digest": digest,
                "idempotency_key": reflections.generate.idempotency_key,
            }),
        )
        .await;
    let work = match staged {
        SpokeResult::Ok(MemoryStage::ReflectionPending(work)) => work,
        other => panic!("expected a leased reflection, got {other:?}"),
    };
    tx.commit().await.expect("commit the reflection lease");
    drop(lease);

    let effect = work.compose();
    let body_text = effect.body_text.clone();
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease
        .transaction()
        .await
        .expect("begin the reflection completion");
    let completed = expect_ok(
        adapter.complete_reflection(&mut tx, effect).await,
        "the reflection completion",
    );
    let reflection_id = completed["result"]["reflection_id"]
        .as_str()
        .expect("the reflection id")
        .to_owned();
    tx.commit().await.expect("commit the reflection");
    drop(lease);

    let capture_spec = &reflections.capture;
    let content = json!({ "text": body_text });
    let extensions = json!({ "mindcore": {
        "source_id": capture_spec.source_id,
        "quote_span": { "start": 0, "end": body_text.len() },
    }});
    let capture = Capture {
        subject: &spec.subject,
        context: None,
        content: &content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: &capture_spec.idempotency_key,
        extensions: Some(&extensions),
    };
    let captured = expect_ok(mind.capture(&capture).await, "the reflection capture");
    let captured = serde_json::to_value(&captured).expect("the capture response");
    let candidate = captured["result"]["candidate_ids"][0]
        .as_str()
        .expect("the capture candidate")
        .to_owned();
    let decision: Decision =
        serde_json::from_value(json!({ "action": "promote" })).expect("the promote decision");
    let reviewed = expect_ok(
        mind.review(&candidate, &decision, &capture_spec.review_idempotency_key)
            .await,
        "the reflection review",
    );
    let reviewed = serde_json::to_value(&reviewed).expect("the review response");
    let record_id = reviewed["result"]["record_ids"][0]
        .as_str()
        .expect("the reflection record")
        .to_owned();

    ReflectionSeeded {
        reflection_id,
        record_id,
        body_text,
    }
}

/// The enabled setting on the same connection: the production adapter lists the generated reflection.
async fn assert_reflection_state_visible(
    connection: &ConnectionHandle,
    spec: &Spec,
    expected: &str,
) {
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease
        .transaction()
        .await
        .expect("begin the enabled reflection state");
    let state = ready_stage(
        MemoryAdapter::new(true)
            .get_reflection_state(
                &mut tx,
                &principal_of(spec),
                json!({
                    "space_id": mind_id(spec, "a"),
                    "subject_id": spec.subject,
                    "selection": { "mode": "subject_all" },
                }),
            )
            .await,
    );
    assert_eq!(
        state["last_reflection_id"],
        json!(expected),
        "the enabled adapter lists the generated reflection"
    );
    tx.rollback()
        .await
        .expect("rollback the enabled reflection state");
    drop(lease);
}

/// The disabled setting's evidence: the reflection op itself is refused, so no reflection can
/// be generated and no reflection body reaches the frame.
async fn assert_reflections_refused(connection: &ConnectionHandle, spec: &Spec) {
    let mut lease = connection.acquire().await.expect("conn");
    let mut tx = lease
        .transaction()
        .await
        .expect("begin the disabled reflection state");
    let result = MemoryAdapter::new(false)
        .get_reflection_state(
            &mut tx,
            &principal_of(spec),
            json!({
                "space_id": mind_id(spec, "a"),
                "subject_id": spec.subject,
                "selection": { "mode": "subject_all" },
            }),
        )
        .await;
    match result {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::CapabilityPortMissing,
            "the disabled reflection op: {reject:?}"
        ),
        other => panic!("the disabled reflection op must refuse, got {other:?}"),
    }
    tx.rollback()
        .await
        .expect("rollback the disabled reflection state");
    drop(lease);
}

// ---------------------------------------------------------------------------------------------
// The forms
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Form {
    Facade,
    Spoke,
    FrameTool,
}

struct Harness {
    spec: Spec,
    fixture: Fixture,
    runs: HashMap<Form, Runs>,
    forms: Vec<Form>,
    /// The preludes already applied to this fixture; a state operation runs once.
    applied: HashSet<String>,
}

impl Harness {
    async fn open(reflections: bool, frame_tool_form: bool) -> Self {
        let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
        let fixture = Fixture::open(spec.clone(), reflections).await;
        let mut forms = vec![Form::Facade, Form::Spoke];
        if frame_tool_form {
            forms.push(Form::FrameTool);
        }
        Self {
            spec,
            fixture,
            runs: forms.iter().map(|form| (*form, Runs::new())).collect(),
            forms,
            applied: HashSet::new(),
        }
    }

    fn vector(&self, id: &str) -> &Vector {
        self.spec
            .vectors
            .iter()
            .find(|vector| vector.id == id)
            .unwrap_or_else(|| panic!("the fixture declares no vector {id}"))
    }

    /// The vector plus its transitive `requires`, in dependency order.
    fn order(&self, id: &str) -> Vec<&Vector> {
        fn visit<'a>(
            spec: &'a Spec,
            id: &str,
            seen: &mut HashSet<String>,
            out: &mut Vec<&'a Vector>,
        ) {
            if !seen.insert(id.to_owned()) {
                return;
            }
            let vector = spec
                .vectors
                .iter()
                .find(|vector| vector.id == id)
                .unwrap_or_else(|| panic!("the fixture declares no vector {id}"));
            for required in &vector.requires {
                visit(spec, required, seen, out);
            }
            out.push(vector);
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        visit(&self.spec, id, &mut seen, &mut out);
        out
    }

    async fn run(&mut self, id: &str) {
        let order: Vec<String> = self
            .order(id)
            .iter()
            .map(|vector| vector.id.clone())
            .collect();
        for vector_id in order {
            let vector = self.vector(&vector_id).clone();
            self.apply_prelude(&vector).await;
            for form in self.forms.clone() {
                self.run_steps(&vector, form).await;
            }
            self.assert_forms_agree(&vector);
        }
    }

    /// Run one vector on one form only. The isolated P14 test uses this to give each form its
    /// own independently seeded fixture, so neither form's fresh delete is another's replay.
    async fn run_form(&mut self, id: &str, form: Form) {
        assert!(
            self.forms.contains(&form),
            "the harness does not drive {form:?}"
        );
        let order: Vec<String> = self
            .order(id)
            .iter()
            .map(|vector| vector.id.clone())
            .collect();
        for vector_id in order {
            let vector = self.vector(&vector_id).clone();
            self.apply_prelude(&vector).await;
            self.run_steps(&vector, form).await;
        }
    }

    async fn apply_prelude(&mut self, vector: &Vector) {
        let Some(prelude) = &vector.prelude else {
            return;
        };
        if self.applied.insert(vector.id.clone()) {
            self.fixture.apply_prelude(prelude).await;
        }
    }

    async fn run_steps(&mut self, vector: &Vector, form: Form) {
        if self.runs[&form].contains_key(&vector.id) {
            return;
        }
        self.runs
            .get_mut(&form)
            .expect("the form runs")
            .insert(vector.id.clone(), VectorRun::default());
        for (index, step) in vector.steps.iter().enumerate() {
            let args = {
                let runs = &self.runs[&form];
                resolve(&self.spec, runs, &step.args)
            };
            for (pointer, expected) in &step.args_checks {
                let expected = resolve(&self.spec, &self.runs[&form], expected);
                assert_eq!(
                    args.pointer(pointer),
                    Some(&expected),
                    "{} step {index} on {form:?}: the request's {pointer}",
                    vector.id
                );
            }
            let answer = self.apply(form, step, &args).await;
            if let Some(expect) = &step.expect {
                let context = format!("{} step {index} on {form:?}", vector.id);
                assert_expectation(&self.spec, &self.runs[&form], expect, &answer, &context);
            }
            let run = self
                .runs
                .get_mut(&form)
                .expect("the form runs")
                .get_mut(&vector.id)
                .expect("the vector run");
            run.args.push(args);
            run.answers.push(answer);
        }
    }

    async fn apply(&self, form: Form, step: &Step, args: &Value) -> Answer {
        match form {
            Form::Facade => self.apply_facade(step, args).await,
            Form::Spoke => self.apply_spoke(step, args).await,
            Form::FrameTool => {
                assert_eq!(
                    step.op, "assemble_frame",
                    "the frame-tool form serves frames only"
                );
                Answer::from(
                    frame_tool::assemble(
                        &self.fixture.principal,
                        &self.fixture.repos,
                        &self.fixture.connection,
                        true,
                        args.clone(),
                    )
                    .await,
                )
            }
        }
    }

    async fn apply_facade(&self, step: &Step, args: &Value) -> Answer {
        if let Some(refusal) = self.fixture.foreign.get(&step.mind) {
            assert_eq!(
                step.op, "knowledge_view",
                "only a view reaches an unopened Mind"
            );
            return refusal.clone();
        }
        let mind = self.fixture.mind(&step.mind);
        let result = match step.op.as_str() {
            "assemble_frame" => mind.assemble_frame(args.clone()).await,
            "knowledge_view" => {
                let entry_id = args["entry_id"].as_str().expect("an entry id");
                let request: KnowledgeViewRequest =
                    serde_json::from_value(json!({ "layers": args["layers"] }))
                        .expect("the view request");
                mapped(
                    mind.knowledge_view(entry_id, request.layers).await,
                    to_value,
                )
            }
            "knowledge_view_list" => {
                let request: KnowledgeViewRequest =
                    serde_json::from_value(json!({ "layers": args["layers"] }))
                        .expect("the view request");
                mapped(mind.knowledge_view_list(request.layers).await, to_value)
            }
            "knowledge_hydrate" => {
                let handles: Vec<spoke_schemas::HydrationHandle> =
                    serde_json::from_value(args["handles"].clone()).expect("the handles");
                mapped(mind.knowledge_hydrate(handles).await, to_value)
            }
            "knowledge_container_view" => {
                let path = args["path"].as_str().expect("a container path");
                let collection = args.get("collection").and_then(Value::as_str);
                let layers: Vec<ViewLayer> = args["layers"]
                    .as_array()
                    .expect("the layers")
                    .iter()
                    .map(|layer| match layer.as_str().expect("a layer string") {
                        "l0" => ViewLayer::L0,
                        "l1" => ViewLayer::L1,
                        "l2" => ViewLayer::L2,
                        other => panic!("the fixture names an unknown layer {other}"),
                    })
                    .collect();
                let after: Option<ContainerAfter> = args
                    .get("after")
                    .filter(|after| !after.is_null())
                    .map(|after| serde_json::from_value(after.clone()).expect("the cursor"));
                mapped(
                    mind.knowledge_container_view(collection, path, layers.clone(), after)
                        .await,
                    |view| carrier::container_value(&layers, &view),
                )
            }
            "knowledge_history_get" => {
                let document: DocumentRef =
                    serde_json::from_value(args["document_ref"].clone()).expect("the document ref");
                let revision = args["revision"].as_u64().expect("a revision");
                mind.knowledge_history_get(&document, revision).await
            }
            "knowledge_delete_document" => {
                let document: DocumentRef =
                    serde_json::from_value(args["document_ref"].clone()).expect("the document ref");
                let request_id = args["request_id"].as_str().expect("a request id");
                mapped(
                    mind.knowledge_delete_document(&document, request_id).await,
                    |deleted| deleted.to_value(),
                )
            }
            "knowledge_write_receipt" => {
                let request_id = args["request_id"].as_str().expect("a request id");
                let digest = args.get("digest").and_then(Value::as_str);
                mapped(
                    mind.knowledge_write_receipt(request_id, digest).await,
                    |receipt| write_receipt_value(receipt, request_id, digest),
                )
            }
            "bare_list" => mapped(mind.knowledge_list().await, to_value),
            "bare_get" => {
                let entry_id = args["entry_id"].as_str().expect("an entry id");
                mapped(mind.knowledge_get(entry_id, None).await, to_value)
            }
            other => panic!("the facade form does not serve {other}"),
        };
        Answer::from(result)
    }

    async fn apply_spoke(&self, step: &Step, args: &Value) -> Answer {
        let mind = self.fixture.logical_mind(&step.mind);
        let scope = scope_of(&mind);
        let adapter = &self.fixture.session.adapter;
        let tool_args = || {
            let mut tool = args.clone();
            if let Some(object) = tool.as_object_mut() {
                object.insert("scope_id".to_owned(), json!(mind));
            }
            tool
        };
        let result = match step.op.as_str() {
            "assemble_frame" => adapter.invoke_tool(ASSEMBLE_MIND_FRAME, args.clone()).await,
            "knowledge_view" => {
                let entry_id = args["entry_id"].as_str().expect("an entry id");
                let request: KnowledgeViewRequest =
                    serde_json::from_value(json!({ "layers": args["layers"] }))
                        .expect("the view request");
                mapped(
                    adapter
                        .get_knowledge_entry_view(entry_id, request, Some(&scope))
                        .await,
                    to_value,
                )
            }
            "knowledge_view_list" => {
                let request: KnowledgeViewRequest =
                    serde_json::from_value(json!({ "layers": args["layers"] }))
                        .expect("the view request");
                mapped(
                    adapter.list_knowledge_entries_view(&scope, request).await,
                    to_value,
                )
            }
            "knowledge_hydrate" => {
                let request: KnowledgeHydrateRequest =
                    serde_json::from_value(args.clone()).expect("the hydrate request");
                mapped(adapter.hydrate_knowledge(&request).await, to_value)
            }
            "knowledge_container_view" => {
                adapter.invoke_tool(READ_CONTAINER_VIEW, tool_args()).await
            }
            "knowledge_history_get" => {
                adapter
                    .invoke_tool(KNOWLEDGE_HISTORY_GET, tool_args())
                    .await
            }
            "knowledge_delete_document" => {
                adapter
                    .invoke_tool(DELETE_KNOWLEDGE_DOCUMENT, tool_args())
                    .await
            }
            "knowledge_write_receipt" => {
                adapter
                    .invoke_tool(KNOWLEDGE_WRITE_RECEIPT, tool_args())
                    .await
            }
            "bare_list" => mapped(
                KnowledgeQueryPort::list_knowledge_entries(adapter.as_ref(), &scope).await,
                to_value,
            ),
            "bare_get" => {
                let entry_id = args["entry_id"].as_str().expect("an entry id");
                mapped(
                    adapter
                        .get_knowledge_entry_in_scope(entry_id, Some(&scope))
                        .await,
                    to_value,
                )
            }
            other => panic!("the SPOKE form does not serve {other}"),
        };
        Answer::from(result)
    }

    fn assert_forms_agree(&self, vector: &Vector) {
        let baseline = &self.runs[&Form::Facade][&vector.id];
        for form in &self.forms[1..] {
            let other = &self.runs[form][&vector.id];
            assert_runs_agree(
                baseline,
                other,
                &format!("{}: facade vs {form:?}", vector.id),
            );
        }
    }
}

/// Two forms' step answers must classify alike: values canonical-equal, refusals equal in code
/// and canonical details, and never one a value and the other a refusal.
fn assert_runs_agree(left: &VectorRun, right: &VectorRun, context: &str) {
    assert_eq!(
        left.answers.len(),
        right.answers.len(),
        "{context}: step counts differ"
    );
    for (index, (left, right)) in left.answers.iter().zip(right.answers.iter()).enumerate() {
        let context = format!("{context} step {index}");
        match (left, right) {
            (Answer::Value(left), Answer::Value(right)) => assert_eq!(
                canonical(left),
                canonical(right),
                "{context}: canonical bytes differ\nleft: {}\nright: {}",
                canonical(left),
                canonical(right)
            ),
            (
                Answer::Refusal {
                    code: left_code,
                    details: left_details,
                    ..
                },
                Answer::Refusal {
                    code: right_code,
                    details: right_details,
                    ..
                },
            ) => {
                assert_eq!(left_code, right_code, "{context}: refusal codes differ");
                assert_eq!(
                    canonical_details(left_details),
                    canonical_details(right_details),
                    "{context}: refusal details differ"
                );
            }
            _ => panic!("{context}: one form served a value and the other refused"),
        }
    }
}

fn to_value<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("the answer serializes")
}

/// `SpokeResult` has no `map`; the answer reduction never changes the refusal.
fn mapped<T, U>(result: SpokeResult<T>, f: impl FnOnce(T) -> U) -> SpokeResult<U> {
    match result {
        SpokeResult::Ok(value) => SpokeResult::Ok(f(value)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

// ---------------------------------------------------------------------------------------------
// Expectations
// ---------------------------------------------------------------------------------------------

fn assert_expectation(
    spec: &Spec,
    runs: &Runs,
    expect: &Expectation,
    answer: &Answer,
    context: &str,
) {
    match (expect.kind.as_str(), answer) {
        ("ok", Answer::Value(value)) => {
            if let Some(canonical_expected) = &expect.canonical {
                assert_eq!(
                    canonical(value),
                    canonical(&resolve(spec, runs, canonical_expected)),
                    "{context}: canonical value differs"
                );
            }
            if let Some(file) = &expect.canonical_file {
                let path = fixture_path(file);
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|error| panic!("read the {file} baseline: {error}"));
                let expected: Value = serde_json::from_slice(&bytes)
                    .unwrap_or_else(|error| panic!("the {file} baseline decodes: {error}"));
                assert_eq!(
                    canonical(value),
                    canonical(&expected),
                    "{context}: the complete canonical answer is not the {file} baseline"
                );
            }
            if let Some(reference) = &expect.same_as {
                let other = runs
                    .get(reference)
                    .and_then(|run| run.answers.first())
                    .unwrap_or_else(|| panic!("{context}: no {reference} answer to compare"));
                let mut left = value.clone();
                let mut right = other.value().clone();
                for pointer in &expect.ignore {
                    remove(&mut left, pointer);
                    remove(&mut right, pointer);
                }
                assert_eq!(
                    canonical(&left),
                    canonical(&right),
                    "{context}: not the same as {reference}"
                );
            }
            for (pointer, expected) in &expect.checks {
                let actual = value
                    .pointer(pointer)
                    .unwrap_or_else(|| panic!("{context}: no value at {pointer}"));
                let expected = resolve(spec, runs, expected);
                if let Some(prefix) = expected.get("startsWith").and_then(Value::as_str) {
                    let actual = actual
                        .as_str()
                        .unwrap_or_else(|| panic!("{context}: {pointer} is not a string"));
                    assert!(
                        actual.starts_with(prefix),
                        "{context}: {pointer} does not start with {prefix:?}: {actual:?}"
                    );
                } else {
                    assert_eq!(actual, &expected, "{context}: {pointer} differs");
                }
            }
            if let Some(excluded) = &expect.excludes {
                let encoded = canonical(value);
                assert!(
                    !encoded.contains(excluded),
                    "{context}: the answer carries the excluded {excluded:?}: {encoded}"
                );
            }
        }
        (
            "reject",
            Answer::Refusal {
                code,
                message,
                details,
            },
        ) => {
            if let Some(expected) = &expect.code {
                assert_eq!(code, expected, "{context}: refusal code");
            }
            if let Some(expected) = &expect.details {
                let expected = resolve(spec, runs, expected);
                assert_eq!(
                    details.as_ref().map(canonical),
                    Some(canonical(&expected)),
                    "{context}: refusal details"
                );
            }
            if details.is_none() && expect.details.is_some() {
                panic!("{context}: expected details, the refusal carries none");
            }
            assert!(
                !expect.details_absent || details.is_none(),
                "{context}: the refusal carries unexpected details: {details:?}"
            );
            if let Some(prefix) = &expect.message_prefix {
                assert!(
                    message.starts_with(prefix),
                    "{context}: the refusal message does not start with {prefix:?}: {message:?}"
                );
            }
        }
        ("ok", Answer::Refusal { code, message, .. }) => {
            panic!("{context}: expected a value, got the {code} refusal: {message}")
        }
        ("reject", Answer::Value(value)) => {
            panic!(
                "{context}: expected a refusal, got the value {}",
                canonical(value)
            )
        }
        (other, _) => panic!("{context}: unknown expectation kind {other}"),
    }
}

fn remove(value: &mut Value, pointer: &str) {
    let Some((parent, key)) = pointer.rsplit_once('/') else {
        return;
    };
    let Some(object) = value.pointer_mut(parent).and_then(Value::as_object_mut) else {
        return;
    };
    object.remove(key);
}

fn fixture_path(name: &str) -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/m25/parity")
        .join(name)
}

// ---------------------------------------------------------------------------------------------
// The canonical reference (`rust-results.json`)
// ---------------------------------------------------------------------------------------------

const RESULTS_FILE: &str = "rust-results.json";
const RESULTS_FORMAT: &str = "mindcore.parity-results.v1";
/// The label one fixture's actual grant-snapshot identity is normalized to.
const GRANT_SNAPSHOT_LABEL: &str = "<grant-snapshot>";

/// One step's complete canonical answer: a success value, or a refusal's code and details.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct ReferenceAnswer {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Value>,
}

/// The identities a canonical answer cannot carry across independent fixture constructions:
/// Git head commits, the reflection-derived memory record and this fixture's actual
/// `grant_snapshot`. Each is replaced by a stable role label. The snapshot is taken from the
/// frame the vector run assembled, so a stale or unrelated snapshot in another answer is not a
/// known identity and stays literal for comparison. Everything else is deterministic.
async fn fixture_identities(fixture: &Fixture, runs: &Runs) -> BTreeMap<String, String> {
    let mut identities = BTreeMap::new();
    let store = expect_ok(
        fixture.repos.for_tenant(&fixture.spec.tenant).await,
        "the repository",
    );
    for document in &fixture.spec.documents {
        let collection = document_collection(&fixture.spec, document);
        if let Some(head) = store
            .head_attribution(&DocumentRef {
                collection: collection.clone(),
                entry_id: document.entry_id.clone(),
            })
            .expect("the document head")
        {
            identities.insert(
                head.commit,
                format!("<head:{}:{}>", collection, document.entry_id),
            );
        }
    }
    identities.insert(
        fixture.reflection.record_id.clone(),
        "<record:reflection>".to_owned(),
    );
    if let Some(snapshot) = run_grant_snapshot(runs) {
        identities.insert(snapshot, GRANT_SNAPSHOT_LABEL.to_owned());
    }
    identities
}

/// This fixture's actual grant-snapshot identity: the value the production frame produced in
/// the P1 run every frame vector requires. A vector without a frame answer has none.
fn run_grant_snapshot(runs: &Runs) -> Option<String> {
    match runs.get("P1")?.answers.first()? {
        Answer::Value(frame) => frame["watermark"]["grant_snapshot"]
            .as_str()
            .map(str::to_owned),
        Answer::Refusal { .. } => None,
    }
}

/// The actual grant-snapshot identity of a seeded fixture: the same rows, order, columns and
/// hash the frame composes in `crates/mindcore-runtime/src/frame.rs`. It is read without
/// assembling a frame, because a frame's admission runs the collection projection and would
/// change what a later container read sees; the reference comparison proves the value is the
/// frame's own.
async fn fixture_grant_snapshot(fixture: &Fixture) -> String {
    let rows = sqlx::query(
        "SELECT grant_id, subject_id, capabilities_json, context_ids_json, shared_access, \
         expires_at, revoked_at, revision \
         FROM memory_grants WHERE space_id = ? AND principal_id = ? ORDER BY grant_id",
    )
    .bind(mind_id(&fixture.spec, "a"))
    .bind(&fixture.spec.owner)
    .fetch_all(&mut *fixture.connection.acquire().await.expect("conn"))
    .await
    .expect("the fixture grants");
    let grants: Vec<Value> = rows
        .into_iter()
        .map(|row| {
            json!([
                row.get::<String, _>("grant_id"),
                row.get::<Option<String>, _>("subject_id"),
                row.get::<String, _>("capabilities_json"),
                row.get::<String, _>("context_ids_json"),
                row.get::<i64, _>("shared_access"),
                row.get::<Option<String>, _>("expires_at"),
                row.get::<Option<String>, _>("revoked_at"),
                row.get::<i64, _>("revision"),
            ])
        })
        .collect();
    blake3::hash(&serde_json::to_vec(&grants).expect("the grant rows encode"))
        .to_hex()
        .to_string()
}

fn normalize_value(value: &mut Value, identities: &BTreeMap<String, String>) {
    match value {
        Value::String(text) => {
            if let Some(replacement) = identities.get(text) {
                *text = replacement.clone();
            }
        }
        Value::Array(items) => {
            for item in items {
                normalize_value(item, identities);
            }
        }
        Value::Object(object) => {
            for member in object.values_mut() {
                normalize_value(member, identities);
            }
        }
        _ => {}
    }
}

fn reference_answer(answer: &Answer, identities: &BTreeMap<String, String>) -> ReferenceAnswer {
    match answer {
        Answer::Value(value) => {
            let mut value = value.clone();
            normalize_value(&mut value, identities);
            ReferenceAnswer {
                kind: "ok".to_owned(),
                value: Some(value),
                code: None,
                details: None,
            }
        }
        Answer::Refusal { code, details, .. } => ReferenceAnswer {
            kind: "reject".to_owned(),
            value: None,
            code: Some(code.clone()),
            details: details.clone(),
        },
    }
}

/// Every vector's complete normalized answers, each on its own freshly seeded fixture. P14 runs
/// each form on its own fixture, as the fixture's per-form rule requires.
async fn generate_reference(spec: &Spec) -> BTreeMap<String, Vec<ReferenceAnswer>> {
    let mut answers = BTreeMap::new();
    for vector in &spec.vectors {
        let run: Vec<ReferenceAnswer> = if vector.id == "P14" {
            let mut facade = Harness::open(false, false).await;
            facade.run_form("P14", Form::Facade).await;
            let mut spoke = Harness::open(false, false).await;
            spoke.run_form("P14", Form::Spoke).await;
            assert_runs_agree(
                &facade.runs[&Form::Facade]["P14"],
                &spoke.runs[&Form::Spoke]["P14"],
                "P14: independently seeded facade vs spoke",
            );
            let identities = fixture_identities(&facade.fixture, &facade.runs[&Form::Facade]).await;
            facade.runs[&Form::Facade]["P14"]
                .answers
                .iter()
                .map(|answer| reference_answer(answer, &identities))
                .collect()
        } else {
            let mut harness = Harness::open(false, false).await;
            harness.run(&vector.id).await;
            let identities =
                fixture_identities(&harness.fixture, &harness.runs[&Form::Facade]).await;
            harness.runs[&Form::Facade][&vector.id]
                .answers
                .iter()
                .map(|answer| reference_answer(answer, &identities))
                .collect()
        };
        assert_eq!(
            run.len(),
            vector.steps.len(),
            "{} emits a reference answer for every step",
            vector.id
        );
        answers.insert(vector.id.clone(), run);
    }
    answers
}

fn reference_document(answers: BTreeMap<String, Vec<ReferenceAnswer>>) -> Value {
    json!({
        "format": RESULTS_FORMAT,
        "fixture": "mindcore.parity.v1",
        "answers": answers,
    })
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[test]
fn the_fixture_declares_the_documented_format_and_all_twenty_vectors() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    assert_eq!(spec.format, "mindcore.parity.v1");

    let ids: Vec<&str> = spec
        .vectors
        .iter()
        .map(|vector| vector.id.as_str())
        .collect();
    let expected: Vec<String> = (1..=20).map(|index| format!("P{index}")).collect();
    assert_eq!(ids, expected);
    for vector in &spec.vectors {
        assert!(!vector.steps.is_empty(), "{} has steps", vector.id);
    }
    // The declared seed state is complete enough to reproduce every parity answer.
    assert!(!spec.seed.owner_grant.capabilities.is_empty());
    assert!(spec.seed.shared_collection_access);
    assert!(!spec.seed.reflections.basis.text.is_empty());
    for document in &spec.documents {
        assert!(
            spec.minds.contains_key(&document.mind),
            "{} names a declared Mind",
            document.entry_id
        );
        assert!(
            document.resolved_path().starts_with("docs/"),
            "{} declares a docs/ path",
            document.entry_id
        );
    }
    let p3 = spec
        .vectors
        .iter()
        .find(|vector| vector.id == "P3")
        .expect("P3");
    let prelude = p3.prelude.as_ref().expect("P3 advances a document");
    assert_eq!(prelude.op, "advance_document");
    assert_ne!(
        prelude.body,
        spec.documents
            .iter()
            .find(|document| document.entry_id == prelude.entry_id)
            .expect("P3's document is declared")
            .body
    );
    let p20 = spec
        .vectors
        .iter()
        .find(|vector| vector.id == "P20")
        .expect("P20");
    assert!(
        p20.steps.iter().any(|step| step
            .expect
            .as_ref()
            .and_then(|expect| expect.canonical_file.as_deref())
            == Some("p20-bare-list.json")),
        "P20 compares the complete canonical baseline"
    );
    assert!(fixture_path("p20-bare-list.json").exists());
}

/// The committed reference is the complete canonical answer of every declared step: regenerate
/// it from the harness and compare. `MINDCORE_PARITY_UPDATE=1` is the only writer.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_canonical_reference_matches_every_vector() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    let generated = reference_document(generate_reference(&spec).await);
    let path = fixture_path(RESULTS_FILE);
    if std::env::var("MINDCORE_PARITY_UPDATE").is_ok_and(|value| value == "1") {
        std::fs::write(
            &path,
            serde_json::to_vec_pretty(&generated).expect("the reference encodes"),
        )
        .expect("the reference is written");
        return;
    }
    let committed: Value = serde_json::from_slice(
        &std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display())),
    )
    .unwrap_or_else(|error| panic!("{} decodes: {error}", path.display()));
    assert_eq!(
        canonical(&generated),
        canonical(&committed),
        "the committed reference is not the harness's canonical answers"
    );
}

/// The committed reference declares every vector and every step, and every answer is complete:
/// an `ok` carries its value, a refusal its code, and never both.
#[test]
fn the_canonical_reference_declares_every_step() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    let bytes = std::fs::read(fixture_path(RESULTS_FILE)).expect("the committed rust-results.json");
    let document: Value = serde_json::from_slice(&bytes).expect("the reference decodes");
    assert_eq!(document["format"], json!(RESULTS_FORMAT));
    assert_eq!(document["fixture"], json!("mindcore.parity.v1"));
    let answers = document["answers"].as_object().expect("the answers map");
    let mut ids: Vec<String> = answers.keys().cloned().collect();
    let mut expected: Vec<String> = (1..=20).map(|index| format!("P{index}")).collect();
    ids.sort();
    expected.sort();
    assert_eq!(ids, expected, "the reference names exactly P1-P20");
    for vector in &spec.vectors {
        let steps = answers[&vector.id]
            .as_array()
            .unwrap_or_else(|| panic!("{} declares an answer list", vector.id));
        assert_eq!(
            steps.len(),
            vector.steps.len(),
            "{} declares one answer per step",
            vector.id
        );
        for (index, step) in steps.iter().enumerate() {
            let context = format!("{} step {index}", vector.id);
            match step["kind"]
                .as_str()
                .unwrap_or_else(|| panic!("{context}: a kind"))
            {
                "ok" => {
                    assert!(
                        step.get("value").is_some(),
                        "{context}: an ok answer carries its value"
                    );
                    assert!(
                        step.get("code").is_none(),
                        "{context}: an ok answer carries no code"
                    );
                }
                "reject" => {
                    assert!(
                        step.get("code").is_some(),
                        "{context}: a refusal names its code"
                    );
                    assert!(
                        step.get("value").is_none(),
                        "{context}: a refusal carries no value"
                    );
                }
                other => panic!("{context}: unknown reference kind {other}"),
            }
            if let Some(details) = step.get("details") {
                assert!(details.is_object(), "{context}: details is an object");
            }
        }
    }
}

/// Normalization replaces only this fixture's actual snapshot identity. A stale, wrong or
/// unrelated value is not a known identity, so it survives and makes the answer differ from the
/// reference.
#[test]
fn a_mismatched_grant_snapshot_is_not_hidden_by_normalization() {
    let actual = "a".repeat(64);
    let stale = "b".repeat(64);
    let identities = BTreeMap::from([(actual.clone(), GRANT_SNAPSHOT_LABEL.to_owned())]);
    let answer = |snapshot: &str| {
        Answer::Value(json!({
            "watermark": { "grant_snapshot": snapshot }
        }))
    };
    let normalized = |answer: &Answer| {
        serde_json::to_value(reference_answer(answer, &identities))
            .expect("the reference answer encodes")
    };

    let actual_reference = normalized(&answer(&actual));
    assert_eq!(
        actual_reference["value"]["watermark"]["grant_snapshot"],
        json!(GRANT_SNAPSHOT_LABEL),
        "the fixture's own snapshot is the one normalized identity"
    );

    let stale_reference = normalized(&answer(&stale));
    assert_eq!(
        stale_reference["value"]["watermark"]["grant_snapshot"],
        json!(stale),
        "a wrong snapshot survives normalization"
    );
    assert_ne!(
        canonical(&actual_reference),
        canonical(&stale_reference),
        "a wrong snapshot fails the reference comparison"
    );
}

/// The seed entrypoint's own proof: the declared fixture state, built through the production
/// paths in the declared order, in both reflection settings. The body and every setting-independent
/// fact must match; only the minted identities differ.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_seed_entrypoint_builds_the_declared_state_in_both_settings() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    let mut bodies = Vec::new();
    let mut reports = Vec::new();
    for reflections in [false, true] {
        let dir = TempDir::new().expect("a scratch seed root");
        let fixture = Fixture::open_at(
            spec.clone(),
            reflections,
            dir.path().to_path_buf(),
            Some(dir),
        )
        .await;
        assert_seed_state(&fixture).await;
        if reflections {
            assert_reflection_state_visible(
                &fixture.connection,
                &fixture.spec,
                &fixture.reflection.reflection_id,
            )
            .await;
        } else {
            assert_reflections_refused(&fixture.connection, &fixture.spec).await;
        }
        bodies.push(fixture.reflection.body_text.clone());
        reports.push(seed_report(&fixture).await);
    }
    assert_eq!(
        bodies[0], bodies[1],
        "both settings generate the same reflection body from the same basis"
    );
    for key in [
        "carrier",
        "owner_grant",
        "foreign_grant",
        "shared_collection_access",
        "activation",
    ] {
        assert_eq!(
            reports[0][key], reports[1][key],
            "the {key} seed state is setting-independent"
        );
    }
    let documents = |report: &Value| -> Vec<Value> {
        report["documents"]
            .as_array()
            .expect("the document list")
            .iter()
            .map(|document| {
                json!({
                    "mind": document["mind"],
                    "collection": document["collection"],
                    "entry_id": document["entry_id"],
                    "path": document["path"],
                    "write": document["write"],
                    "version": document["version"],
                })
            })
            .collect()
    };
    assert_eq!(
        documents(&reports[0]),
        documents(&reports[1]),
        "both settings publish the same documents at the same versions"
    );
}

/// The binding-form seed entrypoint. The Node harness (fix B) invokes this test by name with
/// `MINDCORE_PARITY_SEED_ROOT` set; the fixture stays on disk and its report names every path.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn seed_parity_fixture_for_the_binding_form() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    let (root, _keep) = match std::env::var_os("MINDCORE_PARITY_SEED_ROOT") {
        Some(root) => (PathBuf::from(root), None),
        None => {
            let dir = TempDir::new().expect("a scratch seed root");
            (dir.path().join("seed"), Some(dir))
        }
    };
    let reflections =
        std::env::var("MINDCORE_PARITY_SEED_REFLECTIONS").is_ok_and(|value| value == "true");
    let fixture = Fixture::open_kept(spec.clone(), reflections, root.clone()).await;
    assert_seed_state(&fixture).await;
    if reflections {
        assert_reflection_state_visible(
            &fixture.connection,
            &fixture.spec,
            &fixture.reflection.reflection_id,
        )
        .await;
    } else {
        assert_reflections_refused(&fixture.connection, &fixture.spec).await;
    }
    let path = write_seed_report(&fixture)
        .await
        .expect("the seed report is written");
    let written: Value =
        serde_json::from_slice(&std::fs::read(&path).expect("the seed report reads"))
            .expect("the seed report decodes");
    assert_eq!(written["format"], json!("mindcore.parity-seed.v1"));
    assert_eq!(written["activation"], json!(true));
    assert_eq!(
        written["documents"].as_array().map(Vec::len),
        Some(spec.documents.len())
    );
    assert_eq!(
        written["reflection"]["record_id"],
        json!(fixture.reflection.record_id)
    );
    let snapshot = written["grant_snapshot"]
        .as_str()
        .expect("the seed report records the actual grant snapshot");
    assert_eq!(snapshot.len(), 64, "a blake3 hex snapshot");
    assert!(
        snapshot
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "the snapshot is lowercase hex: {snapshot}"
    );
}

/// The seed root must be fresh: any existing output refuses the root before it is touched.
#[test]
fn a_seed_root_with_existing_outputs_is_refused() {
    let parent = TempDir::new().expect("a scratch parent");

    let report_root = parent.path().join("report-root");
    std::fs::create_dir(&report_root).expect("the report root");
    std::fs::write(report_root.join("parity-seed.json"), b"{}").expect("the existing report");
    let reason = claim_seed_root(&report_root).expect_err("an existing report refuses the root");
    assert!(reason.contains("must be empty"), "{reason}");

    let journal_root = parent.path().join("journal-root");
    std::fs::create_dir_all(journal_root.join("journal")).expect("the existing journal");
    let reason = claim_seed_root(&journal_root).expect_err("an existing journal refuses the root");
    assert!(reason.contains("must be empty"), "{reason}");
}

/// Two claims on one absent root cannot both own it: exactly one wins the exclusive create.
#[test]
fn two_concurrent_seed_root_claims_yield_one_owner() {
    let parent = TempDir::new().expect("a scratch parent");
    let root = parent.path().join("seed");
    let barrier = std::sync::Barrier::new(3);
    let claims: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let spawn = || {
            let root = root.clone();
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                claim_seed_root(&root)
            })
        };
        let first = spawn();
        let second = spawn();
        barrier.wait();
        vec![
            first.join().expect("the first claim"),
            second.join().expect("the second claim"),
        ]
    });
    assert_eq!(
        claims.iter().filter(|claim| claim.is_ok()).count(),
        1,
        "exactly one claim owns the root: {claims:?}"
    );
    let loser = claims
        .iter()
        .find(|claim| claim.is_err())
        .expect("the losing claim");
    assert!(
        loser.as_ref().unwrap_err().contains("seed root"),
        "{loser:?}"
    );
}

/// A root that already carries a fixture is refused, not re-seeded or overwritten.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[should_panic(expected = "must be empty")]
async fn a_reused_seed_root_is_refused() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    let parent = TempDir::new().expect("a scratch parent");
    let root = parent.path().join("seed");
    let first = Fixture::open_kept(spec.clone(), false, root.clone()).await;
    drop(first);
    let _second = Fixture::open_kept(spec, false, root).await;
}

/// The binding form's prelude entrypoint: after its required vectors, it advances the declared
/// document through the production store and refreshes the seed report.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_parity_prelude_to_the_seeded_fixture() {
    let vector = std::env::var("MINDCORE_PARITY_PRELUDE").unwrap_or_else(|_| "P3".to_owned());
    let (_keep, root) = match std::env::var_os("MINDCORE_PARITY_SEED_ROOT") {
        Some(root) => (None, PathBuf::from(root)),
        None => {
            // No caller named a root: prove the same entrypoint on a seeded scratch root.
            let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
            let dir = TempDir::new().expect("a scratch seed root");
            let root = dir.path().join("seed");
            let fixture = Fixture::open_kept(spec, false, root.clone()).await;
            write_seed_report(&fixture)
                .await
                .expect("the seed report is written");
            // The prelude reopens the seeded file, so the seed's one owner closes first.
            fixture
                .connection
                .close()
                .await
                .expect("the seed store closes");
            (Some(dir), root)
        }
    };
    let report = apply_parity_prelude(root, &vector)
        .await
        .unwrap_or_else(|reason| panic!("{reason}"));
    assert_eq!(report["format"], json!("mindcore.parity-seed.v1"));
}

/// Only a claimed, seeded root takes a prelude.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_prelude_refuses_an_unclaimed_root() {
    let dir = TempDir::new().expect("a scratch root");
    let reason = apply_parity_prelude(dir.path().to_path_buf(), "P3")
        .await
        .expect_err("an unrelated root is refused");
    assert!(reason.contains("not a claimed seed root"), "{reason}");
}

/// A seeded root advances exactly one revision and its report names the advanced head.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_prelude_advances_a_seeded_root_and_refreshes_its_report() {
    let spec: Spec = serde_json::from_str(SPEC).expect("the parity fixture decodes");
    let parent = TempDir::new().expect("a scratch parent");
    let root = parent.path().join("seed");
    let fixture = Fixture::open_kept(spec.clone(), false, root.clone()).await;
    write_seed_report(&fixture)
        .await
        .expect("the seed report is written");
    let before: Value =
        serde_json::from_slice(&std::fs::read(root.join("parity-seed.json")).expect("the report"))
            .expect("the seed report decodes");
    // The prelude reopens the seeded file, so this fixture's one owner closes first.
    fixture
        .connection
        .close()
        .await
        .expect("the seed store closes");

    let after_report = apply_parity_prelude(root.clone(), "P3")
        .await
        .unwrap_or_else(|reason| panic!("{reason}"));
    let advanced = |report: &Value| -> Value {
        report["documents"]
            .as_array()
            .expect("the documents")
            .iter()
            .find(|document| {
                document["collection"] == json!(primary_collection(&spec, "a"))
                    && document["entry_id"] == json!("spec.p3")
            })
            .expect("the advanced document")
            .clone()
    };
    let before = advanced(&before);
    let after = advanced(&after_report);
    assert_eq!(before["version"], json!(1));
    assert_eq!(after["version"], json!(2));
    assert_ne!(
        after["commit"], before["commit"],
        "the advanced head is a new commit"
    );

    let tenants = Arc::new(expect_ok(
        TenantAuthorities::open(root.join("authority")).await,
        "the authority root",
    ));
    let authority = expect_ok(tenants.for_tenant(&spec.tenant).await, "the tenant");
    let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
        .await
        .expect("the seeded tenant store");
    let connection = store.connection();
    let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
    let document_store = expect_ok(repos.for_tenant(&spec.tenant).await, "the repository");
    let collection = primary_collection(&spec, "a");
    let document_ref = DocumentRef {
        collection: collection.clone(),
        entry_id: "spec.p3".to_owned(),
    };
    let head_before = document_store
        .head_attribution(&document_ref)
        .expect("the advanced head")
        .expect("the advanced document");
    let document_before: (i64, String) = sqlx::query_as(
        "SELECT version, commit_sha FROM documents WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.p3")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the projected document");
    let cursor_before: (i64, String) = sqlx::query_as(
        "SELECT projected_version, projected_commit FROM projection_cursors WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.p3")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the projection cursor");

    let reason = apply_parity_prelude(root.clone(), "P3")
        .await
        .expect_err("a second prelude is refused");
    assert!(
        reason.contains("is not at the seeded revision 1"),
        "{reason}"
    );
    let unchanged: Value =
        serde_json::from_slice(&std::fs::read(root.join("parity-seed.json")).expect("the report"))
            .expect("the seed report decodes");
    assert_eq!(canonical(&unchanged), canonical(&after_report));

    let head_after = document_store
        .head_attribution(&document_ref)
        .expect("the advanced head")
        .expect("the advanced document");
    let document_after: (i64, String) = sqlx::query_as(
        "SELECT version, commit_sha FROM documents WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.p3")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the projected document");
    let cursor_after: (i64, String) = sqlx::query_as(
        "SELECT projected_version, projected_commit FROM projection_cursors WHERE collection = ? AND entry_id = ?",
    )
    .bind(&collection)
    .bind("spec.p3")
    .fetch_one(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the projection cursor");
    assert_eq!(head_before.commit, head_after.commit);
    assert_eq!(head_before.head.version, head_after.head.version);
    assert_eq!(document_before, document_after);
    assert_eq!(cursor_before, cursor_after);
    store.close().await;
}

async fn run_parity(id: &str) {
    let mut harness = Harness::open(false, false).await;
    harness.run(id).await;
}

macro_rules! parity_test {
    ($name:ident, $vector:literal) => {
        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn $name() {
            run_parity($vector).await;
        }
    };
}

parity_test!(p01_fresh_frame, "P1");
parity_test!(p02_complete_replay, "P2");
parity_test!(p03_replay_conflict, "P3");
parity_test!(p04_admitted_host_ext, "P4");
parity_test!(p05_decision_bearing_host_ext, "P5");
parity_test!(p06_standard_view, "P6");
parity_test!(p07_hydration, "P7");
parity_test!(p08_never_issued_handle, "P8");
parity_test!(p09_l2_view_layer, "P9");
parity_test!(p10_container_view, "P10");
parity_test!(p11_container_l2, "P11");
parity_test!(p12_qualified_history, "P12");
parity_test!(p13_missing_revision, "P13");
parity_test!(p15_unknown_receipt, "P15");
parity_test!(p16_foreign_mind, "P16");
parity_test!(p17_two_collections, "P17");
parity_test!(p18_two_minds, "P18");
parity_test!(p19_identity_refusals, "P19");
parity_test!(p20_old_cohort, "P20");

/// P14 on two independently seeded fixtures: each form performs its own fresh delete of its own
/// equivalent `spec.delete` at revision 1, then the idempotent replay. Comparing two live forms
/// over one database would make the second form's first step a replay.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn p14_delete_and_replay() {
    let mut facade = Harness::open(false, false).await;
    facade.run_form("P14", Form::Facade).await;
    let mut spoke = Harness::open(false, false).await;
    spoke.run_form("P14", Form::Spoke).await;
    let facade_run = &facade.runs[&Form::Facade]["P14"];
    let spoke_run = &spoke.runs[&Form::Spoke]["P14"];
    assert_eq!(facade_run.answers.len(), 2, "fresh delete and replay");
    assert_eq!(spoke_run.answers.len(), 2, "fresh delete and replay");
    assert_runs_agree(
        facade_run,
        spoke_run,
        "P14: independently seeded facade vs spoke",
    );
}

/// The focused setting experiment, on one tenant database and one seed state: the setting is the
/// only variable. The facade (in-process default), `frame_tool::assemble(…, false, …)`,
/// `frame_tool::assemble(…, true, …)` and the served tool under a `reflections = false` and a
/// `reflections = true` serve all assemble the same request. The runtime frame path is
/// setting-insensitive: `FrameComposition`'s recall binding is constructed with `reflections =
/// false` and `SpiMindWorkflows::assemble_mind_frame` reads the injected frame session, not the
/// workflow binding's adapter. The frame's version vector still names the reflection-derived
/// record, and the same connection proves the setting is real (the enabled adapter lists the
/// reflection; the disabled one refuses the op). The harness therefore asserts cross-form
/// equality over equivalent state and records the invariant here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frame_bytes_do_not_depend_on_the_reflections_setting() {
    let mut harness = Harness::open(false, false).await;
    harness.run("P1").await;
    let args = harness.runs[&Form::Facade]["P1"].args[0].clone();
    let fixture = &harness.fixture;

    let facade = canonical_answer(harness.runs[&Form::Facade]["P1"].answers[0].clone());
    let served_false = canonical_answer(harness.runs[&Form::Spoke]["P1"].answers[0].clone());
    let tool_false = canonical_answer(Answer::from(
        frame_tool::assemble(
            &fixture.principal,
            &fixture.repos,
            &fixture.connection,
            false,
            args.clone(),
        )
        .await,
    ));
    let tool_true = canonical_answer(Answer::from(
        frame_tool::assemble(
            &fixture.principal,
            &fixture.repos,
            &fixture.connection,
            true,
            args.clone(),
        )
        .await,
    ));
    // The enabled and disabled reflection evidence reads the primary store, so it runs before the
    // cold reopen below closes it.
    assert_reflection_state_visible(
        &fixture.connection,
        &fixture.spec,
        &fixture.reflection.reflection_id,
    )
    .await;
    assert_reflections_refused(&fixture.connection, &fixture.spec).await;
    // One process serves this database once: the primary store closes first, and the
    // reflections-enabled session below is a cold reopen of the same seeded file.
    fixture
        .connection
        .close()
        .await
        .expect("the primary store closes");
    let true_session = extra_session(&harness.fixture, true).await;
    let served_true = canonical_answer(Answer::from(
        true_session
            .adapter
            .invoke_tool(ASSEMBLE_MIND_FRAME, args)
            .await,
    ));

    for (label, answer) in [
        ("served false", &served_false),
        ("frame_tool false", &tool_false),
        ("frame_tool true", &tool_true),
        ("served true", &served_true),
    ] {
        assert_eq!(
            &facade, answer,
            "the {label} frame differs from the facade frame"
        );
    }

    let reflection = &fixture.reflection;
    assert!(
        !reflection.reflection_id.is_empty(),
        "the reflection has an identity"
    );
    assert!(
        reflection.body_text.starts_with("# Reflection"),
        "the production reflection body: {}",
        reflection.body_text
    );
    let frame: Value = serde_json::from_str(&facade).expect("the canonical frame is JSON");
    assert!(
        frame["watermark"]["memory_snapshot"]
            .as_array()
            .expect("the frame's memory snapshot")
            .iter()
            .any(|pair| pair[0] == json!(reflection.record_id)),
        "the frame's version vector names the reflection-derived record: {frame}"
    );
    assert!(
        frame["completeness_flags"]["unanchored"]
            .as_array()
            .expect("the frame's unanchored list")
            .contains(&json!(reflection.record_id)),
        "the frame reports the reflection record as unanchored"
    );
}

/// Frame parity over the reflection-bearing state, one freshly seeded fixture per vector:
/// P3's prelude advances a document, so a shared fixture would contaminate the vectors that
/// compare against P1. Each fixture runs its `requires` (P1 for the watermark) and the target on
/// the same fixture; every form is compared within that fixture.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn frame_parity_runs_on_a_fresh_reflection_bearing_fixture_per_vector() {
    for vector in ["P1", "P2", "P4"] {
        let mut harness = Harness::open(true, true).await;
        harness.run(vector).await;
        let reflection = &harness.fixture.reflection;
        let frame = harness.runs[&Form::Facade][vector].answers[0].value();
        assert!(
            frame["watermark"]["memory_snapshot"]
                .as_array()
                .expect("the frame's memory snapshot")
                .iter()
                .any(|pair| pair[0] == json!(reflection.record_id)),
            "{vector}: the reflection-bearing frame names the reflection record"
        );
    }
    // P5's refusal and P3's stale-watermark conflict each get their own fixture; the vector
    // expectations assert the code and the runner compares all three forms.
    for vector in ["P5", "P3"] {
        let mut harness = Harness::open(true, true).await;
        harness.run(vector).await;
    }
}

// ---------------------------------------------------------------------------------------------
// Generated-type round trips (wp1 conformance V1–V4, V21)
// ---------------------------------------------------------------------------------------------

fn conformance(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new(CONFORMANCE).join(name))
        .unwrap_or_else(|error| panic!("read the {name} fixture: {error}"))
}

fn decodes_and_re_encodes<T>(name: &str) -> T
where
    T: serde::de::DeserializeOwned + serde::Serialize,
{
    let bytes = conformance(name);
    let value: T = serde_json::from_slice(&bytes)
        .unwrap_or_else(|error| panic!("{name} decodes as the generated type: {error}"));
    assert_eq!(
        serde_json::to_vec(&value).expect("the generated type re-encodes"),
        bytes,
        "{name}: the generated type re-encodes the golden bytes exactly"
    );
    value
}

#[test]
fn generated_rust_types_decode_v1_to_v4_and_re_encode_byte_for_byte() {
    let list: Vec<KnowledgeViewEntry> = decodes_and_re_encodes("v1-standard-l0-list.json");
    assert!(!list.is_empty(), "V1 lists at least the carrier");
    assert!(list.iter().all(|entry| entry.layers
        == vec![spoke_schemas::data::knowledge_view::KnowledgeViewEntryLayersItem::L0]));

    let list: Vec<KnowledgeViewEntry> = decodes_and_re_encodes("v2-standard-l1-list.json");
    let document = list
        .iter()
        .find(|entry| {
            entry
                .outline
                .as_ref()
                .is_some_and(|outline| !outline.is_empty())
        })
        .expect("V2 carries the document with an outline");
    assert_eq!(
        document.outline.as_ref().map(Vec::len),
        Some(3),
        "V2's document carries one handle per section"
    );

    let entry: KnowledgeViewEntry = decodes_and_re_encodes("v3-standard-document-get.json");
    assert_eq!(
        entry.layers,
        vec![
            spoke_schemas::data::knowledge_view::KnowledgeViewEntryLayersItem::L0,
            spoke_schemas::data::knowledge_view::KnowledgeViewEntryLayersItem::L1
        ]
    );

    let hydrate: KnowledgeHydrateResponse = decodes_and_re_encodes("v4-standard-hydrate.json");
    let handle = hydrate.spans[0].handle.clone();
    let request: KnowledgeHydrateRequest =
        serde_json::from_value(json!({ "handles": [handle] })).expect("V4's request decodes");
    let handles = expect_ok(
        spoke_operations::validate_knowledge_hydration_request(
            &serde_json::to_value(&request).expect("the request serializes"),
        ),
        "V4's request validates",
    );
    assert_eq!(handles.len(), 1);
    assert_eq!(
        hydrate.spans[0].text,
        "## beta {#beta kind=policy}\n\nsecond beta text\n\n"
    );

    let assemble: AssembleResponse = decodes_and_re_encodes("v21-standard-assemble-packet.json");
    let packet = match &assemble {
        AssembleResponse::Variant0 { packet, .. } => packet,
        other => panic!("V21's golden is a success packet: {other:?}"),
    };
    assert!(!packet.entries.is_empty(), "V21's packet carries entries");
    assert!(packet.entries.iter().all(|entry| entry
        .layers
        .as_ref()
        .is_some_and(|layers| !layers.is_empty())));
    assert!(packet.entries.iter().any(|entry| entry
        .outline
        .as_ref()
        .is_some_and(|outline| !outline.is_empty())));
}
