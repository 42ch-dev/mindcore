//! The client, its Mind handles and the data they exchange with JS.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Waker};

use mindcore_runtime::minds::{CreateMind, Mind as MindRecord, MindStatus};
use mindcore_runtime::{
    AccessMode, AdoptionRoute, CallerId, KnowledgeScope, Mind, MindId, MindStore, OpenMode,
    Principal, TenantAuthorities, TenantDb, TenantRepos, activation, is_tenant_token, journal_dir,
    minds, storage_leaf, tenant_database,
};
use mindcore_runtime::{DomainLens, PolicyHook, Reasoner};
use mindcore_runtime::{
    Embedder, HumanReviewPolicy, Judge, MindProviders, PromptModule, SpiError,
    compose_absorb_prompt,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError, JsObject, PropEnum, class};
use nsh_core::prelude::background;

use crate::reasoner::{
    AbsorbAnswerInput, AbsorbPendingStep, AbsorbStep, Bridge, ConsolidateAnswerInput,
    ConsolidateStep, OpenContext, RunKind, RunOutcome, StepEvent, absorb_pending_step_of,
    absorb_step_of, consolidate_step_of,
};
#[cfg(feature = "deliberation")]
use crate::reasoner::{DeliberateAnswerInput, DeliberateStep, deliberate_step_of, run_deliberate};
use crate::reasoner::{
    cancel_run, deliver_answer, ensure_run_kind, run_absorb, run_absorb_pending, run_consolidate,
};

#[cfg(feature = "deliberation")]
use crate::deliberate::{DeliberateInput, DeliberateOutcomeView};
use crate::error::{
    MindcoreRefusal, RefusalProbe, SpokeRejectCode, disposed, handle_closed, invalid_input,
    read_only_secondary, resolve, store_refusal,
};
use crate::production::{
    DocumentImportRequest, DocumentImportResult, IngestAnswerInput, IngestRunSummary,
    IngestStatusView, IngestStep, PassageRequest, PassageView, ProductionStateView, ProfileInput,
    ProfileView, RunContributions, SourceDocumentView, SourceIdentity, SourceIdentityQuery,
    StartIngestRequest,
};
use crate::reads::{
    AssembleMindFrameInput, CandidatesListInput, CognitionView, ContextPackView, FrameVectorQuery,
    KnowledgeEntryPageView, KnowledgeEntryView, KnowledgeHistoryChainView,
    KnowledgeListPageOptions, KnowledgeRetiredPageView, MemoryCandidatesPageView,
    MemoryRecallPageView, MemoryRecordsPageView, MindFrameView, RecallContextInput, RecallInput,
    RecordsListInput, ReindexVectorsReportView, SearchHitView,
};
use crate::services::host_services;
use crate::write::{
    AbsorbPendingInput, AbsorbPendingReportView, AbsorbWriteRequest, AbsorbWriteResult,
    AdoptWriteRequest, AdoptWriteResult, CaptureWriteRequest, CaptureWriteResult,
    CognitionAppendInput, CognitionAppendResultView, ConsolidateInput, ConsolidateReportView,
    DeleteRecordWriteRequest, DeleteRecordWriteResult, DocumentWriteRequest, EnsureSubjectInput,
    GrantIssueInput, GrantIssueResult, GrantRevokeInput, GrantRevokeResult, GrantsListInput,
    GrantsListResult, KnowledgePutCarrierWriteRequest, KnowledgePutWriteRequest,
    KnowledgePutWriteResult, KnowledgeRetireWriteResult, KnowledgeRevokeWriteRequest,
    KnowledgeSupersedeWriteRequest, MindEscalationView, ReviewWriteRequest, ReviewWriteResult,
    SubjectInfo, UpdateRecordWriteRequest, UpdateRecordWriteResult, WriteLintInput,
    WriteLintReportView, WriteReceipt, WriteReceiptQuery,
};

/// How the opened client settles validated memory candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum SettlementPolicyKind {
    /// Settle every validated candidate autonomously (`BoundedAutoPolicy`, the default).
    #[prop(rename = "bounded_auto")]
    BoundedAuto,
    /// Hold every settlement for human review (`HumanReviewPolicy`).
    #[prop(rename = "human_review")]
    HumanReview,
}

/// The cognitive task a Layer 3 prompt extension applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum CognitiveTaskKind {
    /// Salience classification and decision proposal for captured candidates.
    #[prop(rename = "absorb")]
    Absorb,
    /// Cross-layer consolidation from Memory records into Knowledge and Cognition.
    #[prop(rename = "consolidate")]
    Consolidate,
    /// Verdict synthesis over supplied evidence toward a cognition record.
    #[prop(rename = "deliberate")]
    Deliberate,
    /// Reordering an authorized candidate set for recall.
    #[prop(rename = "rerank")]
    Rerank,
    /// Selecting which authorized memory items the main model is shown for the current turn.
    #[prop(rename = "route")]
    Route,
    /// Extracting anchored claims from one admitted source chunk.
    #[prop(rename = "ingest_extract")]
    IngestExtract,
    /// Deciding each extracted claim of one chunk.
    #[prop(rename = "ingest_review")]
    IngestReview,
}

impl CognitiveTaskKind {
    /// The runtime task kind this wire value names.
    fn into_runtime(self) -> mindcore_runtime::CognitiveTaskKind {
        match self {
            Self::Absorb => mindcore_runtime::CognitiveTaskKind::Absorb,
            Self::Consolidate => mindcore_runtime::CognitiveTaskKind::Consolidate,
            Self::Deliberate => mindcore_runtime::CognitiveTaskKind::Deliberate,
            Self::Rerank => mindcore_runtime::CognitiveTaskKind::Rerank,
            Self::Route => mindcore_runtime::CognitiveTaskKind::Route,
            Self::IngestExtract => mindcore_runtime::CognitiveTaskKind::IngestExtract,
            Self::IngestReview => mindcore_runtime::CognitiveTaskKind::IngestReview,
        }
    }
}

/// One Layer 3 prompt extension attached to every handle the client opens.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct PromptExtensionInput {
    /// Stable module identifier; built-ins reserve the `mindcore.` prefix.
    pub id: String,
    /// Short human-readable heading for the module.
    pub title: String,
    /// Declarative guidance text for the module.
    pub content: String,
    /// Optional task-kind filter; absent applies to every cognitive task kind.
    pub task_kinds: Option<Vec<CognitiveTaskKind>>,
}

impl PromptExtensionInput {
    /// The runtime prompt module this input names.
    fn into_extension(self) -> PromptModule {
        PromptModule {
            id: self.id,
            title: self.title,
            content: self.content,
            task_kinds: self.task_kinds.map(|kinds| {
                kinds
                    .into_iter()
                    .map(CognitiveTaskKind::into_runtime)
                    .collect()
            }),
        }
    }
}

/// How the host opens an owning client: one authority root, one tenant and the
/// caller identity every call of that client runs under.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct OpenClientOptions {
    /// The host-owned authority root directory.
    pub authority_root: String,
    /// The non-empty tenant token, resolved under `<authorityRoot>/tenants/<tenant>/`.
    pub tenant: String,
    /// The non-empty authenticated caller identity, fixed for the client's lifetime.
    pub principal_id: String,
    /// The host-owned durable journal root the staged writes need; the module never creates it.
    pub journal_dir: Option<String>,
    /// The host's own shared adoption source. Present, every handle the client opens adopts from
    /// it; absent, `adopt` keeps its fixed `NOT_AUTHORIZED`. The module never invents a source and
    /// no adoption request selects one.
    pub adoption_route: Option<AdoptionRouteOptions>,
    /// How to open the tenant authority: `"read_write"` (default when omitted), `"read_only"`, or
    /// `"auto"`.
    pub mode: Option<OpenModeKind>,
    /// How validated memory candidates settle: `"bounded_auto"` (default) or `"human_review"`.
    pub settlement_policy: Option<SettlementPolicyKind>,
    /// Layer 3 prompt extensions validated and appended after built-in methodology modules.
    pub prompt_extensions: Option<Vec<PromptExtensionInput>>,
}

/// Requested tenant-authority open mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum OpenModeKind {
    /// Require exclusive read-write ownership.
    #[prop(rename = "read_write")]
    ReadWrite,
    /// Open strictly read-only without creating files or taking the writer lock.
    #[prop(rename = "read_only")]
    ReadOnly,
    /// Open read-write when uncontended; fall back to `shared_sqlite` when another process owns
    /// exclusive writes (or `read_only` when the authority cannot be opened read-write).
    #[prop(rename = "auto")]
    Auto,
}

/// Effective access mode of an open client.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum AccessModeKind {
    /// The client owns the writer lock and accepts all writes.
    #[prop(rename = "read_write")]
    ReadWrite,
    /// The client shares SQLite for single-transaction atomic writes (`capture`, `ensureSubject`,
    /// `issueGrant`, `revokeGrant`, and `review`, `updateRecord`, `deleteRecord` and
    /// `absorbPending` when `journalDir` is omitted) while bare-Git, journal-attached
    /// `review`/`updateRecord`/`deleteRecord`/`absorbPending`, 2-phase projection,
    /// `supersedeKnowledge`, `revokeKnowledge`, and multi-step `ingest` writes refuse with
    /// `READ_ONLY_SECONDARY`.
    #[prop(rename = "shared_sqlite")]
    SharedSqlite,
    /// The client is a read-only secondary and refuses writes with `READ_ONLY_SECONDARY`.
    #[prop(rename = "read_only")]
    ReadOnly,
}

/// The host's one shared adoption source: the id its copies carry on the wire and the collection
/// they are read from.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct AdoptionRouteOptions {
    /// The host-owned source scope id, recorded in every adopted copy's anchor.
    pub scope_id: String,
    /// The collection the shared entries live in; never a registered Mind's own collection.
    pub source_collection: String,
}

impl AdoptionRouteOptions {
    /// The route every handle of the client binds, once its inputs are the host's valid ones.
    fn into_route(self) -> Result<AdoptionRoute, JsError> {
        validate_text(
            &self.scope_id,
            "ADOPTION_ROUTE_INVALID",
            "the adoption source scope id",
        )?;
        validate_text(
            &self.source_collection,
            "ADOPTION_ROUTE_INVALID",
            "the adoption source collection",
        )?;
        Ok(AdoptionRoute {
            scope_id: self.scope_id,
            source: KnowledgeScope::new(self.source_collection),
        })
    }
}

/// How the host asks for one new Mind.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct CreateMindOptions {
    /// The Mind id to use; absent mints a fresh one.
    pub mind_id: Option<String>,
    /// The display label to give it.
    pub display_name: Option<String>,
}

/// The lifecycle status of one Mind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum MindStatusKind {
    /// The Mind accepts writes.
    Active,
    /// The Mind refuses writes.
    Frozen,
}

/// One Mind as the authority holds it.
#[derive(Debug, Clone, JsObject)]
pub struct MindInfo {
    /// The Mind id.
    pub id: String,
    /// The display label the host gave it, when it has one.
    pub display_name: Option<String>,
    /// Its lifecycle status.
    pub status: MindStatusKind,
    /// The Knowledge collection that holds its carrier entry.
    pub knowledge_collection: String,
    /// The Knowledge entry that carries its cognition.
    pub carrier_entry_id: String,
    /// The RFC 3339 timestamp the authority created it at.
    pub created_at: String,
    /// The Mind's production summary, as the principal this answer was read for reads it: the
    /// client's caller for `created`/`listed`/`read`, the handle's own principal for an opened
    /// handle.
    pub production: ProductionStateView,
}

impl MindInfo {
    /// The boundary shape of one registry row and the production summary read for it.
    fn of(record: MindRecord, production: ProductionStateView) -> Self {
        Self {
            id: record.id.as_str().to_owned(),
            display_name: record.display_name,
            status: match record.status {
                MindStatus::Active => MindStatusKind::Active,
                MindStatus::Frozen => MindStatusKind::Frozen,
            },
            knowledge_collection: record.knowledge.collection,
            carrier_entry_id: record.carrier_entry_id,
            created_at: record.created_at,
            production,
        }
    }
}

/// What one open client owns: the authority database, its tenant's connection and the caches every
/// handle shares.
///
/// `close` awaits both connections' workers before it drops this value, so the file claim is
/// released and the SQLite workers are gone by the time the caches drop.
struct ClientState {
    store: Arc<MindStore>,
    /// The tenant's own connection: `close` stops its worker beside the store's.
    tenant: Arc<TenantDb>,
    repos: Arc<TenantRepos>,
    principal: Principal,
    caller: CallerId,
    journal: Option<PathBuf>,
    /// The host's configured adoption source, bound to every handle this client opens.
    adoption: Option<AdoptionRoute>,
    /// `true` once SQLite is `ReadWrite`, the writable `GitDocumentStore` is open, AND
    /// `activation::activate` has succeeded for this client.
    writer_ready: Arc<AtomicBool>,
    /// Every open handle's active-run slot; client close/drop cancels each live one.
    active_runs: ActiveSlots,
}

