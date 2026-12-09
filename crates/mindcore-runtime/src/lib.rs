//! The Mindcore serving surface: the workflow engine, the host's memory face and the per-Mind
//! knowledge face assembled into the pieces a Connect responder is built from.
//!
//! The crate opens nothing: no listener, accept loop, identity or transport. The host supplies
//! those plus its admission, publisher and memory service, then builds
//! `ConnectResponderOptions` from [`MindcoreSurface`]. Advertisements follow what is served:
//! [`MindcoreServe::surface`] derives `capabilities` and `tools` from the composed faces and the
//! registrations, never from a host-supplied capability string.
//!
//! The knowledge face is one composition decision ([`ServeFaces::knowledge`]): the request's scope
//! selector names a Mind, admission resolves it exactly as the memory path does, and only then is
//! the caller bound into the returned scope. The face therefore serves several Minds from one
//! responder, and the admission callback blocks — see [`ServeFaces::knowledge`] for the runtime
//! requirement that follows.
//!
//! The history face is the same admission over one port role ([`ServeFaces::history`]): its
//! callback stops before the caller binding, because Connect compares a request scope with the
//! admitted one byte for byte and a peer could not reproduce a binding.
//!
//! The crate is also the library's entry crate: [`minds`] holds the in-process entry points
//! `create`, `list` and `get` a host calls on its `MindStore`, and [`mind`] holds the `Mind`
//! handle a caller opens over one Mind.

mod adoption;
mod completion;
mod frame;
pub mod frame_tool;
mod history_dedup;

pub mod ingest;
pub mod journal;
pub mod mind;
pub mod minds;
pub mod scoped_read;
pub mod tools;

use std::collections::BTreeMap;
use std::sync::Arc;

use serde_json::Value;

use mindcore_base::cognition::LastCommitted;
use mindcore_base::ids::SpaceId;
use mindcore_spi::MindWorkflows;
use mindcore_spoke::{
    admitted_mind, authorize_knowledge, entry::split::SplitKnowledgePort,
    is_mind_admission_refusal, KnowledgeHydrationFace, KnowledgeViewFace, MemoryWorkflowBinding,
    MindHistoryPort, MindKnowledgePort, ScopedKnowledgeBoundary, ServedMemory,
    StandardKnowledgeSource, TRANSFER_OPERATIONS,
};
use mindcore_sqlite::{
    bind_caller, principal_tenant, validate_admission_scope, vectors, RoutedKnowledgeStore,
};
use spoke_connect::core::{
    CAPABILITY_SPOKE_HISTORY, CAPABILITY_SPOKE_JUDGMENT, CAPABILITY_SPOKE_KNOWLEDGE,
    CAPABILITY_SPOKE_KNOWLEDGE_ADOPTION, CAPABILITY_SPOKE_KNOWLEDGE_SCOPED,
    CAPABILITY_SPOKE_KNOWLEDGE_VIEW, CAPABILITY_SPOKE_MEMORY, CAPABILITY_SPOKE_MEMORY_TRANSFER,
};
use spoke_connect::remote::{
    AdoptionAdmission, AdoptionPortService, ConnectResponder, HistoryAdmission, HistoryPortService,
    HydrationAdmission, HydrationPortService, MemoryAdmission, RemoteAdoptionService,
    RemoteExtractService, RemoteHistoryService, RemoteHydrationService, RemoteKnowledgeFace,
    RemoteMemoryService, RemoteScopedKnowledgeFace, RemoteServePorts, ScopedAdoptionAdmission,
    ScopedHistoryAdmission, ScopedKnowledgeAdmission, ToolHandler,
};
use spoke_operations::{
    validate_manifest_tools, AdoptionPort, BaselinePorts, ComputablePort, CurrentViewPolicy,
    ForkTimelineQueryPort, KnowledgeHydrationPort, KnowledgeViewPort, ScopedKnowledgePort,
};
use spoke_schemas::host_capability_manifest::{ExtensionKey, ToolDescriptor};
use spoke_schemas::{HostCapabilityManifest, Scope};
use sqlx::SqlitePool;
use tokio::runtime::Handle;

pub use adoption::AdoptionRoute;
pub use completion::TokioCompletion;
// The scope type an `AdoptionRoute` names its source with: a host building the route does not
// reach into the storage crate for it.
pub use journal::journal_dir;
pub use mind::{Capture, Deliberation, Mind, Recall};
pub use mindcore_base::boundary::CallerId;
pub use mindcore_base::ids::MindId;
pub use mindcore_base::knowledge::KnowledgeScope;
// The host-setup surface `Mind::open_authenticated` already takes: a host that links only this
// crate builds its tenant, store and repository cache without naming the crates underneath.
pub use mindcore_spoke::entry::activation;
pub use mindcore_spoke::entry::TenantRepos;
pub use mindcore_spoke::Cognition;
pub use mindcore_sqlite::{KnowledgeEntryPage, MindStore, TenantAuthorities, TenantDb};
pub use scoped_read::{ScopedKnowledge, SessionNegotiation};
pub use spoke_schemas::Principal;
// The Memory lifecycle DTOs the facade methods take and answer with: a host that links only this
// crate names the existing SPOKE request and response types instead of a parallel schema.
pub use spoke_schemas::{
    MemoryCandidatesDismissRequest, MemoryCandidatesDismissResponse, MemoryCandidatesGetRequest,
    MemoryCandidatesGetResponse, MemoryCandidatesListRequest, MemoryCandidatesListResponse,
    MemoryCandidatesReviewRequest, MemoryCaptureRequest, MemoryGrantsGrantRequest,
    MemoryGrantsGrantResponse, MemoryGrantsListRequest, MemoryGrantsListResponse,
    MemoryGrantsRevokeRequest, MemoryGrantsRevokeResponse, MemoryRecallRequest,
    MemoryRecordsCreateRequest, MemoryRecordsCreateResponse, MemoryRecordsDeleteRequest,
    MemoryRecordsDeleteResponse, MemoryRecordsGetRequest, MemoryRecordsGetResponse,
    MemoryRecordsListRequest, MemoryRecordsListResponse, MemoryRecordsPromoteRequest,
    MemoryRecordsPromoteResponse, MemoryRecordsUpdateRequest, MemoryRecordsUpdateResponse,
    MemorySpacesFreezeRequest, MemorySpacesFreezeResponse, MemorySpacesUnfreezeRequest,
    MemorySpacesUnfreezeResponse, MemorySubjectsEnsureRequest, MemorySubjectsEnsureResponse,
    MemorySubjectsFenceRequest, MemorySubjectsFenceResponse, MemorySubjectsGetRequest,
    MemorySubjectsGetResponse,
};
// The result and receipt vocabulary every facade call answers with: a host that links only this
// crate matches outcomes and refusal codes without naming `spoke-operations`, and reads a batch
// receipt's typed state instead of decoding its JSON.
pub use mindcore_spoke::entry::batch::{BatchReceipt, BatchState};
pub use mindcore_spoke::entry::receipt::Receipt;
// The adoption, document-write, search and pagination DTOs the knowledge entry points take and
// answer with, so a host that links only this crate names the existing types instead of reaching
// beneath them.
pub use spoke_schemas::{KnowledgeAdoptRequest, KnowledgeAdoptResponse, KnowledgeEntry};
// The collaborator seam `IngestProviders` binds: a host that links only this crate implements
// its extractor, reviewer and settlement policy without naming `mindcore-spi`.
pub use mindcore_spi::{
    DocumentRef, PolicyDecision, PolicyHook, Reasoner, SearchHit, SectionHandle, SettlementDraft,
    SpiError, StructuredReasonRequest,
};
// The workflow facade's return types and the provider traits a host builds its mocks with: a
// consumer that links only this crate reads a pack and an absorb outcome, and implements its
// embedder, reasoner and lens without naming `mindcore-spi` or the workflow binding.
pub use mindcore_spi::{
    AbsorbCandidateOutcome, CognitiveTaskKind, ContextPack, DeliberateOutcome, DomainLens,
    Embedder, EmbeddingIdentity, Evidence, LensOutput, ProposalDraft, Recommendation,
};
// The execution seams a host composes once: it names its own timer and worker, and no
// `mindcore-spi` dependency enters its graph for that.
pub use mindcore_spi::{
    Blocking, BlockingJoin, BlockingOutcome, Completion, DeadlineTimer, HostServices,
    MutatingWorkRegistry, Timer, WorkerRegistration,
};
// The external consumer's mock workflow binding uses only the existing SPI contract. These are
// visibility-only re-exports; no production entry point or behavior is added.
pub use mindcore_spi::{
    AbsorbSnapshot, CandidateLifecycle, CaptureOutcome, CapturedCandidate, CitedRecord,
    DeliberateRequest, DeliberateSnapshot, MindCapabilities, PageFact, PageVector, PageVectors,
    RecallSnapshot, RecordFill, SettledRecord, SettledRevision, SnapshotFact, SpiMindWorkflows,
    WorkflowBinding,
};
// The record vocabulary a context pack and a validated proposal expose: a consumer reads a
// pack's records and a cognition proposal without naming `spoke-schemas`.
pub use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
pub use spoke_schemas::data::cognition::{CognitionReference, CognitionTarget};
pub use spoke_schemas::memory_candidates_review_request::Decision as MemoryCandidatesReviewDecision;
pub use spoke_schemas::{CognitionRecord, RetainedRecord};
pub use tools::{workflow_reject, MindProviders};
use tools::{ExtensionTools, KnowledgeTools, WorkflowTools};

/// The tenant authority database file `MindStore::open` must open so that
/// `Mind::open_authenticated` accepts the pair: `<tenant>/authority.sqlite3`, the layout the
/// tenant cache already writes.
pub fn authority_database(tenant: &TenantDb) -> std::path::PathBuf {
    tenant.directory.join("authority.sqlite3")
}

/// The `tools.*` namespace this runtime owns.
const TOOLS_NAMESPACE: &str = "mindcore";

/// The id of the retired product adoption tool.
///
/// The id is dropped from every host registration, so no host can advertise or install anything
/// under it.
const RETIRED_ADOPT_TOOL: &str = "tools.mindcore.adopt";

/// The tool ids the runtime reserves: those it advertises, plus the retired adoption tool. A
/// host registration carrying one is dropped, so no host can advertise or install anything the
/// runtime serves, or anything under the id a retired tool once answered. Host tools keep every
/// other id, inside the namespace and out.
///
/// The set is derived from [`WorkflowTools::advertised`] — the one list advertisement and
/// installation both read — so a tool added there is reserved without touching this filter.
fn reserved_tools() -> Vec<&'static str> {
    let mut reserved: Vec<&str> = tools::WorkflowTools::advertised_ids();
    reserved.push(tools::READ_CONTAINER_VIEW);
    reserved.push(tools::KNOWLEDGE_WRITE_RECEIPT);
    reserved.push(tools::DELETE_KNOWLEDGE_DOCUMENT);
    reserved.push(tools::KNOWLEDGE_HISTORY_GET);
    reserved.push(tools::KNOWLEDGE_PUBLISH_BATCH);
    reserved.push(tools::KNOWLEDGE_BATCH_IDENTITY);
    reserved.push(tools::ASSEMBLE_MIND_FRAME);
    reserved.push(RETIRED_ADOPT_TOOL);
    reserved
}

/// The host's current-view policy for a served `assemble`: the same `mindcore_append_order`
/// selection the derived `MindState` answers with, so one host never refuses a peer's current
/// cognition view while its own cognition read renders it.
pub fn assemble_view_policy() -> Arc<dyn CurrentViewPolicy + Send + Sync> {
    Arc::new(LastCommitted)
}

/// The Mindcore serving side over one host store and the per-tenant authority cache.
///
/// The workflow engine runs on the same pool the host's store serves, so a tool call and a
/// registry read see one snapshot boundary. The engine never opens a transaction across provider
/// work; each workflow keeps its own `SpiError` classification.
///
/// The knowledge face does not: its every statement runs on the authority database of the tenant
/// the authenticated peer names, selected before the Mind admission. The host passes the cache once
/// and the runtime never invents a tenant.
pub struct MindcoreServe {
    store: MindStore,
    tenants: Arc<TenantAuthorities>,
    /// The process's one document-store cache, warmed by the host at startup and reused by the
    /// sweeper and by every connection's write split (`tenant-authority.md` §1.5).
    repos: Arc<TenantRepos>,
    reflections: bool,
    publish: Arc<JournalPublisher>,
}

/// The host's journal publisher: a settlement leg without one is refused by the binding, and the
/// runtime never invents a publisher.
type JournalPublisher = dyn Fn(&[Value]) -> Result<(), SpiError> + Send + Sync;