/// One handle's active bridged reasoner run slot.
type ActiveSlot = Arc<Mutex<Option<ActiveRun>>>;

/// The weak registry of a client's open handles' active-run slots.
type ActiveSlots = Arc<Mutex<Vec<Weak<Mutex<Option<ActiveRun>>>>>>;

/// An owning client: one authority database, one tenant and one fixed
/// authenticated principal, shared by every Mind handle it opens.
#[class]
pub struct MindcoreClient {
    principal_id: String,
    tenant: String,
    closed: Arc<AtomicBool>,
    /// Cleared by `close` only after both workers acknowledged; a failed close keeps it, so a
    /// retry can await the release that never arrived.
    state: Option<Arc<ClientState>>,
    /// The providers every handle this client opens from now on deliberates with.
    providers: MindProviders,
}

impl std::fmt::Debug for MindcoreClient {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MindcoreClient")
            .field("tenant", &self.tenant)
            .field("principal_id", &self.principal_id)
            .field("closed", &self.closed.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

impl Drop for MindcoreClient {
    fn drop(&mut self) {
        // A disposed client closes its handles: they read this flag, never the client's value.
        self.closed.store(true, Ordering::SeqCst);
        // A dispose may be the host's whole teardown, and a `MindHandle` it opened keeps a
        // connection clone alive, so the release is requested here instead of waiting for the
        // client's value to be the last holder. The engine thread never waits for the workers:
        // they exit and free the file claim on their own, and a host that needs the claim gone
        // before it returns awaits `close`.
        if let Some(state) = self.state.take() {
            cancel_registered(&state.active_runs);
            request_close(state.tenant.connection.close());
            request_close(state.store.connection().close());
        }
    }
}

/// Requests one connection's shutdown from a synchronous context.
///
/// The close future records the request on its first poll and then waits for the worker's
/// acknowledgement; dropping it there strands neither the worker nor the file claim, so a
/// `dispose` asks for the release without waiting for it.
fn request_close(close: impl Future) {
    let mut close = std::pin::pin!(close);
    let _ = close.as_mut().poll(&mut Context::from_waker(Waker::noop()));
}

#[class]
impl MindcoreClient {
    /// Opens one owning client over `options`.
    ///
    /// The options are validated before any file is touched. In the default `read_write` mode,
    /// opening creates `<authorityRoot>/tenants/<tenant>/` and the authority database below the
    /// host-owned root and never creates the journal root. In `read_only` mode, opening runs strict
    /// zero-write containment without creating missing directories or files. In `auto` mode,
    /// pre-open containment checks write nothing, and `TenantAuthorities::open_with_mode` adopts
    /// existing directories unchanged while creating missing `<authorityRoot>/tenants/<tenant>/`
    /// directories and the authority database when uncontended; if another writer holds the
    /// companion lock, it falls back to `shared_sqlite` without creating or migrating. One client
    /// owns one physical authority database per process: a second exclusive `read_write` open
    /// against the same database is refused.
    pub async fn open(options: OpenClientOptions) -> Result<MindcoreClient, JsError> {
        let OpenClientOptions {
            authority_root,
            tenant,
            principal_id,
            journal_dir: journal,
            adoption_route,
            mode,
            settlement_policy,
            prompt_extensions,
        } = options;
        validate_text(
            &authority_root,
            "AUTHORITY_ROOT_INVALID",
            "the authority root",
        )?;
        validate_tenant(&tenant)?;
        validate_text(
            &principal_id,
            "PRINCIPAL_ID_INVALID",
            "the authenticated principal id",
        )?;
        let journal = match journal {
            Some(directory) => {
                validate_text(&directory, "JOURNAL_DIR_INVALID", "the journal directory")?;
                Some(PathBuf::from(directory))
            }
            None => None,
        };
        let adoption = adoption_route
            .map(AdoptionRouteOptions::into_route)
            .transpose()?;
        let open_mode = open_mode_of(mode);
        let principal = host_principal(&principal_id, &tenant)?;
        let caller = CallerId::new(principal_id.clone());
        // Validate every host option before any filesystem access. Layer 3 prompt extensions get
        // the SPI validator's checks at open, so an invalid set never materializes the authority.
        let mut providers = MindProviders::default();
        if matches!(settlement_policy, Some(SettlementPolicyKind::HumanReview)) {
            providers.policy_hook = Some(Arc::new(HumanReviewPolicy));
        }
        if let Some(extensions) = prompt_extensions {
            let extensions: Vec<PromptModule> = extensions
                .into_iter()
                .map(PromptExtensionInput::into_extension)
                .collect();
            if let Err(error) = compose_absorb_prompt(None, &extensions) {
                return Err(match error {
                    SpiError::InvalidInput(message) => {
                        invalid_input("PROMPT_EXTENSION_INVALID", message)
                    }
                    other => invalid_input("PROMPT_EXTENSION_INVALID", other.to_string()),
                });
            }
            providers = providers.with_prompt_extensions(extensions);
        }

        // One composition for the repository cache and the store: a handle opened over them must
        // name the same authority or the runtime refuses it.
        let services = host_services();
        // Validate containment before any open, lock, checkpoint or migration. For `read_only`
        // and `auto`, use the zero-write check so a missing root or tenant is never materialized
        // ahead of `TenantAuthorities::open_with_mode`.
        match open_mode {
            OpenMode::ReadWrite => {
                let _database = resolve(tenant_database(Path::new(&authority_root), &tenant))?;
            }
            OpenMode::ReadOnly | OpenMode::Auto => {
                validate_read_only_containment(Path::new(&authority_root), &tenant)?;
            }
        }
        // Open the tenant authority once and share its connection with `MindStore`: one handle,
        // one owner claim, and at most one writer lock per physical authority database.
        let authorities = resolve(
            TenantAuthorities::open_with_mode(PathBuf::from(&authority_root), open_mode).await,
        )?;
        let tenant_db = resolve(authorities.for_tenant(&tenant).await)?;
        let store = MindStore::from_tenant(&tenant_db, services.clone());
        let writer_ready = Arc::new(AtomicBool::new(false));
        let repos = Arc::new(
            TenantRepos::new(Arc::new(authorities))
                .with_host_services(services)
                .with_writer_ready(Arc::clone(&writer_ready)),
        );
        let refused = async {
            if tenant_db.access_mode() != AccessMode::ReadWrite {
                resolve(repos.for_tenant_read_only(&tenant).await)?;
            } else {
                resolve(repos.for_tenant(&tenant).await)?;
                resolve(activation::activate(&tenant_db.connection).await)?;
                writer_ready.store(true, Ordering::SeqCst);
            }
            Ok::<(), JsError>(())
        }
        .await;
        if let Err(error) = refused {
            let _ = tenant_db.connection.close().await;
            return Err(error);
        }

        Ok(Self {
            principal_id,
            tenant,
            closed: Arc::new(AtomicBool::new(false)),
            state: Some(Arc::new(ClientState {
                store: Arc::new(store),
                tenant: tenant_db,
                repos,
                principal,
                caller,
                journal,
                adoption,
                writer_ready,
                active_runs: Arc::new(Mutex::new(Vec::new())),
            })),
            providers,
        })
    }

    /// Reads a structured refusal out of a thrown value.
    ///
    /// Answers `null` for any throw that is not a Mindcore refusal.
    pub fn parse_refusal(error: RefusalProbe) -> Option<MindcoreRefusal> {
        let object = error.0.as_object()?;
        let code = SpokeRejectCode::from_wire(object.get("code")?.as_str()?)?;
        let message = object
            .get("message")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        Some(MindcoreRefusal {
            code,
            message,
            details: object.get("details").cloned(),
        })
    }

    /// The authenticated principal every call of this client runs under.
    #[getter]
    pub fn principal_id(&self) -> String {
        self.principal_id.clone()
    }

    /// The tenant this client's authority root resolves minds under.
    #[getter]
    pub fn tenant(&self) -> String {
        self.tenant.clone()
    }

    /// Whether this client is closed or disposed: every call on it and on the handles it opened
    /// refuses once this is `true`, including while a `close` is still awaiting the workers.
    #[getter]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// The effective access mode this client currently serves under: `"read_write"`,
    /// `"shared_sqlite"`, or `"read_only"`.
    pub fn access_mode(&self) -> Result<AccessModeKind, JsError> {
        if self.is_closed() {
            return Err(handle_closed("the mindcore client"));
        }
        let Some(state) = &self.state else {
            return Err(handle_closed("the mindcore client"));
        };
        Ok(effective_access_mode_kind(
            state.tenant.access_mode(),
            state.writer_ready.load(Ordering::SeqCst),
        ))
    }

    /// Attempts to promote a `"read_only"` or `"shared_sqlite"` secondary client to
    /// `"read_write"` in place.
    ///
    /// Resolves `"read_write"` when already writable or after promoting SQLite, the tenant
    /// document store, and activation state. Rejects with `STORE_WRITER_LOCKED`
    /// (`retry_class: "retryable"`) if another process still holds the writer lock, leaving this
    /// client usable in its prior mode (`"read_only"` or `"shared_sqlite"`).
    pub async fn try_promote_writer(this: Instance<Self>) -> Result<AccessModeKind, JsError> {
        let (state, _) = Self::live(&this)?;
        if state.writer_ready.load(Ordering::SeqCst)
            && state.tenant.access_mode() == AccessMode::ReadWrite
        {
            return Ok(AccessModeKind::ReadWrite);
        }
        let tenant = this.with(|client| client.tenant.clone());
        let mode = resolve(state.repos.try_promote_writer(&tenant).await)?;
        if mode == AccessMode::ReadWrite {
            resolve(activation::activate(&state.tenant.connection).await)?;
            state.writer_ready.store(true, Ordering::SeqCst);
        }
        Ok(effective_access_mode_kind(
            mode,
            state.writer_ready.load(Ordering::SeqCst),
        ))
    }

    /// Creates one Mind under this client's tenant.
    pub async fn create_mind(
        this: Instance<Self>,
        options: Option<CreateMindOptions>,
    ) -> Result<MindInfo, JsError> {
        let (state, _) = Self::live(&this)?;
        ensure_store_writable(&state.store, &state.writer_ready)?;
        let options = options.unwrap_or(CreateMindOptions {
            mind_id: None,
            display_name: None,
        });
        let mind_id = match options.mind_id {
            Some(id) => {
                validate_text(&id, "MIND_ID_INVALID", "the Mind id")?;
                Some(MindId::new(id))
            }
            None => None,
        };
        let request = CreateMind {
            mind_id,
            display_name: options.display_name,
            owner: state.caller.clone(),
        };
        let record = resolve(minds::create(&state.store, &request).await)?;
        // The one shortcut: a Mind this call just created has no definition, material or run by
        // construction, so its true summary needs no authority read.
        Ok(MindInfo::of(record, ProductionStateView::brand_new()))
    }

    /// Lists the Minds this client's principal may see.
    ///
    /// Each row's production summary is read through one authenticated handle opened for that
    /// read and dropped at once, one Mind at a time: no persistent handle is created per row and
    /// a permission error is never rendered as an empty or blank state.
    pub async fn list_minds(this: Instance<Self>) -> Result<Vec<MindInfo>, JsError> {
        let (state, _) = Self::live(&this)?;
        let records = resolve(minds::list(&state.store, &state.caller).await)?;
        let mut infos = Vec::with_capacity(records.len());
        for record in records {
            let mind_id = record.id.as_str().to_owned();
            let production = Self::production_of(&state, &mind_id).await?;
            infos.push(MindInfo::of(record, production));
        }
        Ok(infos)
    }

    /// Reads one Mind's current info.
    pub async fn get_mind(this: Instance<Self>, mind_id: String) -> Result<MindInfo, JsError> {
        let (state, _) = Self::live(&this)?;
        validate_text(&mind_id, "MIND_ID_INVALID", "the Mind id")?;
        let record =
            resolve(minds::get(&state.store, &state.caller, &MindId::new(mind_id.clone())).await)?;
        let production = Self::production_of(&state, &mind_id).await?;
        Ok(MindInfo::of(record, production))
    }

    /// One Mind's production summary for a client-level info answer.
    ///
    /// The authenticated handle is opened for this one read and dropped before the answer, so a
    /// listing creates no persistent handle and caches nothing. A caller without the supplemental
    /// read grant answers the summary's `unavailable`, never zero or blank.
    async fn production_of(
        state: &ClientState,
        mind_id: &str,
    ) -> Result<ProductionStateView, JsError> {
        let mind = resolve(
            Mind::open_authenticated(&state.store, state.principal.clone(), mind_id, &state.repos)
                .await,
        )?;
        crate::production::production_state(&state.store, &state.caller, mind_id, &mind).await
    }

    /// Opens an independent handle on `mind_id`.
    pub async fn open_mind(this: Instance<Self>, mind_id: String) -> Result<MindHandle, JsError> {
        let (state, closed) = Self::live(&this)?;
        validate_text(&mind_id, "MIND_ID_INVALID", "the Mind id")?;
        let id = MindId::new(mind_id.clone());
        let record = resolve(minds::get(&state.store, &state.caller, &id).await)?;
        let mut mind = resolve(
            Mind::open_authenticated(
                &state.store,
                state.principal.clone(),
                &mind_id,
                &state.repos,
            )
            .await,
        )?;
        if let Some(journal) = &state.journal {
            mind = mind.with_journal_publisher(journal_dir(journal.clone()));
        }
        if let Some(route) = &state.adoption {
            mind = mind.with_adoption_route(route.clone());
        }
        mind = mind.with_providers(this.with(|client| client.providers.clone()));
        let production =
            crate::production::production_state(&state.store, &state.caller, &mind_id, &mind)
                .await?;
        Ok(MindHandle::of(
            MindInfo::of(record, production),
            mind,
            state.caller.as_str().to_owned(),
            Arc::clone(&state.store),
            OpenContext {
                repos: Arc::clone(&state.repos),
                principal: state.principal.clone(),
                providers: this.with(|client| client.providers.clone()),
                journal: state.journal.clone(),
                adoption: state.adoption.clone(),
            },
            Arc::clone(&state.writer_ready),
            state.journal.is_some(),
            closed,
            Arc::clone(&state.active_runs),
        ))
    }

    /// Saves one Mind's definition once, under this client's principal and its live `admin`.
    ///
    /// The module enforces the definition's own bounds before any byte is stored. The same
    /// content replays the stored definition and its original `savedAt`; other content refuses
    /// `IDEMPOTENCY_CONFLICT` and rewrites nothing.
    pub async fn save_profile(
        this: Instance<Self>,
        mind_id: String,
        input: ProfileInput,
    ) -> Result<ProfileView, JsError> {
        let (state, _) = Self::live(&this)?;
        ensure_store_writable(&state.store, &state.writer_ready)?;
        crate::production::save_profile(&state.store, &state.caller, mind_id, input).await
    }

    /// Opens an independent handle on `mind_id` for another principal, over this client's own
    /// store and repositories.
    ///
    /// The cell principal is fixed for the returned handle's lifetime and this client's principal
    /// never changes. The open is the registry's own live read: a principal with no live grant in
    /// the Mind's space answers `NOT_FOUND`, exactly as a Mind it cannot see does. No second store
    /// is opened and no grant is cached, so a revocation after this call refuses the next read or
    /// write on the handle. The handle's production summary is read as that cell principal: a cell
    /// without the supplemental read grant still opens and answers `unavailable` with no count and
    /// no run, and never the owning client's summary.
    pub async fn open_mind_as(
        this: Instance<Self>,
        mind_id: String,
        principal_id: String,
    ) -> Result<MindHandle, JsError> {
        let (state, closed) = Self::live(&this)?;
        validate_text(&mind_id, "MIND_ID_INVALID", "the Mind id")?;
        validate_text(
            &principal_id,
            "PRINCIPAL_ID_INVALID",
            "the cell principal id",
        )?;
        let tenant = this.with(|client| client.tenant.clone());
        let cell_principal = principal_id.clone();
        let id = MindId::new(mind_id.clone());
        let caller = CallerId::new(principal_id.clone());
        // The registry read is the open's live-grant check: no live grant means no visible Mind.
        let record = resolve(minds::get(&state.store, &caller, &id).await)?;
        let mut mind = resolve(
            Mind::open_authenticated(
                &state.store,
                host_principal(&principal_id, &tenant)?,
                &mind_id,
                &state.repos,
            )
            .await,
        )?;
        if let Some(journal) = &state.journal {
            mind = mind.with_journal_publisher(journal_dir(journal.clone()));
        }
        if let Some(route) = &state.adoption {
            mind = mind.with_adoption_route(route.clone());
        }
        mind = mind.with_providers(this.with(|client| client.providers.clone()));
        // The cell's own operations and its summary are both read as the cell principal, so a
        // capture-only cell never loses the open and never sees the owning client's count or run.
        let production =
            crate::production::production_state(&state.store, &caller, &mind_id, &mind).await?;
        Ok(MindHandle::of(
            MindInfo::of(record, production),
            mind,
            principal_id,
            Arc::clone(&state.store),
            OpenContext {
                repos: Arc::clone(&state.repos),
                principal: host_principal(&cell_principal, &tenant)?,
                providers: this.with(|client| client.providers.clone()),
                journal: state.journal.clone(),
                adoption: state.adoption.clone(),
            },
            Arc::clone(&state.writer_ready),
            state.journal.is_some(),
            closed,
            Arc::clone(&state.active_runs),
        ))
    }

    /// Closes this client and the handles it opened.
    ///
    /// Idempotent and concurrent-safe: every caller awaits the same worker exits, so any resolved
    /// `close` means the file claim is gone and a cold reopen of the same authority database in
    /// this process succeeds. A disposed client requests that same release without waiting for it,
    /// so a host that must reopen from the next statement awaits this instead.
    pub async fn close(this: Instance<Self>) -> Result<(), JsError> {
        if this.is_disposed() {
            return Err(disposed("MindcoreClient"));
        }
        let Some(state) = Self::mark_closed(&this) else {
            return Ok(());
        };
        // Both handles are clone-safe and idempotent, so a caller arriving while the first still
        // waits for the worker is served that same acknowledgement instead of a premature answer.
        let tenant = state.tenant.connection.close().await;
        let store = state.store.connection().close().await;
        // The workers exited: the caches may drop now without stranding a connection. A failed
        // close keeps the state, so a retry awaits the release it never saw instead of answering
        // success over a live worker and a held claim. A client disposed during the wait already
        // dropped the state with its value, and a disposed instance refuses every borrow, so only
        // a live one releases here.
        let released = tenant.and(store);
        if released.is_ok() && !this.is_disposed() {
            this.with_mut(|client| client.state = None);
        }
        released.map_err(|error| store_refusal("STORE_CLOSE_FAILED", error))
    }

    /// Marks this client closed and cancels every live handle's active bridge run, returning its
    /// state so `close` can await the workers.
    fn mark_closed(this: &Instance<Self>) -> Option<Arc<ClientState>> {
        let state = this.with_mut(|client| {
            client.closed.store(true, Ordering::SeqCst);
            client.state.clone()
        });
        if let Some(state) = &state {
            cancel_registered(&state.active_runs);
        }
        state
    }

    /// The live authority of `this`, refusing a disposed or closed client without borrowing one.
    fn live(this: &Instance<Self>) -> Result<(Arc<ClientState>, Arc<AtomicBool>), JsError> {
        if this.is_disposed() {
            return Err(disposed("MindcoreClient"));
        }
        let (closed, state, flag) = this.with(|client| {
            (
                client.closed.load(Ordering::SeqCst),
                client.state.clone(),
                Arc::clone(&client.closed),
            )
        });
        match state {
            Some(state) if !closed => Ok((state, flag)),
            _ => Err(handle_closed("the mindcore client")),
        }
    }
}

impl MindcoreClient {
    /// Installs the Rust embedder that handles opened from now on rank Memory pages with.
    ///
    /// Handles already open keep the providers snapshot they were opened with; `None` leaves a
    /// capability absent and never invents one.
    pub fn set_embedder(&mut self, embedder: Option<Arc<dyn Embedder>>) {
        self.providers.embedder = embedder;
    }

    /// Installs the Rust System One judge that handles opened from now on evaluate write-workflow
    /// judgment legs with.
    ///
    /// Handles already open keep the providers snapshot they were opened with; `None` leaves a
    /// capability absent and never invents one.
    pub fn set_judge(&mut self, judge: Option<Arc<dyn Judge>>) {
        self.providers.judge = judge;
    }
}

impl MindcoreClient {
    /// Installs the Rust providers that handles opened from now on reason and decide with.
    ///
    /// Handles already open keep the providers snapshot they were opened with; `None` leaves a
    /// capability absent and never invents one. An embedder installed by `set_embedder` and a
    /// judge installed by `set_judge` stay installed.
    pub fn set_providers(
        &mut self,
        reasoner: Option<Arc<dyn Reasoner>>,
        policy: Option<Arc<dyn PolicyHook>>,
        lens: Option<Arc<dyn DomainLens>>,
    ) {
        self.providers.reasoner = reasoner;
        self.providers.policy_hook = policy;
        self.providers.lens = lens;
    }
}

/// The context one `step` call needs before spawning its bridged run.
struct BridgeRun {
    principal_id: String,
    mind_id: String,
    store: Arc<MindStore>,
    context: OpenContext,
    active: ActiveSlot,
    bridge: Arc<Bridge>,
}

/// The one active bridged reasoner run of one handle.
struct ActiveRun {
    /// The run's bridge state.
    bridge: Arc<Bridge>,
    /// Aborts the run's background task when the handle closes, drops or reuses the slot.
    abort: Option<Box<dyn FnOnce() + Send>>,
}

/// One Mind's handle: bound to one Mind and one fixed authenticated principal,
/// and independent of every sibling handle over the same client.
#[class]
pub struct MindHandle {
    info: MindInfo,
    principal_id: String,
    /// The live handle every read runs on; `close` drops it while sibling handles keep theirs.
    mind: Option<Arc<Mind>>,
    /// The client's authority, so a profile read re-admits this handle's own principal.
    store: Arc<MindStore>,
    /// The open context a bridged run re-opens a fresh `Mind` with.
    open: OpenContext,
    /// Shared with the owning client: `true` only once SQLite is `ReadWrite`, the writable
    /// `GitDocumentStore` is open, AND `activation::activate` has succeeded.
    writer_ready: Arc<AtomicBool>,
    /// Whether this handle was opened with a client `journal_dir` publisher attached.
    has_journal: bool,
    /// The owning client's flag: closing the client closes every handle it opened.
    client_closed: Arc<AtomicBool>,
    /// The one active bridged reasoner run, if one is waiting for steps or an answer.
    active: ActiveSlot,
    closed: bool,
}

impl std::fmt::Debug for MindHandle {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MindHandle")
            .field("mind_id", &self.info.id)
            .field("principal_id", &self.principal_id)
            .field("closed", &self.is_closed())
            .finish_non_exhaustive()
    }
}

#[class]
impl MindHandle {
    /// The Mind this handle is bound to.
    #[getter]
    pub fn mind_id(&self) -> String {
        self.info.id.clone()
    }