impl MindcoreServe {
    /// Build over the host's store, its tenant authority cache and its document-store cache.
    ///
    /// `repos` is the cache the host already warmed at startup: the sweeper and every served write
    /// split share it, so no connection pays a first labelled write for a repository open and
    /// recovery (`tenant-authority.md` §1.5).
    ///
    /// `reflections` matches the memory adapter instance the host serves. `publish` is the
    /// host's journal publisher: a settlement leg without one is refused by the binding, and the
    /// runtime never invents a publisher.
    pub fn new(
        store: MindStore,
        tenants: Arc<TenantAuthorities>,
        repos: Arc<TenantRepos>,
        reflections: bool,
        publish: impl Fn(&[Value]) -> Result<(), SpiError> + Send + Sync + 'static,
    ) -> SpokeResult<Self> {
        // Every assembly validates one authority before it builds anything, with or without an
        // override builder: the store's composition and the cache's must be the same value.
        if let SpokeResult::Reject(reject) =
            mindcore_spoke::ensure_same_composition(store.services(), repos.services())
        {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok(Self {
            store,
            tenants,
            repos,
            reflections,
            publish: Arc::new(publish),
        })
    }

    /// The engine one surface serves: each workflow call resolves the Mind it reaches from the
    /// `space_id` the request carries, through the registry row.
    fn workflows(&self) -> Arc<SpiMindWorkflows> {
        let publish = Arc::clone(&self.publish);
        let binding = MemoryWorkflowBinding::new(self.store.pool(), self.reflections)
            .with_publisher(move |targets| publish(targets))
            .with_host_services(self.store.services().clone());
        Arc::new(SpiMindWorkflows::with_host_services(
            binding,
            self.store.services().clone(),
        ))
    }

    /// Compose the host's one execution composition for this surface.
    ///
    /// The value reaches the store (and every handle it opens), the document-store cache the
    /// gate and projection read, and — through the store — the workflow binding. A cache that
    /// already published a store, or that is shared with another owner, cannot be re-composed:
    /// serving two compositions from one surface is refused instead of mixed.
    pub fn with_host_services(
        mut self,
        services: mindcore_spi::HostServices,
    ) -> Result<Self, SpokeReject> {
        self.store = self.store.with_host_services(services.clone());
        // The cache may already compose this exact value (the daemon installs it at construction
        // and passes the shared cache here): that is the one consistent assembly. A different
        // composition is installed only while the cache is still uniquely ours and cold; anything
        // else is refused instead of serving two compositions.
        if self.repos.services().same_composition(&services) {
            return Ok(self);
        }
        let cache = std::sync::Arc::get_mut(&mut self.repos).ok_or_else(|| SpokeReject {
            code: SpokeRejectCode::InternalError,
            message:
                "the document cache composes another host, so one composition cannot be served"
                    .to_owned(),
            details: None,
        })?;
        match cache.install_services(services) {
            spoke_operations::SpokeResult::Ok(()) => Ok(self),
            spoke_operations::SpokeResult::Reject(reject) => Err(reject),
        }
    }

    #[cfg(test)]
    pub(crate) async fn frame_composition_for_authenticated_principal(
        &self,
        principal: Principal,
    ) -> SpokeResult<frame::FrameComposition> {
        frame::FrameComposition::for_authenticated_principal(principal, &self.repos).await
    }

    /// Create a frame session from a principal authenticated by the host.
    /// Grant expiry is checked at each operation using the trusted system clock, not caller time.
    pub async fn frame_session_for_authenticated_principal(
        &self,
        principal: Principal,
    ) -> SpokeResult<Arc<dyn mindcore_spi::frame::FrameSession>> {
        self.frame_session_for_authenticated_principal_with_clock(
            principal,
            Arc::new(mindcore_spi::frame::SystemFrameClock),
        )
        .await
    }

    /// Create a session using a trusted host clock queried for each authorization operation.
    /// The host must not supply a clock controlled by the frame caller.
    pub async fn frame_session_for_authenticated_principal_with_clock(
        &self,
        principal: Principal,
        clock: Arc<dyn mindcore_spi::frame::FrameClock>,
    ) -> SpokeResult<Arc<dyn mindcore_spi::frame::FrameSession>> {
        match frame::FrameComposition::for_authenticated_principal_with_clock(
            principal,
            &self.repos,
            clock,
        )
        .await
        {
            SpokeResult::Ok(composition) => SpokeResult::Ok(Arc::new(composition)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Assemble the ports, manifest and tool registrations for `ConnectResponderOptions`.
    ///
    /// Nothing is served until the host creates its responder and calls
    /// [`MindcoreSurface::register`]: `connect_responder` starts its own receive task and never
    /// installs handlers from the manifest.
    ///
    /// Asynchronous because the adoption source is checked against the registry: the source must
    /// not collide with any Mind that exists at assembly.
    pub async fn surface(&self, faces: ServeFaces) -> SpokeResult<MindcoreSurface> {
        // One surface runs on one execution ownership: the value the store was
        // composed with, so a workflow call and its nested provider calls cannot
        // disagree about where a deadline or a blocking job runs.
        if let SpokeResult::Reject(reject) =
            mindcore_spoke::ensure_same_composition(self.store.services(), self.repos.services())
        {
            return SpokeResult::Reject(reject);
        }
        let mut faces = faces;
        faces.providers.services = self.store.services().clone();
        if faces.history && !faces.knowledge {
            return SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::InvalidInput,
                message: "ServeFaces.history requires ServeFaces.knowledge".to_string(),
                details: None,
            });
        }
        if let SpokeResult::Reject(reject) = self.adoption_assembly(&faces).await {
            return SpokeResult::Reject(reject);
        }
        let principals = faces.principals;
        let workflows = self.workflows();
        let engine: Arc<dyn MindWorkflows> = workflows.clone();
        let knowledge_port = faces.knowledge.then(|| {
            let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.tenants)));
            knowledge_port(&self.tenants, &self.repos, &routed)
        });
        let mut tools = WorkflowTools::new(
            engine,
            Arc::clone(&principals),
            faces.providers,
            self.store.pool(),
        )
        .registrations();
        if let Some(port) = &knowledge_port {
            tools.extend(
                KnowledgeTools::new(
                    Arc::clone(port),
                    Arc::clone(&principals),
                    Arc::clone(&faces.principal_tenants),
                )
                .registrations(),
            );
            tools.extend(
                ExtensionTools::new(
                    Arc::clone(port),
                    Arc::new(SplitKnowledgePort::new(
                        Arc::clone(&self.tenants),
                        Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.tenants))),
                        Arc::clone(&self.repos),
                    )),
                    Arc::clone(&self.repos),
                    self.store.pool(),
                    Arc::clone(&principals),
                    Arc::clone(&faces.principal_tenants),
                    self.reflections,
                    self.store.services().clone(),
                )
                .registrations(),
            );
        }
        let reserved = reserved_tools();
        tools.extend(
            faces
                .tools
                .into_iter()
                .filter(|tool| !reserved.contains(&tool.descriptor.capability_id.as_str())),
        );
        let adoption_configured = faces.adoption.is_some();
        let manifest = match derive_manifest(
            faces.manifest,
            faces.memory.as_deref(),
            faces.knowledge,
            faces.history,
            adoption_configured,
            &tools,
        ) {
            SpokeResult::Ok(manifest) => manifest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let memory = faces.memory;
        let knowledge = faces.knowledge.then(|| KnowledgeFaces {
            routed: Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.tenants))),
            tenants: Arc::clone(&self.tenants),
            repos: Arc::clone(&self.repos),
            principals: Arc::clone(&principals),
            principal_tenants: Arc::clone(&faces.principal_tenants),
            history: faces.history,
            adoption: faces.adoption,
        });
        SpokeResult::Ok(MindcoreSurface {
            memory_ports: Arc::new(MindPorts {
                memory: memory.clone(),
                scoped: None,
                knowledge: None,
                view: None,
                hydration: None,
                history: None,
                adoption: None,
            }),
            manifest,
            tools,
            workflows,
            pool: self.store.pool(),
            memory,
            knowledge,
        })
    }

    /// The adoption source's assembly refusals, all before any port or registration exists: an
    /// empty scope id or collection, a source that collides with a registered Mind's collection
    /// or id — every registered Mind is a possible destination — and adoption requested without
    /// the knowledge face that admits it.
    ///
    /// Checks three and four see the Minds that exist at assembly; the port makes the same two
    /// decisions per call, because a Mind created afterwards can take a colliding id or
    /// collection.
    async fn adoption_assembly(&self, faces: &ServeFaces) -> SpokeResult<()> {
        let Some(route) = &faces.adoption else {
            return SpokeResult::Ok(());
        };
        if route.scope_id.is_empty() {
            return invalid_input("the adoption source names an empty scope id");
        }
        if route.source.collection.is_empty() {
            return invalid_input("the adoption source names an empty collection");
        }
        if !faces.knowledge {
            return invalid_input("ServeFaces.adoption requires ServeFaces.knowledge");
        }
        let pool = self.store.pool();
        if let SpokeResult::Reject(reject) = registered(
            &pool,
            "SELECT 1 FROM minds WHERE knowledge_collection = ?",
            &route.source.collection,
            "knowledge collection",
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) = registered(
            &pool,
            "SELECT 1 FROM minds WHERE space_id = ?",
            &route.scope_id,
            "id",
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok(())
    }
}

/// The per-Mind scoped knowledge face: one store and one admission for every Mind.
///
/// The store is layer 1's served port over the per-call routed store, so every call resolves the
/// collection from the admitted `scope_id` and its authority from the bound tenant. The admission
/// is the callback Connect runs on its blocking pool, and it runs the tenant selection *before* the
/// Mind admission: a peer whose principal names no tenant, or names one whose authority cannot
/// open, never reaches a registry statement.
///
/// `session` is the connection's minted id, bound into every request of that connection so a
/// commit's attribution can name the connection rather than a process-wide value.
/// The served knowledge port: the split write boundary over the per-call routed store, wrapped by
/// the caller-authorizing face. One construction serves every connection and the container tool;
/// the connection's own scope binding is what distinguishes its requests.
fn knowledge_port(
    tenants: &Arc<TenantAuthorities>,
    repos: &Arc<TenantRepos>,
    routed: &Arc<RoutedKnowledgeStore>,
) -> Arc<MindKnowledgePort> {
    let routed_store: Arc<dyn ScopedKnowledgeBoundary> = routed.clone();
    let split = Arc::new(SplitKnowledgePort::new(
        Arc::clone(tenants),
        routed_store,
        Arc::clone(repos),
    ));
    Arc::new(
        MindKnowledgePort::new(
            Arc::clone(tenants),
            Arc::clone(repos),
            split.clone(),
            routed.clone(),
        )
        .with_split(split),
    )
}

fn scoped_knowledge(
    store: Arc<dyn ScopedKnowledgePort + Send + Sync>,
    principals: MemoryAdmission,
    tenants: &Arc<TenantAuthorities>,
    session: &str,
) -> Arc<RemoteScopedKnowledgeFace> {
    let tenant_cache = Arc::clone(tenants);
    let session = session.to_string();
    let admission: ScopedKnowledgeAdmission = Arc::new(move |peer_id, selector| {
        let (principal, scope_id) = match admitted_peer(&principals, peer_id, selector) {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let tenant = match selected_tenant(&tenant_cache, &principal) {
            SpokeResult::Ok(tenant) => tenant,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            admitted_mind_in(&tenant.pool, &principal.principal_id, &scope_id)
        {
            return SpokeResult::Reject(reject);
        }
        let mut scope = base_scope(scope_id);
        bind_caller(
            &mut scope,
            &principal.principal_id,
            &tenant.tenant,
            &session,
        );
        match validate_admission_scope(&scope) {
            SpokeResult::Ok(()) => SpokeResult::Ok(scope),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    });
    Arc::new(RemoteScopedKnowledgeFace { store, admission })
}

/// The per-Mind scoped history face: the grant-checking port over the same routed store the
/// knowledge face wraps, with one admission for every Mind and Connect's durable dedup store.
///
/// The admission is the knowledge face's tenant selection, then the Mind admission, and then stops:
/// history compares a request scope with the admitted one byte for byte, so the returned scope
/// carries the Mind and nothing else — a caller binding here would refuse every scoped request. The
/// port reads the tenant from the `Principal`, which the host attached it to.
async fn served_history(
    tenants: &Arc<TenantAuthorities>,
    principals: MemoryAdmission,
    principal_tenants: Arc<BTreeMap<String, String>>,
    routed: &Arc<RoutedKnowledgeStore>,
) -> Arc<dyn RemoteHistoryService> {
    let routed_port: Arc<dyn spoke_operations::HistoryPort + Send + Sync> = routed.clone();
    let port: Arc<dyn spoke_operations::HistoryPort + Send + Sync> =
        Arc::new(MindHistoryPort::new(Arc::clone(tenants), routed_port));
    let tenant_cache = Arc::clone(tenants);
    let admission: ScopedHistoryAdmission = Arc::new(move |peer_id, selector| {
        let (principal, scope_id) = match admitted_peer(&principals, peer_id, selector) {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let tenant = match selected_tenant(&tenant_cache, &principal) {
            SpokeResult::Ok(tenant) => tenant,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            admitted_mind_in(&tenant.pool, &principal.principal_id, &scope_id)
        {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok((principal, base_scope(scope_id)))
    });

    let peer_only: HistoryAdmission = Arc::new(no_peer_only_admission);
    // The dedup selection: the same principal→tenant table admission reads, with each tenant's
    // authority opened lazily on the connection's first prune for it. No tenant is opened for a
    // connection that never prunes, and one tenant's open failure answers only for its own
    // principals.
    let tenants_index = Arc::new(history_dedup::TenantIndex::new(
        Arc::clone(&principal_tenants),
        Arc::clone(tenants),
    ));
    Arc::new(
        HistoryPortService::new(port, peer_only)
            .with_scoped_admission(admission)
            .with_dedup_store(Arc::new(history_dedup::SqliteHistoryDedupStore::new(
                tenants_index,
            ))),
    )
}

/// The per-Mind adoption face: layer 4's one-transaction copy over the configured source, admitted
/// through the knowledge face's callbacks and answered with the admitted scope as it is — the
/// caller binding belongs to the face that binds it, and Connect's destination check compares the
/// request's destination with this scope.
///
/// The admission runs the tenant selection, the Mind admission, and then the operation's own grant,
/// through the same [`authorize_knowledge`] call the port makes: Connect answers a recorded adoption
/// replay after admission alone, so a peer whose knowledge grant was revoked would otherwise
/// receive the recorded entry while any other Mind grant still admits it. Requiring the grant here
/// refuses that peer on every path, replayed outcomes included.
///
/// The peer-only admission `AdoptionPortService::new` requires never answers:
/// `with_scoped_admission` replaces it in place. The dedup default is Connect's bounded in-memory
/// store, because an adoption's recorded outcome need not outlive the session.
fn served_adoption(
    tenants: &Arc<TenantAuthorities>,
    principals: MemoryAdmission,
    route: AdoptionRoute,
) -> Arc<dyn RemoteAdoptionService> {
    let port: Arc<dyn AdoptionPort + Send + Sync> = Arc::new(
        crate::adoption::AdoptionService::new(Arc::clone(tenants), route),
    );
    let tenant_cache = Arc::clone(tenants);
    let admission: ScopedAdoptionAdmission = Arc::new(move |peer_id, selector| {
        let (principal, scope_id) = match admitted_peer(&principals, peer_id, selector) {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let tenant = match selected_tenant(&tenant_cache, &principal) {
            SpokeResult::Ok(tenant) => tenant,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            admitted_mind_in(&tenant.pool, &principal.principal_id, &scope_id)
        {
            return SpokeResult::Reject(reject);
        }
        let granted = admit_adoption_grant(&tenant.pool, &principal.principal_id, &scope_id);
        if let SpokeResult::Reject(reject) = granted {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok((principal, base_scope(scope_id)))
    });
    let peer_only: AdoptionAdmission = Arc::new(no_peer_only_admission);
    Arc::new(AdoptionPortService::new(port, peer_only).with_scoped_admission(admission))
}

/// The tenant the authenticated peer's `Principal` names, opened on its authority database.
///
/// This is the first step of every served face's admission, and it runs before the Mind admission:
/// no registry or grant statement of the knowledge, history or adoption face executes on a database
/// the caller did not select. A principal its mapping left bare answers the same fixed refusal an
/// unmapped peer gets — the tenant is never invented, and a peer with no tenant row never reaches a
/// statement.
fn selected_tenant(
    tenants: &TenantAuthorities,
    principal: &Principal,
) -> SpokeResult<Arc<TenantDb>> {
    let Some(tenant) = principal_tenant(principal) else {
        return SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: "knowledge scope not authorized".to_string(),
            details: None,
        });
    };
    match Handle::current().block_on(tenants.for_tenant(tenant)) {
        SpokeResult::Ok(db) => SpokeResult::Ok(db),
        SpokeResult::Reject(reject) => fault_out_of_admission(&reject),
    }
}

/// The Mind admission, on the authority the tenant selection returned.
///
/// A refusal the Mind admission owns travels untouched; any other fault is the store's, and takes
/// the internal-error channel rather than the fixed admission refusal.
fn admitted_mind_in(pool: &SqlitePool, principal: &str, scope_id: &str) -> SpokeResult<()> {
    match Handle::current().block_on(admitted_mind(pool, principal, scope_id)) {
        Ok(_) => SpokeResult::Ok(()),
        Err(reject) if is_mind_admission_refusal(&reject) => SpokeResult::Reject(reject),
        Err(reject) => fault_out_of_admission(&reject),
    }
}

/// The operation grant the adoption face's admission requires: one live grant in the Mind's space
/// covering both capabilities, decided by [`authorize_knowledge`] — the same call, on its own
/// transaction, the port makes inside the copy's.
///
/// It is not one atomic step with any later write; the port re-checks on the transaction that
/// writes. This read exists so no path reaches a recorded outcome without it.
fn admit_adoption_grant(pool: &SqlitePool, principal: &str, scope_id: &str) -> SpokeResult<()> {
    Handle::current().block_on(async {
        let mut transaction = match pool.begin().await {
            Ok(transaction) => transaction,
            Err(_) => return admission_storage_unavailable(),
        };
        let decided = authorize_knowledge(
            &mut transaction,
            principal,
            &SpaceId::new(scope_id),
            &crate::adoption::ADOPTION_CAPABILITIES,
        )
        .await;
        let _ = transaction.rollback().await;
        decided
    })
}

/// The admission's storage answer: the same fixed text the knowledge face gives, so a broken store
/// is never reported as the admission refusal.
fn admission_storage_unavailable<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "knowledge storage is unavailable".to_string(),
        details: None,
    })
}

/// Whether `value` occupies a registry row of `query`. `Ok` answers a free value; a taken one is
/// the adoption source's assembly refusal, naming `what`, and a statement failure is the fixed
/// storage answer.
async fn registered(
    pool: &SqlitePool,
    query: &'static str,
    value: &str,
    what: &str,
) -> SpokeResult<()> {
    let taken: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(query)
        .bind(value)
        .fetch_optional(pool)
        .await;
    match taken {
        Ok(None) => SpokeResult::Ok(()),
        Ok(Some(_)) => invalid_input(format!(
            "the adoption source {value} is a registered Mind's {what}"
        )),
        Err(_) => SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: "mind storage is unavailable".to_string(),
            details: None,
        }),
    }
}

/// The adoption source's assembly refusal: the host's configuration is not one the surface can
/// serve, and no port or registration is built.
fn invalid_input(message: impl Into<String>) -> SpokeResult<()> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: message.into(),
        details: None,
    })
}