    /// The authenticated principal every call of this handle runs under.
    #[getter]
    pub fn principal_id(&self) -> String {
        self.principal_id.clone()
    }

    /// The Knowledge entry that carries this Mind's cognition.
    #[getter]
    pub fn carrier_entry_id(&self) -> String {
        self.info.carrier_entry_id.clone()
    }

    /// Whether this handle was closed or its client was.
    #[getter]
    pub fn is_closed(&self) -> bool {
        self.closed || self.client_closed.load(Ordering::SeqCst)
    }

    /// This Mind's info as `openMind` read it: a snapshot of the row, not a live read.
    ///
    /// `client.getMind(mindId)` is the current row.
    pub fn info(&self) -> Result<MindInfo, JsError> {
        self.check()?;
        Ok(self.info.clone())
    }

    /// This Mind's saved definition, or `null` while its setup is unfinished.
    ///
    /// The read re-admits this handle's own principal through the registry's live-grant
    /// visibility rule; no definition is answered without it.
    pub async fn profile(this: Instance<Self>) -> Result<Option<ProfileView>, JsError> {
        let (_, principal_id, mind_id) = Self::writer(&this)?;
        let store = this.with(|handle| Arc::clone(&handle.store));
        crate::production::profile(&store, &principal_id, &mind_id).await
    }