/// Steps one to three of the served-face admission, shared by the knowledge, history and adoption
/// callbacks: the host's own peer mapping, then the Mind the request's selector names.
///
/// It answers the principal and the selector's scope id and stops there: the tenant selection and
/// the Mind admission run per face, on the tenant the principal names (§1.3 of the normative spec).
/// The caller binding and its validation belong to the face that installs it — the knowledge face
/// binds the caller, while history and adoption return the scope unbound, because both compare a
/// request scope with the admitted one byte for byte.
fn admitted_peer(
    principals: &MemoryAdmission,
    peer_id: &str,
    selector: Option<&str>,
) -> SpokeResult<(Principal, String)> {
    match principals(peer_id) {
        SpokeResult::Ok(principal) => {
            SpokeResult::Ok((principal, selector.unwrap_or_default().to_string()))
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The admitted scope every served face returns: the Mind the selector names and no other
/// member. A face adds only its own step — the knowledge face binds the caller, and history and
/// adoption return it as it is.
pub(crate) fn base_scope(scope_id: String) -> Scope {
    Scope {
        cognition: None,
        entry_ids: None,
        entry_types: None,
        extensions: None,
        fork_id: None,
        scope_id,
        source_id: None,
        timeline_event_ids: None,
        timeline_scale: None,
        viewpoint: None,
    }
}

/// The peer-only admission a `HistoryPortService` or `AdoptionPortService` requires before it is
/// given a scoped one. It never answers: no request reaches it once
/// [`HistoryPortService::with_scoped_admission`] has replaced it, and a face that composed this one
/// alone would have no Mind to admit to.
fn no_peer_only_admission(_peer_id: &str) -> SpokeResult<(Principal, Scope)> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::CapabilityPortMissing,
        message: "the served face admits through its scoped admission only".to_string(),
        details: None,
    })
}

/// One connection's ports plus the negotiation fact the host binds to its responder.
///
/// The value is the only supported session wiring: it carries the [`SessionNegotiation`] handle,
/// so no caller can drop it, and it delegates every serving probe to the composed ports. A host
/// that does not bind the negotiation keeps the pre-negotiation answer (no retirement).
pub struct SessionPorts {
    ports: Arc<dyn RemoteServePorts + Send + Sync>,
    negotiation: Arc<SessionNegotiation>,
    /// The session's concrete scoped entry, so the host's per-session invoke gate can complete
    /// the request whose signed response it just sent.
    scoped: Option<Arc<ScopedKnowledge>>,
}

impl SessionPorts {
    /// The negotiation handle the host binds to this connection's `ConnectResponder`.
    pub fn negotiation(&self) -> &Arc<SessionNegotiation> {
        &self.negotiation
    }