    /// The content identity and the two dispositions of one source batch, in declared order.
    ///
    /// `present` is true only while this Mind holds a live document for the content, and
    /// `analyzed` only when a finished perspective run settled every chunk of that pinned
    /// document; neither is inferred from the other. A batch over 2,000 documents, or one whose
    /// path carries a control character, a `..` segment, an absolute root or more than 1,024
    /// bytes, is refused `INVALID_INPUT` before any byte is read.
    pub async fn source_identities(
        this: Instance<Self>,
        input: SourceIdentityQuery,
    ) -> Result<Vec<SourceIdentity>, JsError> {
        let mind = Self::live(&this)?;
        crate::production::source_identities(&mind, input).await
    }

    /// Imports one path-carrying source batch through the document gate under `batchId`.
    ///
    /// The library derives each document's id and digest from its exact bytes, so equal bytes are
    /// one document. `receipt.replayed` is the gate's own verdict: true exactly when a retained
    /// receipt already stood for this key and was answered instead of published. Each committed
    /// document's `path` is read back from its durable metadata, never echoed from the request; a
    /// changed path or bytes under the same `batchId` refuses `IDEMPOTENCY_CONFLICT`.
    pub async fn import_documents(
        this: Instance<Self>,
        input: DocumentImportRequest,
    ) -> Result<DocumentImportResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::production::import_documents(&mind, &principal_id, &mind_id, input).await
    }

    /// Reads one pinned source version, or the current authorized head when `version` is null.
    ///
    /// The head is resolved under the same admission and disclosure a named version takes, never
    /// remembered or guessed; a missing or tombstoned document answers `NOT_FOUND` without
    /// disclosing a version, path or byte.
    pub async fn read_source(
        this: Instance<Self>,
        entry_id: String,
        version: Option<u64>,
    ) -> Result<SourceDocumentView, JsError> {
        let mind = Self::live(&this)?;
        crate::production::read_source(&mind, entry_id, version).await
    }

    /// Cuts one passage from the exact bytes of the pinned version `input.version`.
    ///
    /// The span is UTF-8 byte offsets into those bytes; an end past them, an empty or inverted
    /// span, or an offset inside a character is refused `INVALID_INPUT`.
    pub async fn source_passage(
        this: Instance<Self>,
        input: PassageRequest,
    ) -> Result<PassageView, JsError> {
        let mind = Self::live(&this)?;
        crate::production::source_passage(&mind, input).await
    }

    /// The next role call one run needs, or its finished status.
    ///
    /// The journal is the only recovery authority: a check-pointed reply is revalidated and never
    /// asked again, so a reopened handle continues exactly where the last answer stopped.
    pub async fn ingest_step(this: Instance<Self>, run_id: String) -> Result<IngestStep, JsError> {
        let mind = Self::writable_live(&this)?;
        crate::production::ingest_step(&mind, run_id).await
    }

    /// Checkpoints one role answer and answers the next step.
    ///
    /// The answer must name the call the run is waiting for: the same call id with the same reply
    /// replays, another reply refuses `IDEMPOTENCY_CONFLICT`, and a `failed` reply writes no
    /// checkpoint so the next step asks again.
    pub async fn ingest_answer(
        this: Instance<Self>,
        input: IngestAnswerInput,
    ) -> Result<IngestStep, JsError> {
        let mind = Self::writable_live(&this)?;
        crate::production::ingest_answer(&mind, input).await
    }

    /// One production run's current progress, documents and counts.
    ///
    /// Another requester's run id answers the same `NOT_FOUND` a never-seen id answers.
    pub async fn ingest_status(
        this: Instance<Self>,
        run_id: String,
    ) -> Result<IngestStatusView, JsError> {
        let mind = Self::live(&this)?;
        crate::production::ingest_status(&mind, run_id).await
    }

    /// This caller's runs on this Mind, newest first with the unfinished run leading.
    pub async fn list_ingest_runs(this: Instance<Self>) -> Result<Vec<IngestRunSummary>, JsError> {
        let mind = Self::live(&this)?;
        crate::production::list_ingest_runs(&mind).await
    }

    /// One run's settled artifacts and the carrier positions of the judgments it wrote.
    pub async fn run_contributions(
        this: Instance<Self>,
        run_id: String,
    ) -> Result<RunContributions, JsError> {
        let mind = Self::live(&this)?;
        crate::production::run_contributions(&mind, run_id).await
    }

    /// Starts one production run and answers its actual next step.
    ///
    /// The request names exactly one of a fresh import's public identity or an ordered selection
    /// of admitted sources. The authority resolves the import identity against its own committed
    /// receipt and pins every selected source through this caller's admission, so an altered,
    /// foreign, reordered or missing identity refuses before the journal. Repeating the same start
    /// answers the journaled run, and the next step is read from the journal, never from the
    /// start's status. `PROFILE_ABSENT` and `RUN_IN_PROGRESS` are the authority's own
    /// `INVALID_INPUT` reasons, and a source note over 500 characters is refused here first.
    pub async fn start_ingest(
        this: Instance<Self>,
        input: StartIngestRequest,
    ) -> Result<IngestStep, JsError> {
        let mind = Self::writable_live(&this)?;
        crate::production::start_ingest(&mind, input).await
    }

    /// Reads one entry of this Mind's Knowledge collection.
    ///
    /// `revision` names a stored revision to read; absent reads the current one. Admission and
    /// the refusals are the authority's.
    pub async fn knowledge_get(
        this: Instance<Self>,
        entry_id: String,
        revision: Option<u64>,
    ) -> Result<KnowledgeEntryView, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::knowledge_get(&mind, entry_id, revision).await
    }

    /// Reads one bounded page of this Mind's Knowledge collection.
    ///
    /// The page enumerates the same admitted rows the bounded list does, `limit` at a time: `limit`
    /// is `1` to `512` and the cursor is the opaque `nextCursor` of the previous page. A cursor
    /// bound to another Mind, another caller, another predicate or another collection snapshot
    /// refuses `CURSOR_INVALID` instead of restarting or skipping.
    pub async fn knowledge_list_page(
        this: Instance<Self>,
        options: KnowledgeListPageOptions,
    ) -> Result<KnowledgeEntryPageView, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::knowledge_list_page(&mind, options).await
    }

    /// Lists one bounded page of this Mind's retired (superseded or revoked) Knowledge entries.
    ///
    /// `limit` is `1` to `512` and the cursor is the opaque `nextCursor` of the previous page. A
    /// cursor bound to another Mind, another caller, another predicate or a moved retired snapshot
    /// refuses `CURSOR_INVALID`. Works in every access mode, including `"read_only"`.
    pub async fn list_retired_knowledge(
        this: Instance<Self>,
        limit: u32,
        cursor: Option<String>,
    ) -> Result<KnowledgeRetiredPageView, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::knowledge_list_retired(&mind, limit, cursor).await
    }

    /// Walks one entry's persisted supersession history, oldest predecessor first.
    ///
    /// Each node carries its entry payload, lifecycle markers and retained revision checkpoints.
    /// At most 32 edges are followed (`truncated: true` when another edge remains); a repeated id
    /// stops the walk with `cycle: true`. Works in every access mode, including `"read_only"`.
    pub async fn knowledge_history(
        this: Instance<Self>,
        entry_id: String,
    ) -> Result<KnowledgeHistoryChainView, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::knowledge_history(&mind, entry_id).await
    }

    /// Deliberates one cognition target over the supplied evidence under `timeoutMs`.
    ///
    /// The handle's injected Rust providers reason and decide; a refusal reaches JS with the
    /// workflow's own code and details, and nothing is written unless the verdict settles.
    #[cfg(feature = "deliberation")]
    pub async fn deliberate(
        this: Instance<Self>,
        input: DeliberateInput,
    ) -> Result<DeliberateOutcomeView, JsError> {
        let mind = Self::writable_live(&this)?;
        crate::deliberate::deliberate(&mind, input).await
    }

    /// Starts one bridged deliberation run and answers its first reasoner step or finished
    /// outcome.
    ///
    /// The runtime deadline stays runtime-owned: when it drops the reasoner future the bridge
    /// finishes with a bounded cancellation refusal and wakes any waiter, never hanging. One
    /// active bridged run per handle: a second `deliberateStep` before the first finishes refuses
    /// `REASONER_RUN_IN_PROGRESS`.
    #[cfg(feature = "deliberation")]
    pub async fn deliberate_step(
        this: Instance<Self>,
        input: DeliberateInput,
    ) -> Result<DeliberateStep, JsError> {
        let BridgeRun {
            mind_id,
            store,
            context,
            active,
            bridge,
            ..
        } = Self::bridged_run_context(&this, RunKind::Deliberate)?;
        let guard = BridgeGuard::arm(Arc::clone(&active), Arc::clone(&bridge));
        let bridge_for_task = Arc::clone(&bridge);
        let task = background(async move {
            let outcome =
                run_deliberate(store, context, mind_id, input, Arc::clone(&bridge_for_task)).await;
            bridge_for_task.finish(RunOutcome::Deliberate(outcome));
        });
        install_abort(&active, &bridge, Box::new(move || task.abort()));
        let event = bridge.next_event().await;
        guard.disarm();
        Ok(deliberate_step_of(event))
    }

    /// Answers the pending reasoner call of the active bridged deliberation run and answers the
    /// next step or finished outcome.
    ///
    /// A call id that is not the pending call refuses `INVALID_INPUT` (`NO_PENDING_REASONER_CALL`
    /// or `REASONER_CALL_MISMATCH`) without disturbing the run.
    #[cfg(feature = "deliberation")]
    pub async fn deliberate_answer(
        this: Instance<Self>,
        input: DeliberateAnswerInput,
    ) -> Result<DeliberateStep, JsError> {
        let (bridge, active) = Self::active_bridge(&this, RunKind::Deliberate)?;
        let guard = BridgeGuard::arm(active, Arc::clone(&bridge));
        let result =
            answer_event(&bridge, RunKind::Deliberate, &input.call_id, input.verdict).await;
        guard.disarm();
        Ok(deliberate_step_of(result?))
    }

    /// Reads this Mind's committed cognition, or `null` for a Mind that has judged nothing.
    pub async fn cognition_read(this: Instance<Self>) -> Result<Option<CognitionView>, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::cognition_read(&mind).await
    }

    /// Searches this Mind's admitted documents and answers the highest-scoring sections.
    ///
    /// `limit` must be at least one. With a `vector` the query embedding ranks alongside the
    /// lexical channel under its exact serving identity without calling the host embedder;
    /// without one the host embedder's query vector is used when installed, and lexical ranking
    /// alone otherwise. Refusals cross with the authority's own code and details.
    pub async fn search(
        this: Instance<Self>,
        query: String,
        limit: u32,
        vector: Option<FrameVectorQuery>,
    ) -> Result<Vec<SearchHitView>, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::search(&mind, query, limit, vector).await
    }

    /// Rebuilds this Mind's vector caches from its live Knowledge, Memory and document sections.
    ///
    /// Without a host embedder carrying a serving identity this is a zero-SQL, zero-provider
    /// no-op report. Vectors writes need writable SQLite; `"read_only"` refuses
    /// `READ_ONLY_SECONDARY`.
    pub async fn reindex_vectors(
        this: Instance<Self>,
    ) -> Result<ReindexVectorsReportView, JsError> {
        let mind = Self::sqlite_writable_live(&this)?;
        crate::reads::reindex_vectors(&mind).await
    }

    /// Runs the read-only Write Lint precheck over one request and reports stable violations.
    ///
    /// Writes nothing. A malformed cognition record or Knowledge entry that the authority
    /// refuses crosses as a structured refusal rather than a report.
    pub async fn lint_write(
        this: Instance<Self>,
        input: WriteLintInput,
    ) -> Result<WriteLintReportView, JsError> {
        let mind = Self::live(&this)?;
        crate::write::lint_write(&mind, input).await
    }

    /// Appends one validated cognition record to this Mind's carrier under a required caller key.
    ///
    /// Live `knowledge_write` admission, Write Lint, cited-evidence existence and the carrier
    /// revision fence all run in one transaction; any refusal leaves the store unchanged. The
    /// same key carrying the same request replays the recorded outcome (`replayed: true`); the
    /// same key carrying another request refuses `IDEMPOTENCY_CONFLICT`.
    pub async fn cognition_append(
        this: Instance<Self>,
        input: CognitionAppendInput,
    ) -> Result<CognitionAppendResultView, JsError> {
        let (mind, principal_id, mind_id) = Self::sqlite_writable_writer(&this)?;
        crate::write::cognition_append(&mind, &principal_id, &mind_id, input).await
    }

    /// Reads one ranked page of this Mind's settled Memory records.
    pub async fn recall(
        this: Instance<Self>,
        input: RecallInput,
    ) -> Result<MemoryRecallPageView, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::recall(&mind, input).await
    }

    /// Packs one context: this Mind's ranked Memory page and its Knowledge collection, under
    /// `maxTokens`.
    ///
    /// The Knowledge slot is read page by page under `knowledge.pageSize` (`1` to `512`), so a
    /// collection past the 512-row list bound is packed without being materialized. A
    /// `knowledge.cursor` is the opaque `nextCursor` a previous `knowledgeListPage` answered: this
    /// handle's admitted read continues after that row and refuses `CURSOR_INVALID` for a cursor
    /// another Mind, another caller, another predicate or a moved snapshot issued. The release
    /// revalidates the whole admitted snapshot, so a row or covering grant that moved while
    /// providers ran is `REVISION_CONFLICT` rather than a partial pack.
    pub async fn recall_context(
        this: Instance<Self>,
        input: RecallContextInput,
    ) -> Result<ContextPackView, JsError> {
        let mind = Self::live(&this)?;
        crate::reads::recall_context(&mind, input).await
    }

    /// Lists one page of this Mind's Memory records.
    ///
    /// An absent `subjectId` names the handle's own authenticated principal as the subject, and an
    /// absent `scope` lists every record that subject holds. `profileSubject: true` reads the
    /// saved definition's subject through this Mind's own authorized profile read instead; it is
    /// mutually exclusive with `subjectId` and refuses `PROFILE_ABSENT` for a Mind whose setup is
    /// unfinished. The page bounds, grants and cursor checks apply to the resolved subject.
    pub async fn records_list(
        this: Instance<Self>,
        input: RecordsListInput,
    ) -> Result<MemoryRecordsPageView, JsError> {
        let mind = Self::live(&this)?;
        let (space_id, principal_id, store) = this.with(|handle| {
            (
                handle.info.id.clone(),
                handle.principal_id.clone(),
                Arc::clone(&handle.store),
            )
        });
        let caller = CallerId::new(principal_id.clone());
        crate::reads::records_list(&mind, &store, &caller, space_id, principal_id, input).await
    }

    /// Lists one page of this Mind's Memory candidates.
    ///
    /// An absent `subjectId` names the handle's own authenticated principal as the subject, and an
    /// absent `status` lists both pending and consumed candidates. `profileSubject: true` reads
    /// the saved definition's subject through this Mind's own authorized profile read instead; it
    /// is mutually exclusive with `subjectId` and refuses `PROFILE_ABSENT` for a Mind whose setup
    /// is unfinished. Admission requires live `review` coverage over the subject and each
    /// candidate's placement.
    pub async fn list_candidates(
        this: Instance<Self>,
        input: CandidatesListInput,
    ) -> Result<MemoryCandidatesPageView, JsError> {
        let mind = Self::live(&this)?;
        let (space_id, principal_id, store) = this.with(|handle| {
            (
                handle.info.id.clone(),
                handle.principal_id.clone(),
                Arc::clone(&handle.store),
            )
        });
        let caller = CallerId::new(principal_id.clone());
        crate::reads::list_candidates(&mind, &store, &caller, space_id, principal_id, input).await
    }

    /// Assembles one deterministic `MindFrame` for this Mind through its authenticated
    /// composition.
    ///
    /// The handle supplies `mindId` and `collection`; `visible` is replaced by the authenticated
    /// snapshot's own admitted set. `hostExt` admits `correlation_id` and `timestamp` only, and a
    /// supplied `watermark` is revalidated against the current snapshot.
    pub async fn assemble_mind_frame(
        this: Instance<Self>,
        input: AssembleMindFrameInput,
    ) -> Result<MindFrameView, JsError> {
        let mind = Self::live(&this)?;
        let (mind_id, collection) = this.with(|handle| {
            (
                handle.info.id.clone(),
                handle.info.knowledge_collection.clone(),
            )
        });
        crate::reads::assemble_mind_frame(&mind, mind_id, collection, input).await
    }

    /// Registers one subject in this Mind's space.
    ///
    /// `subjectId` names the subject; an existing one answers its current status and revision with
    /// `created: false`. Permitted in `"read_write"` and `"shared_sqlite"` modes.
    pub async fn ensure_subject(
        this: Instance<Self>,
        input: EnsureSubjectInput,
    ) -> Result<SubjectInfo, JsError> {
        let mind = Self::sqlite_writable_live(&this)?;
        crate::write::ensure_subject(&mind, input).await
    }

    /// Captures one subject's text under a required caller key.
    ///
    /// The answer names the candidates the capture classified and the receipt it settled under
    /// `idempotencyKey`. The same key carrying the same request replays that receipt
    /// (`replayed: true`) and classifies nothing new; the same key carrying another request
    /// refuses `IDEMPOTENCY_CONFLICT`. Permitted in `"read_write"` and `"shared_sqlite"` modes.
    pub async fn capture(
        this: Instance<Self>,
        input: CaptureWriteRequest,
    ) -> Result<CaptureWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::sqlite_writable_writer(&this)?;
        crate::write::capture(&mind, &principal_id, &mind_id, input).await
    }

    /// Settles one pending candidate under a required caller key.
    ///
    /// A repeated key replays the decision's original outcome and record ids without creating a
    /// second record; another request under the same key refuses `IDEMPOTENCY_CONFLICT`. When
    /// `journalDir` is omitted on the client, pure-SQLite settlement is permitted in
    /// `"read_write"` and `"shared_sqlite"` modes (still gated by live `review` grants); when
    /// `journalDir` is configured, two-phase journal projection stays `"read_write"`-only.
    pub async fn review(
        this: Instance<Self>,
        input: ReviewWriteRequest,
    ) -> Result<ReviewWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::settle_writer(&this)?;
        crate::write::review(&mind, &principal_id, &mind_id, input).await
    }

    /// Updates one Memory record's content under a required caller key.
    ///
    /// `expectedRevision` is the optimistic-concurrency precondition: a moved revision refuses
    /// `REVISION_CONFLICT`. The same key carrying the same request replays its original receipt;
    /// the same key carrying another request refuses `IDEMPOTENCY_CONFLICT`. Permitted in
    /// `"read_write"` and, when `journalDir` is omitted, pure-SQLite `"shared_sqlite"`; a
    /// journal-bound `"shared_sqlite"` and `"read_only"` refuse `READ_ONLY_SECONDARY`.
    pub async fn update_record(
        this: Instance<Self>,
        input: UpdateRecordWriteRequest,
    ) -> Result<UpdateRecordWriteResult, JsError> {
        let (mind, _, mind_id) = Self::settle_writer(&this)?;
        crate::write::update_record(&mind, &mind_id, input).await
    }

    /// Tombstones one Memory record under a required caller key.
    ///
    /// `expectedRevision` is the optimistic-concurrency precondition: a moved revision refuses
    /// `REVISION_CONFLICT`, and an already-tombstoned record refuses `INVALID_STATUS_TRANSITION`.
    /// The same key carrying the same request replays its original receipt; another request under
    /// that key refuses `IDEMPOTENCY_CONFLICT`. `reason`, when given, is recorded on the tombstone.
    /// Permitted in `"read_write"` and, when `journalDir` is omitted, pure-SQLite `"shared_sqlite"`;
    /// a journal-bound `"shared_sqlite"` and `"read_only"` refuse `READ_ONLY_SECONDARY`.
    pub async fn delete_record(
        this: Instance<Self>,
        input: DeleteRecordWriteRequest,
    ) -> Result<DeleteRecordWriteResult, JsError> {
        let (mind, _, mind_id) = Self::settle_writer(&this)?;
        crate::write::delete_record(&mind, &mind_id, input).await
    }

    /// Captures and settles one subject's text under a required caller key.
    ///
    /// Absorb shares the capture receipt, so a key that captured and then absorbs replays that
    /// one record set under either call.
    pub async fn absorb(
        this: Instance<Self>,
        input: AbsorbWriteRequest,
    ) -> Result<AbsorbWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::absorb(&mind, &principal_id, &mind_id, input).await
    }

    /// Sweeps and settles already-pending candidates for one subject of this Mind.
    ///
    /// Calls `Mind::absorb_pending` directly with the Rust reasoner provider bound to handles
    /// opened from this client; without one the workflow refuses `reasoner_unavailable`.
    pub async fn absorb_pending(
        this: Instance<Self>,
        input: AbsorbPendingInput,
    ) -> Result<AbsorbPendingReportView, JsError> {
        let (mind, _, _) = Self::settle_writer(&this)?;
        crate::write::absorb_pending(&mind, input).await
    }
    /// Consolidates a subject's live Memory records into Knowledge and Cognition.
    ///
    /// Calls `Mind::consolidate` directly with the Rust reasoner provider bound to handles opened
    /// from this client; without one the workflow refuses `reasoner_unavailable`. The runtime
    /// target guard decides admission: a publisher-less `"shared_sqlite"` handle settles
    /// `"cognition"` and refuses `"knowledge"`/`"both"` with `READ_ONLY_SECONDARY`.
    pub async fn consolidate(
        this: Instance<Self>,
        input: ConsolidateInput,
    ) -> Result<ConsolidateReportView, JsError> {
        let (mind, _, _) = Self::settle_writer(&this)?;
        crate::write::consolidate(&mind, input).await
    }

    /// Starts one bridged consolidation run and answers its first reasoner step or finished report.
    ///
    /// One active bridged run per handle: a second bridged start before the first finishes refuses
    /// `REASONER_RUN_IN_PROGRESS`. Each call uses a fresh `callId`.
    pub async fn consolidate_step(
        this: Instance<Self>,
        input: ConsolidateInput,
    ) -> Result<ConsolidateStep, JsError> {
        let BridgeRun {
            mind_id,
            store,
            context,
            active,
            bridge,
            ..
        } = Self::bridged_run_context(&this, RunKind::Consolidate)?;
        let guard = BridgeGuard::arm(Arc::clone(&active), Arc::clone(&bridge));
        let bridge_for_task = Arc::clone(&bridge);
        let task = background(async move {
            let outcome =
                run_consolidate(store, context, mind_id, input, Arc::clone(&bridge_for_task)).await;
            bridge_for_task.finish(RunOutcome::Consolidate(Box::new(outcome)));
        });
        install_abort(&active, &bridge, Box::new(move || task.abort()));
        let event = bridge.next_event().await;
        guard.disarm();
        Ok(consolidate_step_of(event))
    }

    /// Answers the pending reasoner call of the active bridged consolidation run and answers the
    /// next step or finished report.
    ///
    /// A call id that is not the pending call refuses `INVALID_INPUT` (`NO_PENDING_REASONER_CALL`
    /// or `REASONER_CALL_MISMATCH`) without disturbing the run. When the active bridged run drives
    /// another workflow, it refuses `INVALID_INPUT` with
    /// `details.reason = "REASONER_RUN_MISMATCH"` and keeps that run's pending call.
    pub async fn consolidate_answer(
        this: Instance<Self>,
        input: ConsolidateAnswerInput,
    ) -> Result<ConsolidateStep, JsError> {
        let (bridge, active) = Self::active_bridge(&this, RunKind::Consolidate)?;
        let guard = BridgeGuard::arm(active, Arc::clone(&bridge));
        let result =
            answer_event(&bridge, RunKind::Consolidate, &input.call_id, input.verdict).await;
        guard.disarm();
        Ok(consolidate_step_of(result?))
    }

    /// Lists this Mind's durable escalation markers that are not dismissed, in marker order.
    pub async fn list_escalations(
        this: Instance<Self>,
    ) -> Result<Vec<MindEscalationView>, JsError> {
        let mind = Self::live(&this)?;
        crate::write::list_escalations(&mind).await
    }

    /// Marks one durable escalation marker dismissed and answers the dismissed marker.
    pub async fn dismiss_escalation(
        this: Instance<Self>,
        escalation_id: String,
    ) -> Result<MindEscalationView, JsError> {
        let mind = Self::sqlite_writable_live(&this)?;
        crate::write::dismiss_escalation(&mind, escalation_id).await
    }

    /// Starts one bridged absorb run and answers its first reasoner step or finished result.
    ///
    /// The handle installs a pull-based reasoner that publishes each structured call as a `needs`
    /// step; the caller answers with `absorbAnswer` and reads the next step or the finished
    /// result. One active bridged run per handle: a second `absorbStep` before the first finishes
    /// refuses `REASONER_RUN_IN_PROGRESS`. A cancelled or dropped run finishes with a bounded
    /// refusal and never hangs. Each call uses a fresh `callId`; an answer naming another id
    /// refuses `INVALID_INPUT` (`NO_PENDING_REASONER_CALL` or `REASONER_CALL_MISMATCH`).
    pub async fn absorb_step(
        this: Instance<Self>,
        input: AbsorbWriteRequest,
    ) -> Result<AbsorbStep, JsError> {
        let BridgeRun {
            principal_id,
            mind_id,
            store,
            context,
            active,
            bridge,
        } = Self::bridged_run_context(&this, RunKind::Absorb)?;
        let guard = BridgeGuard::arm(Arc::clone(&active), Arc::clone(&bridge));
        let store = Arc::clone(&store);
        let bridge_for_task = Arc::clone(&bridge);
        let task = background(async move {
            let outcome = run_absorb(
                store,
                context,
                mind_id,
                principal_id,
                input,
                Arc::clone(&bridge_for_task),
            )
            .await;
            bridge_for_task.finish(RunOutcome::Absorb(Box::new(outcome)));
        });
        install_abort(&active, &bridge, Box::new(move || task.abort()));
        let event = bridge.next_event().await;
        guard.disarm();
        Ok(absorb_step_of(event))
    }

    /// Answers the pending reasoner call of the active bridged absorb run and answers the next
    /// step or finished result.
    ///
    /// A call id that is not the pending call refuses `INVALID_INPUT` (`NO_PENDING_REASONER_CALL`
    /// or `REASONER_CALL_MISMATCH`) without disturbing the run.
    pub async fn absorb_answer(
        this: Instance<Self>,
        input: AbsorbAnswerInput,
    ) -> Result<AbsorbStep, JsError> {
        let (bridge, active) = Self::active_bridge(&this, RunKind::Absorb)?;
        let guard = BridgeGuard::arm(active, Arc::clone(&bridge));
        let result = answer_event(&bridge, RunKind::Absorb, &input.call_id, input.verdict).await;
        guard.disarm();
        Ok(absorb_step_of(result?))
    }

    /// Starts one bridged pending-candidate sweep and answers its first reasoner step or finished
    /// report.
    ///
    /// One active bridged run per handle: a second bridged start before the first finishes
    /// refuses `REASONER_RUN_IN_PROGRESS`. Each call uses a fresh `callId`.
    pub async fn absorb_pending_step(
        this: Instance<Self>,
        input: AbsorbPendingInput,
    ) -> Result<AbsorbPendingStep, JsError> {
        let BridgeRun {
            mind_id,
            store,
            context,
            active,
            bridge,
            ..
        } = Self::bridged_run_context(&this, RunKind::AbsorbPending)?;
        let guard = BridgeGuard::arm(Arc::clone(&active), Arc::clone(&bridge));
        let bridge_for_task = Arc::clone(&bridge);
        let task = background(async move {
            let outcome =
                run_absorb_pending(store, context, mind_id, input, Arc::clone(&bridge_for_task))
                    .await;
            bridge_for_task.finish(RunOutcome::AbsorbPending(Box::new(outcome)));
        });
        install_abort(&active, &bridge, Box::new(move || task.abort()));
        let event = bridge.next_event().await;
        guard.disarm();
        Ok(absorb_pending_step_of(event))
    }

    /// Answers the pending reasoner call of the active bridged pending sweep and answers the next
    /// step or finished report.
    ///
    /// A call id that is not the pending call refuses `INVALID_INPUT` (`NO_PENDING_REASONER_CALL`
    /// or `REASONER_CALL_MISMATCH`) without disturbing the run.
    pub async fn absorb_pending_answer(
        this: Instance<Self>,
        input: AbsorbAnswerInput,
    ) -> Result<AbsorbPendingStep, JsError> {
        let (bridge, active) = Self::active_bridge(&this, RunKind::AbsorbPending)?;
        let guard = BridgeGuard::arm(active, Arc::clone(&bridge));
        let result = answer_event(
            &bridge,
            RunKind::AbsorbPending,
            &input.call_id,
            input.verdict,
        )
        .await;
        guard.disarm();
        Ok(absorb_pending_step_of(result?))
    }

    /// Copies one shared entry into this Mind under a required caller key.
    ///
    /// It needs the client's own `adoptionRoute`: the request names the source entry, and the
    /// source scope and collection are the host's configuration, so a revoked handle or a client
    /// opened without one answers the fixed `NOT_AUTHORIZED` before any request field — the
    /// caller key included — is judged. A repeated key replays the original adoption answer; a
    /// distinct key aimed at a copy that already exists answers `already_present` instead of
    /// writing a second one.
    pub async fn adopt(
        this: Instance<Self>,
        input: AdoptWriteRequest,
    ) -> Result<AdoptWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::adopt(&mind, &principal_id, &mind_id, input).await
    }

    /// Writes one entry into this Mind's Knowledge collection under a required caller key.
    ///
    /// A repeated key carrying the same request replays the stored entry and the original receipt
    /// (`replayed: true`) without writing; the same key carrying another request refuses
    /// `IDEMPOTENCY_CONFLICT` with `details.reason = "REQUEST_DIGEST_MISMATCH"`. A `spec.` id or
    /// the `spec` entry type belongs to `writeDocument`.
    pub async fn knowledge_put(
        this: Instance<Self>,
        input: KnowledgePutWriteRequest,
    ) -> Result<KnowledgePutWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::knowledge_put(&mind, &principal_id, &mind_id, input).await
    }

    /// Updates this Mind's own carrier entry under a required caller key.
    ///
    /// The carrier stays unanchored and keeps its stored `entryType`; the same key replays the
    /// original revision and receipt, and another request under that key refuses
    /// `IDEMPOTENCY_CONFLICT`.
    pub async fn knowledge_put_carrier(
        this: Instance<Self>,
        input: KnowledgePutCarrierWriteRequest,
    ) -> Result<KnowledgePutWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::knowledge_put_carrier(&mind, &principal_id, &mind_id, input).await
    }

    /// Marks one Knowledge entry superseded by another live entry in this Mind's collection under
    /// a required caller key.
    ///
    /// Live `knowledge_write` admission, optimistic-concurrency fencing on `expectedBaseRevision`,
    /// the supersede update and the receipt share one transaction. A registered carrier, a
    /// reserved `spec.` document entry, a self-supersede, a missing or already retired entry, a
    /// revision mismatch (`STORED_REVISION_STALE`) or a mismatched idempotency digest
    /// (`IDEMPOTENCY_CONFLICT`) is refused without writing. Exclusive `"read_write"` mode is
    /// required.
    pub async fn supersede_knowledge(
        this: Instance<Self>,
        input: KnowledgeSupersedeWriteRequest,
    ) -> Result<KnowledgeRetireWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::knowledge_supersede(&mind, &principal_id, &mind_id, input).await
    }

    /// Withdraws one Knowledge entry in this Mind's collection without naming a successor under a
    /// required caller key.
    ///
    /// Live `knowledge_write` admission, optional `expectedBaseRevision` fencing, the revoke
    /// update and the receipt share one transaction. A registered carrier, a reserved `spec.`
    /// document entry, a missing or already retired entry, a stale `expectedBaseRevision`
    /// (`STORED_REVISION_STALE`) or a mismatched idempotency digest (`IDEMPOTENCY_CONFLICT`) is
    /// refused without writing. Exclusive `"read_write"` mode is required.
    pub async fn revoke_knowledge(
        this: Instance<Self>,
        input: KnowledgeRevokeWriteRequest,
    ) -> Result<KnowledgeRetireWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::knowledge_revoke(&mind, &principal_id, &mind_id, input).await
    }

    /// Writes one `spec.` document through the document gate under a required caller key.
    ///
    /// A repeated key replays the published version and its receipt; different bytes under the
    /// same key refuse `IDEMPOTENCY_CONFLICT`.
    pub async fn write_document(
        this: Instance<Self>,
        input: DocumentWriteRequest,
    ) -> Result<KnowledgePutWriteResult, JsError> {
        let (mind, principal_id, mind_id) = Self::writable_writer(&this)?;
        crate::write::write_document(&mind, &principal_id, &mind_id, input).await
    }

    /// Issues one grant in this Mind's space under a required caller key.
    ///
    /// The granter's live admin coverage and the authority's non-amplification rule decide it;
    /// `details.reason` carries the authority's refusal. The space is this handle's Mind.
    /// Permitted in `"read_write"` and `"shared_sqlite"` modes.
    pub async fn issue_grant(
        this: Instance<Self>,
        input: GrantIssueInput,
    ) -> Result<GrantIssueResult, JsError> {
        let (mind, _, mind_id) = Self::sqlite_writable_writer(&this)?;
        crate::write::issue_grant(&mind, &mind_id, input).await
    }

    /// Lists one page of this Mind's grants under this handle's live grants.
    ///
    /// An admin caller sees every grant; any other caller sees only its own. A `principalId`
    /// filter is applied only for an admin, so a non-admin listing another principal answers its
    /// own grants. Nothing here caches a grant.
    pub async fn list_grants(
        this: Instance<Self>,
        input: Option<GrantsListInput>,
    ) -> Result<GrantsListResult, JsError> {
        let (mind, _, mind_id) = Self::writer(&this)?;
        crate::write::list_grants(&mind, &mind_id, input).await
    }

    /// Revokes one grant in this Mind's space under a required caller key.
    ///
    /// The next operation on any already-open handle re-reads its live grants and refuses the
    /// revoked one with `NOT_AUTHORIZED`; no handle holds a grant across the revocation.
    /// Permitted in `"read_write"` and `"shared_sqlite"` modes.
    pub async fn revoke_grant(
        this: Instance<Self>,
        input: GrantRevokeInput,
    ) -> Result<GrantRevokeResult, JsError> {
        let (mind, _, mind_id) = Self::sqlite_writable_writer(&this)?;
        crate::write::revoke_grant(&mind, &mind_id, input).await
    }

    /// Resolves one receipt under this handle's own principal and Mind.
    ///
    /// A key this principal never used, or one another principal used, answers
    /// `state: "unknown"` without disclosing whether it exists or which digest it binds. A
    /// supplied `requestDigest` that disagrees with the receipt refuses
    /// `IDEMPOTENCY_CONFLICT` with `details.reason = "REQUEST_DIGEST_MISMATCH"`.
    pub async fn write_receipt(
        this: Instance<Self>,
        query: WriteReceiptQuery,
    ) -> Result<WriteReceipt, JsError> {
        let (mind, principal_id, mind_id) = Self::writer(&this)?;
        crate::write::write_receipt(&mind, &principal_id, &mind_id, query).await
    }

    /// Closes only this handle: sibling handles and the client stay usable.
    ///
    /// An active bridged reasoner run is cancelled and finishes with a bounded refusal, so any
    /// waiter wakes instead of hanging.
    pub fn close(&mut self) {
        self.closed = true;
        self.mind = None;
        cancel_active(&self.active);
    }

    /// The live authority, open context and atomically reserved active slot a bridged run needs.
    fn bridged_run_context(this: &Instance<Self>, kind: RunKind) -> Result<BridgeRun, JsError> {
        let (_, principal_id, mind_id) = Self::writable_writer(this)?;
        let (active, store, context) = this.with(|handle| {
            (
                Arc::clone(&handle.active),
                Arc::clone(&handle.store),
                handle.open.clone(),
            )
        });
        #[cfg(test)]
        seam::run();
        let (bridge, previous) = reserve_run(&active, kind)?;
        if let Some(mut run) = previous {
            cancel_run(&run.bridge);
            if let Some(abort) = run.abort.take() {
                abort();
            }
        }
        if let Err(error) = Self::live(this) {
            release_bridge_run(&active, &bridge);
            return Err(error);
        }
        Ok(BridgeRun {
            principal_id,
            mind_id,
            store,
            context,
            active,
            bridge,
        })
    }

    /// The active bridged reasoner run's bridge when it drives `expected`; refuses a mismatched
    /// workflow before any guard is armed, and a finished run holds no pending call.
    fn active_bridge(
        this: &Instance<Self>,
        expected: RunKind,
    ) -> Result<(Arc<Bridge>, ActiveSlot), JsError> {
        Self::live(this)?;
        this.with(|handle| {
            let active = Arc::clone(&handle.active);
            let bridge = active
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .as_ref()
                .map(|run| Arc::clone(&run.bridge))
                .ok_or_else(|| {
                    invalid_input(
                        "NO_PENDING_REASONER_CALL",
                        "no reasoner call is waiting for an answer",
                    )
                })?;
            ensure_run_kind(&bridge, expected)?;
            Ok((bridge, active))
        })
    }

    /// The live Mind and the identity every read or write of this handle is attributed to.
    fn writer(this: &Instance<Self>) -> Result<(Arc<Mind>, String, String), JsError> {
        let mind = Self::live(this)?;
        let (principal_id, mind_id) =
            this.with(|handle| (handle.principal_id.clone(), handle.info.id.clone()));
        Ok((mind, principal_id, mind_id))
    }

    /// The live Mind for a single-transaction pure SQLite atomic write: allows `ReadWrite` and
    /// `SharedSqlite`, refusing `ReadOnly` with `READ_ONLY_SECONDARY`.
    fn sqlite_writable_live(this: &Instance<Self>) -> Result<Arc<Mind>, JsError> {
        let mind = Self::live(this)?;
        let store = this.with(|handle| Arc::clone(&handle.store));
        ensure_sqlite_writable(&store)?;
        Ok(mind)
    }

    /// The live Mind and identity for a single-transaction pure SQLite atomic write: allows
    /// `ReadWrite` and `SharedSqlite`, refusing `ReadOnly` with `READ_ONLY_SECONDARY`.
    fn sqlite_writable_writer(
        this: &Instance<Self>,
    ) -> Result<(Arc<Mind>, String, String), JsError> {
        let (mind, principal_id, mind_id) = Self::writer(this)?;
        let store = this.with(|handle| Arc::clone(&handle.store));
        ensure_sqlite_writable(&store)?;
        Ok((mind, principal_id, mind_id))
    }

    /// The live Mind and identity for a staged-settlement write (`review`, `updateRecord`,
    /// `deleteRecord`): pure-SQLite settlement runs in `ReadWrite` and `SharedSqlite` when no
    /// `journal_dir` publisher is configured (`ReadOnly` refuses `READ_ONLY_SECONDARY`); with a
    /// `journal_dir` publisher, two-phase projection stays exclusive `ReadWrite`-only.
    fn settle_writer(this: &Instance<Self>) -> Result<(Arc<Mind>, String, String), JsError> {
        let (mind, principal_id, mind_id) = Self::writer(this)?;
        let (store, writer_ready, has_journal) = this.with(|handle| {
            (
                Arc::clone(&handle.store),
                Arc::clone(&handle.writer_ready),
                handle.has_journal,
            )
        });
        if has_journal {
            ensure_store_writable(&store, &writer_ready)?;
        } else {
            ensure_sqlite_writable(&store)?;
        }
        Ok((mind, principal_id, mind_id))
    }

    /// The live Mind for a mutating operation: refuses `READ_ONLY_SECONDARY` before touching
    /// SQLite or Git.
    fn writable_live(this: &Instance<Self>) -> Result<Arc<Mind>, JsError> {
        let mind = Self::live(this)?;
        let (store, writer_ready) =
            this.with(|handle| (Arc::clone(&handle.store), Arc::clone(&handle.writer_ready)));
        ensure_store_writable(&store, &writer_ready)?;
        Ok(mind)
    }

    /// The live Mind and identity for a mutating operation: refuses `READ_ONLY_SECONDARY` before
    /// touching SQLite or Git.
    fn writable_writer(this: &Instance<Self>) -> Result<(Arc<Mind>, String, String), JsError> {
        let (mind, principal_id, mind_id) = Self::writer(this)?;
        let (store, writer_ready) =
            this.with(|handle| (Arc::clone(&handle.store), Arc::clone(&handle.writer_ready)));
        ensure_store_writable(&store, &writer_ready)?;
        Ok((mind, principal_id, mind_id))
    }

    /// The live Mind `this` reads through: a disposed, closed or client-closed handle refuses
    /// before anything is read.
    fn live(this: &Instance<Self>) -> Result<Arc<Mind>, JsError> {
        if this.is_disposed() {
            return Err(disposed("MindHandle"));
        }
        this.with(|handle| {
            handle.check()?;
            handle
                .mind
                .as_ref()
                .map(Arc::clone)
                .ok_or_else(|| handle_closed("the Mind handle"))
        })
    }

    /// The handle's own refusal once it, or its client, closed.
    fn check(&self) -> Result<(), JsError> {
        if self.is_closed() {
            Err(handle_closed("the Mind handle"))
        } else {
            Ok(())
        }
    }

    /// The handle one `openMind` answers with.
    #[allow(clippy::too_many_arguments)]
    fn of(
        info: MindInfo,
        mind: Mind,
        principal_id: String,
        store: Arc<MindStore>,
        open: OpenContext,
        writer_ready: Arc<AtomicBool>,
        has_journal: bool,
        client_closed: Arc<AtomicBool>,
        active_runs: ActiveSlots,
    ) -> Self {
        let active = Arc::new(Mutex::new(None));
        {
            let mut slots = active_runs
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            slots.retain(|weak| weak.strong_count() > 0);
            slots.push(Arc::downgrade(&active));
        }
        Self {
            info,
            principal_id,
            mind: Some(Arc::new(mind)),
            store,
            open,
            writer_ready,
            has_journal,
            client_closed,
            active,
            closed: false,
        }
    }
}