    /// Complete the knowledge request whose signed response (or refusal) the host just sent:
    /// clear its view routing bit and every transient catalog it still holds.
    ///
    /// The pinned 0.20 responder gives the host no completion callback, so the daemon's
    /// per-session invoke gate calls this after the matching response send and before it
    /// releases the session permit (`standard-cohort.md` §3.4). A session with no knowledge face
    /// has nothing to complete.
    pub fn finish_request(&self) {
        if let Some(scoped) = &self.scoped {
            scoped.finish_request();
        }
    }
}

impl RemoteServePorts for SessionPorts {
    fn as_baseline(&self) -> Option<&(dyn BaselinePorts + Send + Sync)> {
        self.ports.as_baseline()
    }

    fn as_knowledge(&self) -> Option<Arc<RemoteKnowledgeFace>> {
        self.ports.as_knowledge()
    }

    fn as_knowledge_view(&self) -> Option<&(dyn KnowledgeViewPort + Send + Sync)> {
        self.ports.as_knowledge_view()
    }

    fn as_scoped_knowledge(&self) -> Option<Arc<RemoteScopedKnowledgeFace>> {
        self.ports.as_scoped_knowledge()
    }

    fn as_computable(&self) -> Option<&dyn ComputablePort> {
        self.ports.as_computable()
    }

    fn as_fork_timeline(&self) -> Option<&dyn ForkTimelineQueryPort> {
        self.ports.as_fork_timeline()
    }

    fn as_extract(&self) -> Option<&dyn RemoteExtractService> {
        self.ports.as_extract()
    }

    fn as_memory(&self) -> Option<Arc<dyn RemoteMemoryService>> {
        self.ports.as_memory()
    }

    fn as_history(&self) -> Option<Arc<dyn RemoteHistoryService>> {
        self.ports.as_history()
    }

    fn as_hydration(&self) -> Option<Arc<dyn RemoteHydrationService>> {
        self.ports.as_hydration()
    }

    fn as_adoption(&self) -> Option<Arc<dyn RemoteAdoptionService>> {
        self.ports.as_adoption()
    }
}

/// The runtime's own ports: the host's memory service and, when `ServeFaces` asks for them, the
/// per-Mind scoped knowledge, history and adoption faces.
///
/// Each face composes behind its own configuration: knowledge when the flag asks for it, history
/// over that same routed store, and adoption when the host configured a source. A call to a face
/// the host did not compose is refused on the responder's dispatch-deny branch, wire
/// `capability_missing`, which the Rust dialer surfaces as `CapabilityPortMissing`. The storage
/// under all three is registry-routed: each op resolves the Mind's collection on the transaction
/// it opens.
struct MindPorts {
    memory: Option<Arc<dyn ServedMemory>>,
    /// The session's concrete scoped entry: the viewer face and the hydration face share it, and
    /// the responder probe resets its per-request view routing bit here.
    scoped: Option<Arc<ScopedKnowledge>>,
    knowledge: Option<Arc<RemoteScopedKnowledgeFace>>,
    /// The standard `spoke-knowledge-view` faces: one session's issued catalogs and pinned spans.
    view: Option<KnowledgeViewFace>,
    hydration: Option<Arc<dyn RemoteHydrationService>>,
    history: Option<Arc<dyn RemoteHistoryService>>,
    adoption: Option<Arc<dyn RemoteAdoptionService>>,
}

/// The responder takes the family's bare service; `ServedMemory` only adds the operation report.
fn remote_memory(memory: Arc<dyn ServedMemory>) -> Arc<dyn RemoteMemoryService> {
    memory
}

impl RemoteServePorts for MindPorts {
    fn as_memory(&self) -> Option<Arc<dyn RemoteMemoryService>> {
        self.memory.clone().map(remote_memory)
    }

    /// The responder probes this first for every knowledge op, before the view accessor and the
    /// store: clear the previous request's view routing bit.
    fn as_scoped_knowledge(&self) -> Option<Arc<RemoteScopedKnowledgeFace>> {
        if let Some(scoped) = &self.scoped {
            scoped.begin_request();
        }
        self.knowledge.clone()
    }

    /// A standard view request is served next: note it before the store call, the only signal
    /// the 0.20 responder gives a host for the retirement and mixing refusals.
    fn as_knowledge_view(&self) -> Option<&(dyn KnowledgeViewPort + Send + Sync)> {
        let view = self.view.as_ref()?;
        view.note_view_request();
        Some(view)
    }

    fn as_hydration(&self) -> Option<Arc<dyn RemoteHydrationService>> {
        self.hydration.clone()
    }

    fn as_history(&self) -> Option<Arc<dyn RemoteHistoryService>> {
        self.history.clone()
    }

    fn as_adoption(&self) -> Option<Arc<dyn RemoteAdoptionService>> {
        self.adoption.clone()
    }
}