/// Test-only hook between a bridge start's live check and its active-slot reservation.
#[cfg(test)]
mod seam {
    use std::cell::RefCell;

    thread_local! {
        static BEFORE_RESERVE: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Installs the next action to run before reserving a bridged run slot.
    pub(super) fn set(action: impl FnOnce() + 'static) {
        BEFORE_RESERVE.with(|slot| *slot.borrow_mut() = Some(Box::new(action)));
    }

    /// Runs and consumes the installed action, if any.
    pub(super) fn run() {
        let action = BEFORE_RESERVE.with(|slot| slot.borrow_mut().take());
        if let Some(action) = action {
            action();
        }
    }
}

/// Atomically checks the active slot and reserves it for a fresh bridge of `kind`.
///
/// A concurrent start refuses `REASONER_RUN_IN_PROGRESS` instead of replacing an unfinished run.
fn reserve_run(
    active: &ActiveSlot,
    kind: RunKind,
) -> Result<(Arc<Bridge>, Option<ActiveRun>), JsError> {
    let mut slot = active.lock().unwrap_or_else(|error| error.into_inner());
    if slot.as_ref().is_some_and(|run| !run.bridge.is_finished()) {
        return Err(invalid_input(
            "REASONER_RUN_IN_PROGRESS",
            "one bridged reasoner run is already active on this handle",
        ));
    }
    let previous = slot.take();
    let bridge = Arc::new(Bridge::new(kind));
    *slot = Some(ActiveRun {
        bridge: Arc::clone(&bridge),
        abort: None,
    });
    Ok((bridge, previous))
}

/// Installs the spawned task's abort handle on the already-reserved active run.
///
/// If the reservation was cancelled or closed while the task was starting, the task is aborted
/// immediately instead of leaving an orphan run.
fn install_abort(active: &ActiveSlot, bridge: &Arc<Bridge>, abort: Box<dyn FnOnce() + Send>) {
    let mut abort = Some(abort);
    {
        let mut slot = active.lock().unwrap_or_else(|error| error.into_inner());
        if let Some(run) = slot.as_mut().filter(|run| Arc::ptr_eq(&run.bridge, bridge)) {
            run.abort = abort.take();
        }
    }
    if let Some(abort) = abort {
        abort();
    }
}

/// Cancels a reserved run and releases its active slot when it is still the active bridge.
fn release_bridge_run(active: &ActiveSlot, bridge: &Arc<Bridge>) {
    let run = {
        let mut slot = active.lock().unwrap_or_else(|error| error.into_inner());
        if slot
            .as_ref()
            .is_some_and(|run| Arc::ptr_eq(&run.bridge, bridge))
        {
            slot.take()
        } else {
            None
        }
    };
    match run {
        Some(mut run) => {
            cancel_run(&run.bridge);
            if let Some(abort) = run.abort.take() {
                abort();
            }
        }
        None => cancel_run(bridge),
    }
}

/// Wakes one run's pending waiters and aborts its task when the handle closes or drops.
fn cancel_active(active: &ActiveSlot) {
    let run = active
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take();
    if let Some(mut run) = run {
        cancel_run(&run.bridge);
        if let Some(abort) = run.abort.take() {
            abort();
        }
    }
}

/// Cancels every live handle's active run when its owning client closes or drops.
fn cancel_registered(active_runs: &ActiveSlots) {
    let live = {
        let mut slots = active_runs
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let mut live = Vec::with_capacity(slots.len());
        slots.retain(|weak| match weak.upgrade() {
            Some(active) => {
                live.push(active);
                true
            }
            None => false,
        });
        live
    };
    for active in live {
        cancel_active(&active);
    }
}

/// Drops the handle's active run so an abandoned handle wakes its waiters and its task stops.
impl Drop for MindHandle {
    fn drop(&mut self) {
        cancel_active(&self.active);
    }
}

/// Cancels a bridge run and aborts its task if the host driver future is dropped early.
struct BridgeGuard {
    active: ActiveSlot,
    bridge: Arc<Bridge>,
    armed: bool,
}

impl BridgeGuard {
    /// Arms a guard for one host driver call.
    fn arm(active: ActiveSlot, bridge: Arc<Bridge>) -> Self {
        Self {
            active,
            bridge,
            armed: true,
        }
    }

    /// Disarms the guard on normal return so dropping the returned value does not cancel.
    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for BridgeGuard {
    fn drop(&mut self) {
        if self.armed {
            release_bridge_run(&self.active, &self.bridge);
        }
    }
}

/// Delivers one answer to the active bridge and awaits the next step or finished outcome.
async fn answer_event(
    bridge: &Arc<Bridge>,
    expected: RunKind,
    call_id: &str,
    verdict: JsonValue,
) -> Result<StepEvent, JsError> {
    deliver_answer(bridge, expected, call_id, verdict)?;
    Ok(bridge.next_event().await)
}

/// Converts `OpenClientOptions.mode`, defaulting to `ReadWrite` when omitted.
fn open_mode_of(mode: Option<OpenModeKind>) -> OpenMode {
    match mode {
        None | Some(OpenModeKind::ReadWrite) => OpenMode::ReadWrite,
        Some(OpenModeKind::ReadOnly) => OpenMode::ReadOnly,
        Some(OpenModeKind::Auto) => OpenMode::Auto,
    }
}

/// Converts an effective [`AccessMode`] and `writer_ready` state into the client's public mode.
fn effective_access_mode_kind(mode: AccessMode, writer_ready: bool) -> AccessModeKind {
    match mode {
        // If SQLite holds the writer lock but bare-Git open or `activation::activate` has not
        // completed, single-transaction SQLite atomic writes stay allowed while exclusive writes
        // refuse with `READ_ONLY_SECONDARY` via `ensure_store_writable`. Report `shared_sqlite`
        // rather than `read_write` so callers observe the truthful effective capability.
        AccessMode::ReadWrite if !writer_ready => AccessModeKind::SharedSqlite,
        AccessMode::ReadWrite => AccessModeKind::ReadWrite,
        AccessMode::SharedSqlite => AccessModeKind::SharedSqlite,
        AccessMode::ReadOnly => AccessModeKind::ReadOnly,
    }
}

/// Allows single-transaction pure SQLite atomic writes in [`AccessMode::ReadWrite`] and
/// [`AccessMode::SharedSqlite`], refusing [`AccessMode::ReadOnly`] with `READ_ONLY_SECONDARY`.
fn ensure_sqlite_writable(store: &MindStore) -> Result<(), JsError> {
    if store.access_mode() == AccessMode::ReadOnly {
        return Err(read_only_secondary());
    }
    Ok(())
}

/// Refuses a mutating call when the client's store does not hold exclusive writer ownership or
/// has not yet completed promotion of SQLite, Git, and activation state.
fn ensure_store_writable(store: &MindStore, writer_ready: &AtomicBool) -> Result<(), JsError> {
    if store.access_mode() != AccessMode::ReadWrite || !writer_ready.load(Ordering::SeqCst) {
        return Err(read_only_secondary());
    }
    Ok(())
}

/// Zero-write containment check for `read_only` and `auto` opens: verifies any existing
/// `<root>/tenants`, `<root>/tenants/<tenant>`, and `authority.sqlite3` leaf without creating any
/// directory or file.
fn validate_read_only_containment(root: &Path, tenant: &str) -> Result<(), JsError> {
    let tenants = root.join("tenants");
    match std::fs::symlink_metadata(&tenants) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(JsError::Error(format!(
                "the tenant authority {} could not be opened: the storage path is not a directory",
                tenants.display()
            ))
            .with_code(SpokeRejectCode::InternalError.js_name()));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(JsError::Error(format!(
                "the tenant authority {} could not be opened: {error}",
                tenants.display()
            ))
            .with_code(SpokeRejectCode::InternalError.js_name()));
        }
    }
    let canonical_tenants = std::fs::canonicalize(&tenants).map_err(|error| {
        JsError::Error(format!(
            "the tenant authority {} could not be opened: {error}",
            tenants.display()
        ))
        .with_code(SpokeRejectCode::InternalError.js_name())
    })?;
    let directory = canonical_tenants.join(tenant);
    match std::fs::symlink_metadata(&directory) {
        Ok(meta) if meta.is_dir() => {}
        Ok(_) => {
            return Err(JsError::Error(format!(
                "the tenant authority {} could not be opened: the storage path is not a directory",
                directory.display()
            ))
            .with_code(SpokeRejectCode::InternalError.js_name()));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(JsError::Error(format!(
                "the tenant authority {} could not be opened: {error}",
                directory.display()
            ))
            .with_code(SpokeRejectCode::InternalError.js_name()));
        }
    }
    let canonical_dir = std::fs::canonicalize(&directory).map_err(|error| {
        JsError::Error(format!(
            "the tenant authority {} could not be opened: {error}",
            directory.display()
        ))
        .with_code(SpokeRejectCode::InternalError.js_name())
    })?;
    if canonical_dir != directory {
        return Err(JsError::Error(format!(
            "the tenant authority {} could not be opened: the tenant directory is a link or resolves outside the tenant root",
            directory.display()
        ))
        .with_code(SpokeRejectCode::InternalError.js_name()));
    }
    let leaf = resolve(storage_leaf(&canonical_dir, "authority.sqlite3"))?;
    match std::fs::symlink_metadata(&leaf) {
        Ok(meta) if meta.is_file() => Ok(()),
        Ok(_) => Err(JsError::Error(format!(
            "the tenant authority {} could not be opened: the storage path is not a regular file",
            leaf.display()
        ))
        .with_code(SpokeRejectCode::InternalError.js_name())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(JsError::Error(format!(
            "the tenant authority {} could not be opened: {error}",
            leaf.display()
        ))
        .with_code(SpokeRejectCode::InternalError.js_name())),
    }
}

/// The caller side of one client's authority: a principal with the client's fixed tenant.
fn host_principal(principal_id: &str, tenant: &str) -> Result<Principal, JsError> {
    serde_json::from_value(serde_json::json!({
        "principal_id": principal_id,
        "extensions": {"mindcore": {"tenant": tenant}},
    }))
    .map_err(|error| {
        invalid_input(
            "PRINCIPAL_ID_INVALID",
            format!("the caller principal does not decode: {error}"),
        )
    })
}

/// A host string an operation names a path, id or identity with.
pub(crate) fn validate_text(value: &str, reason: &'static str, what: &str) -> Result<(), JsError> {
    if value.is_empty() || value.chars().any(char::is_control) {
        return Err(invalid_input(
            reason,
            format!("{what} must be non-empty and carry no control characters"),
        ));
    }
    Ok(())
}

/// A tenant token: the directory name the authority resolves minds under.
///
/// The grammar is the authority's own (`is_tenant_token`), so nshm accepts exactly the tenants the
/// tenant cache serves and only the refusal below is this surface's.
fn validate_tenant(tenant: &str) -> Result<(), JsError> {
    if is_tenant_token(tenant) {
        Ok(())
    } else {
        Err(invalid_input(
            "TENANT_INVALID",
            "the tenant must be a lowercase token of at most 63 characters",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn effective_access_mode_never_reports_read_write_when_writer_not_ready() {
        assert_eq!(
            effective_access_mode_kind(AccessMode::ReadWrite, false),
            AccessModeKind::SharedSqlite
        );
        assert_eq!(
            effective_access_mode_kind(AccessMode::ReadWrite, true),
            AccessModeKind::ReadWrite
        );
        assert_eq!(
            effective_access_mode_kind(AccessMode::SharedSqlite, false),
            AccessModeKind::SharedSqlite
        );
        assert_eq!(
            effective_access_mode_kind(AccessMode::SharedSqlite, true),
            AccessModeKind::SharedSqlite
        );
        assert_eq!(
            effective_access_mode_kind(AccessMode::ReadOnly, false),
            AccessModeKind::ReadOnly
        );
        assert_eq!(
            effective_access_mode_kind(AccessMode::ReadOnly, true),
            AccessModeKind::ReadOnly
        );
    }

    #[test]
    fn a_barrier_synchronized_pair_of_starts_reserves_exactly_one_bridge() {
        let active = Arc::new(Mutex::new(None));
        let barrier = Arc::new(std::sync::Barrier::new(2));
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let active = Arc::clone(&active);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    reserve_run(&active, RunKind::Absorb).map(|(bridge, _)| bridge)
                })
            })
            .collect();
        let results: Vec<_> = threads
            .into_iter()
            .map(|thread| thread.join().expect("the start thread joins"))
            .collect();
        let wins = results.iter().filter(|result| result.is_ok()).count();
        assert_eq!(wins, 1, "exactly one simultaneous start must win");
        let error = results
            .into_iter()
            .find_map(Result::err)
            .expect("the losing start refuses");
        let JsError::Fields(fields) = error else {
            panic!("expected structured refusal, got {error:?}");
        };
        assert_eq!(
            fields
                .field("details")
                .and_then(|details| details.get("reason")),
            Some(&JsonValue::String("REASONER_RUN_IN_PROGRESS".to_owned()))
        );
        cancel_active(&active);
        assert!(
            active
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_none(),
            "cleanup cancels the winning run"
        );
    }