/// The hydration face's peer admission: the session `Principal` and a scope carrying no Mind
/// (the handle's issued entry names it; `standard-cohort.md` limit L2). A peer the mapping
/// rejects answers the service's fixed `NOT_AUTHORIZED` before any port call.
fn hydration_admission(principals: MemoryAdmission) -> HydrationAdmission {
    Arc::new(
        move |peer_id: &str| match admitted_peer(&principals, peer_id, None) {
            SpokeResult::Ok((principal, _)) => {
                SpokeResult::Ok((principal, base_scope(String::new())))
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        },
    )
}

/// The host's side of the surface: non-capability manifest metadata and the face wiring the
/// runtime cannot invent.
pub struct ServeFaces {
    /// The responder's hello metadata. `capabilities` and `tools` are replaced with what the
    /// runtime actually serves; every other member stays the host's.
    pub manifest: HostCapabilityManifest,
    /// The host's memory family service. `None` composes no memory face and advertises none.
    ///
    /// Installing the service proves the `spoke-memory` family. It earns
    /// `spoke-memory-transfer` only by reporting all five §7.29–§7.33 operations through
    /// [`ServedMemory::operations`]: a signed manifest must not claim a family the bound service
    /// cannot show it dispatches. A bare `RemoteMemoryService` takes the trait's default and
    /// reports none.
    pub memory: Option<Arc<dyn ServedMemory>>,
    /// Whether the per-Mind knowledge face is composed.
    ///
    /// `true` composes the scoped knowledge face — [`MindKnowledgePort`] over the store's
    /// per-call routed store, with one admission for every Mind — and advertises
    /// `spoke-knowledge` and `spoke-knowledge-scoped` together. `false` composes and advertises
    /// none, and the knowledge ops keep the dispatch-deny answer. `ke-ownership` is not
    /// advertised in either case: the admitted scope carries no `viewpoint`, so the face cannot
    /// honour the flag and a request naming a `viewpoint` is refused — wire `op_unsupported` on
    /// the ownership conjunct — rather than silently served with the member dropped.
    ///
    /// The admission callback is synchronous and Connect runs it on its blocking pool, so it
    /// drives the admission through [`Handle::block_on`]: the host must run the responder on a
    /// **multi-thread** runtime. A single-thread runtime cannot run the callback's store read,
    /// and the callback would panic (contained by Connect as `INTERNAL_ERROR`).
    pub knowledge: bool,
    /// Whether the per-Mind history face is composed. Requires [`ServeFaces::knowledge`]: both
    /// history operations admit through that face's callbacks, so `true` here with `false` there
    /// is an assembly refusal (`InvalidInput`) before any port or registration is built.
    ///
    /// `true` composes the `spoke-history` family over the same routed store the knowledge face
    /// wraps: [`MindHistoryPort`] as the grant-checking port, one admission for every Mind that
    /// returns the admitted scope **without** the caller binding (Connect compares a request scope
    /// with the admitted one byte for byte), and Connect's durable dedup store. `false` composes
    /// and advertises neither.
    pub history: bool,
    /// The adoption source, or `None` for no adoption face.
    ///
    /// `Some(route)` composes the `spoke-knowledge-adoption` family and advertises it: layer 4's
    /// one-transaction copy reads `route.source` for every admitted Mind and writes the collection
    /// that Mind registered, resolved inside the call's transaction. The route describes the
    /// source side only — no destination is configured, so no wire value selects where a copy
    /// lands and no route map returns. `None` composes and advertises none.
    ///
    /// Requires [`ServeFaces::knowledge`]: the face admits through that face's callbacks and needs
    /// its co-capability. Assembly refuses (`InvalidInput`) before any port or registration is
    /// built when the scope id or collection is empty, or when either collides with a registered
    /// Mind — every registered Mind is a possible destination.
    pub adoption: Option<AdoptionRoute>,
    /// Maps the authenticated peer to the `Principal` the workflows admit. The same host mapping
    /// the memory face uses; never read from the wire.
    pub principals: MemoryAdmission,
    /// The tenant each authenticated principal's authority belongs to, keyed by principal id.
    ///
    /// The knowledge faces read the tenant from the `Principal` the host builds. The history
    /// prune's dedup store receives only Connect's retry key, which names the principal and no
    /// session, so it selects from this table. Both are derived from one peer table, so they cannot
    /// name different tenants for one principal.
    pub principal_tenants: Arc<BTreeMap<String, String>>,
    /// Providers and the domain lens injected into each workflow call.
    pub providers: MindProviders,
    /// Additional host tools: every descriptor is advertised and its handler installed, except
    /// registrations carrying one of the runtime's reserved tool ids — the four tools the
    /// runtime registers itself and the retired `tools.mindcore.adopt` — which are dropped on
    /// every surface.
    pub tools: Vec<ToolRegistration>,
}

/// Builds one tool's handler from the responder it serves.
type ToolInstall = dyn Fn(&Arc<ConnectResponder>) -> ToolHandler + Send + Sync;

/// One served tool: the descriptor the manifest advertises and the handler built for the responder
/// that serves it.
///
/// `ToolHandler` receives only JSON arguments, so a handler that needs the authenticated peer holds
/// the responder it serves — weakly: a handler must never extend its session's lifetime, and a
/// handler bound to one session must not be installed on another.
pub struct ToolRegistration {
    descriptor: ToolDescriptor,
    install: Box<ToolInstall>,
}

impl ToolRegistration {
    pub fn new(
        descriptor: ToolDescriptor,
        install: impl Fn(&Arc<ConnectResponder>) -> ToolHandler + Send + Sync + 'static,
    ) -> Self {
        Self {
            descriptor,
            install: Box::new(install),
        }
    }
}

/// The assembled surface: what `ConnectResponderOptions` takes, and the handler installation that
/// must run before inbound hello traffic reaches the responder.
pub struct MindcoreSurface {
    /// The memory face's ports, and genuine absence for every other family. No baseline provider
    /// is composed.
    ///
    /// The knowledge faces are deliberately absent here: their admission binds a session, and a
    /// process-wide value would answer the wrong question for two live connections of one peer. A
    /// host serves them through [`ports_for_session`](Self::ports_for_session), which requires the
    /// connection's own id — there is no session-free knowledge handle a host can install by
    /// mistake and watch refuse every valid request.
    pub memory_ports: Arc<dyn RemoteServePorts + Send + Sync>,
    /// Advertise this manifest: it lists exactly the capabilities `ports` and the registrations
    /// serve.
    pub manifest: HostCapabilityManifest,
    tools: Vec<ToolRegistration>,
    /// The engine behind the tools: its query slot is the in-memory half of identity retirement.
    workflows: Arc<SpiMindWorkflows>,
    /// The pool the vectors live on: the disk half of identity retirement.
    pool: SqlitePool,
    /// The host's memory face, shared unchanged into every session's ports.
    memory: Option<Arc<dyn ServedMemory>>,
    /// The knowledge face's ingredients, so a connection's ports can be composed from them.
    knowledge: Option<KnowledgeFaces>,
}

/// What the knowledge, history and adoption faces are built from: the routed store over the tenant
/// cache, the cache itself, the host's principal mapping and the host's adoption route.
struct KnowledgeFaces {
    routed: Arc<RoutedKnowledgeStore>,
    tenants: Arc<TenantAuthorities>,
    /// The process's one document-store cache, shared with the host's startup warm and its sweeper:
    /// a session adds only its binding, never a second cache that would reopen and recover the
    /// tenant's repository on its first labelled write.
    repos: Arc<TenantRepos>,
    principals: MemoryAdmission,
    principal_tenants: Arc<BTreeMap<String, String>>,
    /// Whether the history face is composed beside the knowledge face.
    history: bool,
    adoption: Option<AdoptionRoute>,
}

impl MindcoreSurface {
    /// The ports for one connection, with `session` bound into every knowledge request.
    ///
    /// This is the only handle that serves knowledge: the admission requires a session, so a host
    /// cannot install a face whose binding would refuse every request. The daemon mints one session
    /// per accepted connection and calls this once per connection, so two live connections of one
    /// peer carry distinct attribution. Composing is one `Arc` clone for the memory face and one
    /// closure per composed knowledge face, so no per-request work is added.
    /// The host MUST bind the returned [`SessionNegotiation`] to the connection's responder:
    /// `serve_ports` cannot see the negotiated capability set (SPOKE 0.20 gives a serving port no
    /// per-request context), so the retirement decision reads the same public manifest
    /// intersection the responder's dispatch gate uses. A session whose client never binds keeps
    /// the pre-negotiation answer: no retirement.
    pub async fn ports_for_session(&self, session: &str) -> SessionPorts {
        let negotiation = Arc::new(SessionNegotiation::new(self.manifest.capabilities.clone()));
        let Some(faces) = &self.knowledge else {
            return SessionPorts {
                ports: Arc::clone(&self.memory_ports),
                negotiation,
                scoped: None,
            };
        };
        let port = knowledge_port(&faces.tenants, &faces.repos, &faces.routed);
        let scoped = Arc::new(ScopedKnowledge::new(
            Arc::clone(&port),
            Arc::clone(&negotiation),
        ));
        let gate_scoped = Arc::clone(&scoped);
        let store: Arc<dyn ScopedKnowledgePort + Send + Sync> = scoped.clone();
        let knowledge = scoped_knowledge(
            store,
            Arc::clone(&faces.principals),
            &faces.tenants,
            session,
        );
        let source: Arc<dyn StandardKnowledgeSource> = scoped.clone();
        let view = KnowledgeViewFace::new(Arc::clone(&source));
        let hydration_port: Arc<dyn KnowledgeHydrationPort + Send + Sync> =
            Arc::new(KnowledgeHydrationFace::new(source));
        let hydration: Arc<dyn RemoteHydrationService> = Arc::new(HydrationPortService::new(
            hydration_port,
            hydration_admission(Arc::clone(&faces.principals)),
        ));
        let history = match faces.history {
            true => Some(
                served_history(
                    &faces.tenants,
                    Arc::clone(&faces.principals),
                    Arc::clone(&faces.principal_tenants),
                    &faces.routed,
                )
                .await,
            ),
            false => None,
        };
        let adoption = faces
            .adoption
            .clone()
            .map(|route| served_adoption(&faces.tenants, Arc::clone(&faces.principals), route));
        SessionPorts {
            ports: Arc::new(MindPorts {
                memory: self.memory.clone(),
                scoped: Some(scoped),
                knowledge: Some(knowledge),
                view: Some(view),
                hydration: Some(hydration),
                history,
                adoption,
            }),
            negotiation,
            scoped: Some(gate_scoped),
        }
    }

    /// Retire one serving identity: clear its in-memory query slot, then delete its stored
    /// partition.
    ///
    /// This is the one supported host entry, so rotating identity never means remembering both
    /// halves. Returns how many stored vectors were deleted — zero for an identity with no rows —
    /// and another identity keeps its rows and its query slot. An identity with no dimension is
    /// refused as `InvalidInput`.
    ///
    /// Call it between recalls: the surface does not drain a recall already in flight for
    /// `identity`, and a fill that commits afterwards re-creates rows this call deleted.
    pub async fn retire_embedding_identity(
        &self,
        identity: &EmbeddingIdentity,
    ) -> SpokeResult<u64> {
        self.workflows.retire_identity(identity);
        let hash = match vectors::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ) {
            SpokeResult::Ok(hash) => hash,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        vectors::delete_identity_vectors(&self.pool, &hash).await
    }

    /// Install every served tool handler on `responder`.
    ///
    /// Run this before the host lets inbound hello traffic reach the responder: a dialer may invoke
    /// an advertised tool as soon as the session is established, and the responder does not read
    /// handlers from its manifest.
    pub fn register(&self, responder: &Arc<ConnectResponder>) -> SpokeResult<()> {
        for tool in &self.tools {
            let capability_id = tool.descriptor.capability_id.to_string();
            match responder.register_tool_handler(&capability_id, (tool.install)(responder)) {
                SpokeResult::Ok(()) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        SpokeResult::Ok(())
    }
}

/// Answer a storage fault inside the scoped knowledge admission through Connect's per-request
/// internal-error channel, never through the fixed admission refusal.
///
/// **Why a panic, deliberately.** Connect answers every admission `Reject` with one fixed
/// `NOT_AUTHORIZED` (`deny_knowledge_scope`), so a database fault returned as a `Reject` would be
/// byte-identical to an unadmitted caller and the caller could not tell a broken store from a
/// refusal. Connect does have one fault channel: it runs this callback under
/// `spawn_blocking`, catches a panic as that task's join error, and answers *that request* with
/// `INTERNAL_ERROR("knowledge admission failed")` — the panic payload stays host-side and never
/// reaches the wire, and nothing was sent to the store. Panicking here is therefore the
/// supported way to say "not a refusal"; the `panic!` below is intentional, not incidental.
///
/// The message is the store's own diagnostic: it is kept host-side by Connect and is what a host
/// logging the panic carries. It names local tables and columns, so it must not reach a peer —
/// and it does not.
fn fault_out_of_admission<T>(fault: &SpokeReject) -> T {
    panic!(
        "knowledge admission hit a storage fault, answered as this request's internal error: {} ({})",
        fault.message,
        fault.code.as_str()
    )
}

/// The advertised capabilities follow the composed faces: the memory family flag when a memory
/// service is attached and the transfer family flag when that service reports every one of
/// [`TRANSFER_OPERATIONS`]; the two knowledge flags the face can honour, `spoke-history` and
/// `spoke-knowledge-adoption` when each face is composed. No other family is composed, so none is
/// advertised.
fn face_capabilities(
    memory: Option<&dyn ServedMemory>,
    knowledge: bool,
    history: bool,
    adoption: bool,
) -> Vec<String> {
    let mut capabilities = Vec::new();
    if let Some(memory) = memory {
        capabilities.push(CAPABILITY_SPOKE_MEMORY.to_string());
        let reported = memory.operations();
        if TRANSFER_OPERATIONS
            .iter()
            .all(|operation| reported.contains(operation))
        {
            capabilities.push(CAPABILITY_SPOKE_MEMORY_TRANSFER.to_string());
        }
    }
    if knowledge {
        capabilities.push(CAPABILITY_SPOKE_KNOWLEDGE.to_string());
        capabilities.push(CAPABILITY_SPOKE_KNOWLEDGE_SCOPED.to_string());
        capabilities.push(CAPABILITY_SPOKE_KNOWLEDGE_VIEW.to_string());
    }
    if history {
        capabilities.push(CAPABILITY_SPOKE_HISTORY.to_string());
    }
    if adoption {
        capabilities.push(CAPABILITY_SPOKE_KNOWLEDGE_ADOPTION.to_string());
    }
    capabilities
}

/// Replace the host's capability claims with the served faces and registrations, then check the
/// manifest the responder will sign.
fn derive_manifest(
    mut manifest: HostCapabilityManifest,
    memory: Option<&dyn ServedMemory>,
    knowledge: bool,
    history: bool,
    adoption: bool,
    tools: &[ToolRegistration],
) -> SpokeResult<HostCapabilityManifest> {
    manifest.capabilities = face_capabilities(memory, knowledge, history, adoption);
    if tools
        .iter()
        .any(|tool| tool.descriptor.capability_id.as_str() == tools::DELIBERATE)
    {
        manifest
            .capabilities
            .push(CAPABILITY_SPOKE_JUDGMENT.to_string());
    }
    for tool in tools {
        manifest
            .capabilities
            .push(tool.descriptor.capability_id.to_string());
    }
    manifest.tools = tools.iter().map(|tool| tool.descriptor.clone()).collect();
    if knowledge {
        // The read carriers are extension maps, so a peer learns which ones this host serves here,
        // at hello, rather than by probing and telling an omission from a refusal.
        let key = ExtensionKey::try_from(mindcore_spoke::carrier::NAMESPACE)
            .expect("the carrier namespace matches the manifest extension pattern");
        manifest
            .extensions
            .entry(key)
            .or_default()
            .insert("features".to_owned(), mindcore_spoke::carrier::features());
    }
    if !tools.is_empty()
        && !manifest
            .namespaces
            .iter()
            .any(|namespace| namespace.as_str() == TOOLS_NAMESPACE)
    {
        manifest.namespaces.push(
            TOOLS_NAMESPACE
                .parse()
                .expect("the tool namespace matches the manifest namespace pattern"),
        );
    }
    match validate_manifest_tools(&manifest) {
        SpokeResult::Ok(()) => SpokeResult::Ok(manifest),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}