    fn close_race_input(key: &str, text: &str) -> crate::write::AbsorbWriteRequest {
        crate::write::AbsorbWriteRequest {
            idempotency_key: key.to_owned(),
            subject: "subject_one".to_owned(),
            text: text.to_owned(),
            context: None,
            kind_hint: None,
            extensions: Some(serde_json::json!({
                "mindcore": {
                    "source_id": format!("docs/{key}"),
                    "quote_span": { "start": 0, "end": text.len() },
                }
            })),
        }
    }

    #[tokio::test]
    async fn a_client_close_between_live_check_and_reserve_refuses_the_start_and_allows_reopen() {
        let dir = TempDir::new().expect("temp dir");
        let root = dir.path().join("authority");
        let options = || OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: "tenant_one".to_owned(),
            principal_id: "caller_one".to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: None,
            settlement_policy: None,
            prompt_extensions: None,
        };
        let client = Instance::new(MindcoreClient::open(options()).await.expect("client opens"));
        let mind = MindcoreClient::create_mind(
            client.clone(),
            Some(CreateMindOptions {
                mind_id: Some("mind_close_race".to_owned()),
                display_name: None,
            }),
        )
        .await
        .expect("Mind created");
        let handle = Instance::new(
            MindcoreClient::open_mind(client.clone(), mind.id.clone())
                .await
                .expect("handle opens"),
        );
        MindHandle::ensure_subject(
            handle.clone(),
            crate::write::EnsureSubjectInput {
                subject_id: "subject_one".to_owned(),
            },
        )
        .await
        .expect("subject registers");

        let closing = client.clone();
        seam::set(move || {
            let _ = MindcoreClient::mark_closed(&closing);
        });

        let error =
            MindHandle::absorb_step(handle.clone(), close_race_input("close-race", "redwood"))
                .await
                .expect_err("a client closed between the live check and reserve refuses the start");
        let JsError::Fields(fields) = error else {
            panic!("expected structured refusal, got {error:?}");
        };
        assert_eq!(
            fields
                .field("details")
                .and_then(|details| details.get("reason")),
            Some(&JsonValue::String("HANDLE_CLOSED".to_owned()))
        );
        assert!(
            handle.with(|handle| handle
                .active
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .is_none()),
            "the refused start leaves no active run"
        );
        drop(handle);

        MindcoreClient::close(client.clone())
            .await
            .expect("client closes");
        let reopened = Instance::new(
            MindcoreClient::open(options())
                .await
                .expect("client reopens"),
        );
        let reopened_handle = Instance::new(
            MindcoreClient::open_mind(reopened.clone(), mind.id.clone())
                .await
                .expect("reopened handle opens"),
        );
        MindHandle::ensure_subject(
            reopened_handle.clone(),
            crate::write::EnsureSubjectInput {
                subject_id: "subject_one".to_owned(),
            },
        )
        .await
        .expect("subject stays registered");
        let step = MindHandle::absorb_step(
            reopened_handle.clone(),
            close_race_input("after-close-race", "willow"),
        )
        .await
        .expect("a valid handle starts after the refused race");
        assert_eq!(step.kind, crate::reasoner::ReasonerStepKind::Needs);
        reopened_handle.with_mut(|handle| handle.close());
        MindcoreClient::close(reopened)
            .await
            .expect("reopened client closes");
    }

    #[tokio::test]
    async fn access_mode_gates_read_write_on_writer_ready() {
        let dir = TempDir::new().expect("temp dir");
        let client = Instance::new(
            MindcoreClient::open(OpenClientOptions {
                authority_root: dir.path().join("authority").display().to_string(),
                tenant: "tenant_one".to_owned(),
                principal_id: "owner_one".to_owned(),
                journal_dir: None,
                adoption_route: None,
                mode: Some(OpenModeKind::ReadWrite),
                settlement_policy: None,
                prompt_extensions: None,
            })
            .await
            .expect("client opens"),
        );
        assert_eq!(
            client.with(|c| c.access_mode()).expect("accessMode"),
            AccessModeKind::ReadWrite
        );
        let mind_info = MindcoreClient::create_mind(
            client.clone(),
            Some(CreateMindOptions {
                mind_id: Some("mind_ready".to_owned()),
                display_name: None,
            }),
        )
        .await
        .expect("create mind while writer ready");
        let mind_handle = Instance::new(
            MindcoreClient::open_mind(client.clone(), mind_info.id.clone())
                .await
                .expect("open mind"),
        );

        // Simulate SQLite promoted while bare-Git open or `activation::activate` failed.
        let writer_ready = client.with(|c| {
            let state = c.state.as_ref().expect("live state");
            assert_eq!(state.tenant.access_mode(), AccessMode::ReadWrite);
            assert!(state.repos.is_writer_ready());
            Arc::clone(&state.writer_ready)
        });
        writer_ready.store(false, Ordering::SeqCst);

        assert_eq!(
            client.with(|c| c.access_mode()).expect("accessMode"),
            AccessModeKind::SharedSqlite
        );
        client.with(|c| {
            let state = c.state.as_ref().expect("live state");
            assert!(!state.repos.is_writer_ready());
        });
        // Frame assembly falls back to read-only while `writer_ready` is false.
        let frame = MindHandle::assemble_mind_frame(
            mind_handle.clone(),
            crate::reads::AssembleMindFrameInput {
                recall: crate::reads::RecallInput {
                    subject: "subject_one".to_owned(),
                    selection: serde_json::json!({ "mode": "subject_all" }),
                    max_items: 10,
                    max_bytes: None,
                    query: None,
                    cursor: None,
                },
                counterparty_id: "counterparty_one".to_owned(),
                scene_ctx: "scene".to_owned(),
                retrieval: crate::reads::FrameRetrievalInput {
                    text: "scene".to_owned(),
                    query: None,
                    k: 4,
                    per_document_cap: 2,
                },
                budget: 2048,
                min_reserve: Some(0),
                now: "2026-01-01T00:00:00Z".to_owned(),
                host_ext: None,
                watermark: None,
            },
        )
        .await
        .expect("frame assembly succeeds via read-only fallback");
        assert_eq!(frame.completeness_flags.token_meter.total, 2048);

        let refused = client.with(|c| {
            let state = c.state.as_ref().expect("live state");
            ensure_store_writable(&state.store, &state.writer_ready).expect_err("must refuse")
        });
        let JsError::Fields(fields) = refused else {
            panic!("expected structured refusal, got {refused:?}");
        };
        assert_eq!(
            fields.field("details").and_then(|d| d.get("reason")),
            Some(&JsonValue::String("READ_ONLY_SECONDARY".to_owned()))
        );

        // Retrying `try_promote_writer` re-runs activation and flips `writer_ready` back on.
        let promoted = MindcoreClient::try_promote_writer(client.clone())
            .await
            .expect("retry promotion succeeds");
        assert_eq!(promoted, AccessModeKind::ReadWrite);
        assert_eq!(
            client.with(|c| c.access_mode()).expect("accessMode"),
            AccessModeKind::ReadWrite
        );
        client.with(|c| {
            let state = c.state.as_ref().expect("live state");
            assert!(state.repos.is_writer_ready());
        });

        MindcoreClient::close(client).await.expect("client closes");
    }
}
