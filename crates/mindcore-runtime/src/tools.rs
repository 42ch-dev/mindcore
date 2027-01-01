//! The Mind tools served over Connect: the workflow tools and the cognition read.
//!
//! Connect owns the signed `{ "arguments": … }` / `{ "result": … }` wrappers; these handlers see
//! only the argument object and return only the result value. Each handler binds to the responder
//! session it was installed on, takes the authenticated peer from that session, and resolves it to
//! the host-admitted [`Principal`] — a principal is never decoded from the arguments.
//!
//! The mapping stays thin: decode, call the workflow, encode. [`crate::workflow_reject`]
//! keeps a settlement's reject unchanged (code, message and details); the other variants map to
//! the seam's stable kinds. A policy veto carries the host's reason and a deadline its retry class;
//! provider internals never reach the wire message.

use std::collections::BTreeMap;
use std::future::{poll_fn, Future};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex, Weak};
use std::task::Poll;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::mind::Mind;
use crate::spoke::entry::batch::{self, BatchIdentity, DocumentItem, Family};
use crate::spoke::entry::split::SplitKnowledgePort;
use crate::spoke::entry::TenantRepos;
use crate::spoke::{MemoryAdapter, MindKnowledgePort};
use mindcore_spi::{
    AbsorbCandidateOutcome, AbsorbPendingReport, AbsorbPendingRequest, ConsolidateRequest,
    ConsolidateTarget, ContextPack, HostServices, MindWorkflows, SpiError,
};
#[cfg(feature = "deliberation")]
use mindcore_spi::{DeliberateOutcome, DeliberateRequest, Evidence};
use mindcore_sqlite::{bind_caller, ConnectionHandle, LocalExecutor, MindStore, TransactionGuard};
use spoke_connect::remote::{ConnectResponder, MemoryAdmission, ToolHandler};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::data::cognition::{CognitionReference, CognitionTarget};
use spoke_schemas::host_capability_manifest::ToolDescriptor;
use spoke_schemas::{KnowledgeEntry, MemoryCaptureRequest, MemoryRecallRequest, Principal};

use crate::providers::{workflow_reject, workflow_retryable, MindProviders};
use crate::scoped_read::{
    write_receipt_value, ContainerAfter, ScopedKnowledge, SessionNegotiation,
};
use crate::ToolRegistration;

/// Stable capability id of the context-pack workflow.
pub const RECALL_CONTEXT: &str = "tools.mindcore.recall_context";
/// Stable capability id of the capture/settle workflow.
pub const ABSORB: &str = "tools.mindcore.absorb";
/// Stable capability id of the pending-candidate absorb sweep.
pub const ABSORB_PENDING: &str = "tools.mindcore.absorb_pending";
/// Stable capability id of the explicit consolidation workflow.
pub const CONSOLIDATE: &str = "tools.mindcore.consolidate";
/// Stable capability id of the deliberation workflow.
#[cfg(feature = "deliberation")]
pub const DELIBERATE: &str = "tools.mindcore.deliberate";
/// Stable capability id of the cognition read.
pub const READ_COGNITION: &str = "tools.mindcore.read_cognition";

/// The stable capability id of the container view read.
pub const READ_CONTAINER_VIEW: &str = "tools.mindcore.read_container_view";

/// The stable capability id of the write-receipt lookup.
pub const KNOWLEDGE_WRITE_RECEIPT: &str = "tools.mindcore.knowledge_write_receipt";
/// The stable capability id of the document delete.
pub const DELETE_KNOWLEDGE_DOCUMENT: &str = "tools.mindcore.delete_knowledge_document";
/// The stable capability id of the qualified history read.
pub const KNOWLEDGE_HISTORY_GET: &str = "tools.mindcore.knowledge_history_get";
/// The stable capability id of the peer batch carrier.
pub const KNOWLEDGE_PUBLISH_BATCH: &str = "tools.mindcore.knowledge_publish_batch";
/// The stable capability id of the batch identity derivation.
pub const KNOWLEDGE_BATCH_IDENTITY: &str = "tools.mindcore.knowledge_batch_identity";
/// The stable capability id of the frame carrier.
pub const ASSEMBLE_MIND_FRAME: &str = crate::frame_tool::ASSEMBLE_MIND_FRAME;

/// The served Mind's journal publisher.
type JournalPublisher = dyn Fn(&[Value]) -> Result<(), SpiError> + Send + Sync;

/// The served Mind composition the self-loop tools open a handle over.
#[derive(Clone)]
pub(crate) struct ServedMindContext {
    pub(crate) store: Arc<MindStore>,
    pub(crate) repos: Arc<TenantRepos>,
    pub(crate) publish: Arc<JournalPublisher>,
}

/// The Mind workflow tools: base registrations (`recall_context`, `absorb`, `read_cognition`),
/// plus `absorb_pending` and `consolidate` when the surface installs a `Reasoner`, `deliberate`
/// when compiled with the `deliberation` feature and the surface installs a `Reasoner`, and the
/// thin serving path they share.
///
/// Hosts never build this: they assemble [`crate::MindcoreServe::surface`], and the surface
/// installs these registrations. Its descriptor and dispatch surface stay crate-internal, because
/// only the surface carries the deliberation route invariant.
pub(crate) struct WorkflowTools {
    workflows: Arc<dyn MindWorkflows>,
    principals: MemoryAdmission,
    providers: MindProviders,
    /// The surface's execution seams, from the store it serves.
    services: HostServices,
    /// `connection` serves the Mind registry reads a carrier resolution needs.
    connection: ConnectionHandle,
    /// The served Mind composition the self-loop tools delegate through, when one is attached.
    served_mind: Option<ServedMindContext>,
}

impl WorkflowTools {
    /// Bind the tools to one workflow engine, the host's peer-to-principal admission, its
    /// providers, the execution seams the surface composed and the connection it serves.
    pub fn new(
        workflows: Arc<dyn MindWorkflows>,
        principals: MemoryAdmission,
        providers: MindProviders,
        services: HostServices,
        connection: ConnectionHandle,
    ) -> Self {
        Self {
            workflows,
            principals,
            providers,
            services,
            connection,
            served_mind: None,
        }
    }

    /// Attach the served Mind composition the self-loop tools delegate through.
    pub fn with_served_mind(mut self, context: ServedMindContext) -> Self {
        self.served_mind = Some(context);
        self
    }

    /// The served tools, advertised and installable.
    pub fn registrations(&self) -> Vec<ToolRegistration> {
        self.advertised()
            .into_iter()
            .map(|(capability_id, description, input, output)| {
                self.install(
                    capability_id,
                    descriptor(capability_id, &description, input(), output()),
                )
            })
            .collect()
    }

    /// The descriptors alone, as the mapping tests read the advertised ABI; advertisement and
    /// installation both come from [`Self::registrations`].
    #[cfg(test)]
    pub(crate) fn descriptors(&self) -> Vec<ToolDescriptor> {
        self.advertised()
            .into_iter()
            .map(|(capability_id, description, input, output)| {
                descriptor(capability_id, &description, input(), output())
            })
            .collect()
    }

    /// The id column of the runtime's own workflow tools, for the surface's reserved-id filter:
    /// every id the runtime owns, whether or not one surface advertises it.
    pub(crate) fn advertised_ids() -> Vec<&'static str> {
        Self::catalog(true)
            .into_iter()
            .map(|(capability_id, _, _, _)| capability_id)
            .collect()
    }

    /// The tools this surface serves: `deliberate` is omitted when no `Reasoner` is installed,
    /// so the manifest never advertises a tool its provider set cannot answer.
    #[allow(clippy::type_complexity)]
    fn advertised(&self) -> Vec<(&'static str, String, fn() -> Value, fn() -> Value)> {
        Self::catalog(self.providers.reasoner.is_some())
    }

    /// The one list both advertisement and installation read.
    #[allow(clippy::type_complexity)]
    fn catalog(with_reasoner: bool) -> Vec<(&'static str, String, fn() -> Value, fn() -> Value)> {
        // The entries are fn items, which never unify with each other: only the element type
        // makes every slot the same `fn() -> Value` pointer.
        let mut tools: Vec<(&'static str, String, fn() -> Value, fn() -> Value)> = vec![
            (
                RECALL_CONTEXT,
                "Recall a context pack under a token budget.".to_string(),
                recall_input,
                recall_output,
            ),
            (
                ABSORB,
                "Capture candidates and settle what each one becomes.".to_string(),
                absorb_input,
                absorb_output,
            ),
        ];
        if with_reasoner {
            tools.push((
                ABSORB_PENDING,
                "Sweep already-pending candidates for one subject through the reasoner."
                    .to_string(),
                absorb_pending_input,
                absorb_pending_output,
            ));
            tools.push((
                CONSOLIDATE,
                "Consolidate a subject's live Memory records into Knowledge and Cognition."
                    .to_string(),
                consolidate_input,
                consolidate_output,
            ));
        }
        #[cfg(feature = "deliberation")]
        if with_reasoner {
            tools.push((
                DELIBERATE,
                format!(
                    "Derive a validated verdict over supplied evidence. `timeout_ms` is the \
                     budget the admitted pre-check and the workflow share, clamped to \
                     {MAX_DELIBERATE_BUDGET_MS} ms."
                ),
                deliberate_input,
                deliberate_output,
            ));
        }
        tools.push((
            READ_COGNITION,
            "Read a Mind's current judgment and its derived mind state.".to_string(),
            read_cognition_input,
            read_cognition_output,
        ));
        tools
    }

    /// Serve one call for an already authenticated `peer_id`.
    ///
    /// Test-only: the served entry is the handler [`Self::install`] builds, which takes the peer
    /// from the responder session it serves. Missing peer or principal is `NotAuthorized`; the
    /// resolver's own reject travels unchanged.
    #[cfg(test)]
    pub(crate) async fn call(
        &self,
        capability_id: &str,
        peer_id: &str,
        arguments: Value,
    ) -> SpokeResult<Value> {
        serve(
            Arc::clone(&self.workflows),
            Arc::clone(&self.principals),
            self.providers.clone(),
            self.services.clone(),
            self.connection.clone(),
            self.served_mind.clone(),
            capability_id,
            peer_id,
            arguments,
        )
        .await
    }

    fn install(&self, capability_id: &'static str, descriptor: ToolDescriptor) -> ToolRegistration {
        let workflows = Arc::clone(&self.workflows);
        let principals = Arc::clone(&self.principals);
        let providers = self.providers.clone();
        let services = self.services.clone();
        let connection = self.connection.clone();
        let served_mind = self.served_mind.clone();
        ToolRegistration::new(descriptor, move |responder| {
            let session: Weak<ConnectResponder> = Arc::downgrade(responder);
            let workflows = Arc::clone(&workflows);
            let principals = Arc::clone(&principals);
            let providers = providers.clone();
            let services = services.clone();
            let connection = connection.clone();
            let served_mind = served_mind.clone();
            let handler: ToolHandler = Arc::new(move |arguments: Value| {
                let session = session.clone();
                let workflows = Arc::clone(&workflows);
                let principals = Arc::clone(&principals);
                let providers = providers.clone();
                let services = services.clone();
                let connection = connection.clone();
                let served_mind = served_mind.clone();
                Box::pin(async move {
                    let peer_id = match authenticated_peer(&session) {
                        Ok(peer_id) => peer_id,
                        Err(reject) => return SpokeResult::Reject(reject),
                    };
                    serve(
                        workflows,
                        principals,
                        providers,
                        services,
                        connection,
                        served_mind,
                        capability_id,
                        &peer_id,
                        arguments,
                    )
                    .await
                })
            });
            handler
        })
    }
}

/// The knowledge tools: the carrier read a peer calls without a scope op, and the thin serving
/// path it shares with the workflow tools.
///
/// `read_container_view` is the reachable receiver of the container derivation: a document-list
/// operation cannot select a folder, so the tool names the Mind, the container's canonical path
/// and the layers it wants. Admission is the knowledge face's own — the peer's principal, its
/// tenant, the Mind registry row and the caller's live `knowledge_read` grant — and the result is
/// bounded navigation only, never a child body.
pub(crate) struct KnowledgeTools {
    scoped: Arc<ScopedKnowledge>,
    principals: MemoryAdmission,
    principal_tenants: Arc<BTreeMap<String, String>>,
}

impl KnowledgeTools {
    pub(crate) fn new(
        port: Arc<MindKnowledgePort>,
        principals: MemoryAdmission,
        principal_tenants: Arc<BTreeMap<String, String>>,
    ) -> Self {
        Self {
            // One entry per surface: the container read uses no per-session issuance state, so
            // the surface's tools and each session's standard face share one implementation.
            scoped: Arc::new(ScopedKnowledge::new(
                port,
                Arc::new(SessionNegotiation::new(Vec::new())),
            )),
            principals,
            principal_tenants,
        }
    }

    /// The one served knowledge tool, advertised and installable.
    pub(crate) fn registrations(&self) -> Vec<ToolRegistration> {
        vec![self.install(
            READ_CONTAINER_VIEW,
            descriptor(
                READ_CONTAINER_VIEW,
                "Read one container's bounded L0 card and L1 child navigation.",
                read_container_view_input(),
                read_container_view_output(),
            ),
        )]
    }

    fn install(&self, capability_id: &'static str, descriptor: ToolDescriptor) -> ToolRegistration {
        let scoped = Arc::clone(&self.scoped);
        let principals = Arc::clone(&self.principals);
        let principal_tenants = Arc::clone(&self.principal_tenants);
        ToolRegistration::new(descriptor, move |responder| {
            let session: Weak<ConnectResponder> = Arc::downgrade(responder);
            let scoped = Arc::clone(&scoped);
            let principals = Arc::clone(&principals);
            let principal_tenants = Arc::clone(&principal_tenants);
            let handler: ToolHandler = Arc::new(move |arguments: Value| {
                let session = session.clone();
                let scoped = Arc::clone(&scoped);
                let principals = Arc::clone(&principals);
                let principal_tenants = Arc::clone(&principal_tenants);
                Box::pin(async move {
                    let peer_id = match authenticated_peer(&session) {
                        Ok(peer_id) => peer_id,
                        Err(reject) => return SpokeResult::Reject(reject),
                    };
                    let Some(session_id) = session
                        .upgrade()
                        .and_then(|responder| responder.session_id())
                    else {
                        return SpokeResult::Reject(not_admitted());
                    };
                    let principal = match principals(&peer_id) {
                        SpokeResult::Ok(principal) => principal,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    serve_knowledge(
                        capability_id,
                        &scoped,
                        &principal,
                        &principal_tenants,
                        &session_id,
                        arguments,
                    )
                    .await
                })
            });
            handler
        })
    }
}

/// Serve one knowledge tool call for an already authenticated peer.
async fn serve_knowledge(
    capability_id: &str,
    scoped: &ScopedKnowledge,
    principal: &Principal,
    principal_tenants: &BTreeMap<String, String>,
    session: &str,
    arguments: Value,
) -> SpokeResult<Value> {
    let arguments: ReadContainerViewArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let Some(tenant) = principal_tenants.get(principal.principal_id.as_str()) else {
        return SpokeResult::Reject(not_admitted());
    };
    match capability_id {
        READ_CONTAINER_VIEW => {
            let mut scope = crate::base_scope(arguments.scope_id);
            bind_caller(&mut scope, &principal.principal_id, tenant, session);
            // The wire entry runs the shared path-first and one-pass layer selection itself, so
            // the handler never selects ahead of the facade and never discards a selection.
            scoped
                .container_wire(
                    &scope,
                    arguments.collection.as_deref(),
                    &arguments.path,
                    &arguments.layers,
                    arguments.after,
                )
                .await
        }
        other => SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: format!("unknown mindcore tool {other}"),
            details: None,
        }),
    }
}

/// The one refusal a tool gives a caller with no admitted tenant or session: no target, no
/// capability and no principal is named.
fn not_admitted() -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::NotAuthorized,
        message: "the caller is not admitted to this Mind".into(),
        details: None,
    }
}

/// The container read names one Mind — there is no default — a container path and explicit
/// layers. `l2` is not advertised: a container has no leaf body.
fn read_container_view_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/read-container-view.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["scope_id", "path", "layers"],
        "properties": {
            "scope_id": {
                "type": "string",
                "minLength": 1,
                "description": "The admitted Mind whose collection the container lives in. \
                                Required: a caller with several Minds has no default."
            },
            "path": {
                "type": "string",
                "minLength": 1,
                "description": "The container's canonical path."
            },
            "collection": {
                "type": "string",
                "minLength": 1,
                "description": "An admitted collection within the scope's read set; omit for the \
                                Mind's primary collection."
            },
            "layers": {
                "type": "array",
                "minItems": 1,
                "uniqueItems": true,
                "items": { "type": "string", "enum": ["l0", "l1"] },
                "description": "Explicit layers: l0 is the derived card, l1 the bounded direct \
                                children. l2 is refused — a container has no leaf body."
            },
            "after": {
                "type": "object",
                "additionalProperties": false,
                "required": ["canonical_path", "entry_id"],
                "description": "The continuation a previous page returned; omit for the first page.",
                "properties": {
                    "canonical_path": { "type": "string" },
                    "entry_id": { "type": "string" }
                }
            }
        }
    })
}

fn read_container_view_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["layers"],
        "properties": {
            "layers": {
                "type": "array",
                "items": { "type": "string", "enum": ["l0", "l1"] },
                "description": "The layers this answer carries."
            },
            "card": {
                "type": "object",
                "description": "The container's derived L0 card, carrying node_kind \"collection\"; never a fabricated container \
                                version or an authorization fingerprint."
            },
            "children": {
                "type": "array",
                "items": { "type": "object" },
                "description": "Bounded direct children: node_kind (\"collection\" or \"document\"), id, canonical path, kind and version."
            },
            "truncated": { "type": "boolean" },
            "omitted": { "type": "integer", "minimum": 0 },
            "continuation": {
                "type": ["object", "null"],
                "description": "Both ordering fields of the last emitted child, or null."
            }
        }
    })
}

/// The wp2 tools over the write gate and the M23 qualified history.
///
/// Each one reuses the delivered entry rather than a second implementation: the receipt lookup,
/// the delete and the history read are `ScopedKnowledge`'s shared extension methods, and the frame
/// is `frame_tool`'s replay of `assemble_mind_frame`. The tools are advertised only on a composed
/// knowledge face, so a host that serves no knowledge never claims them.
pub(crate) struct ExtensionTools {
    port: Arc<MindKnowledgePort>,
    split: Arc<SplitKnowledgePort>,
    scoped: Arc<ScopedKnowledge>,
    repos: Arc<TenantRepos>,
    connection: ConnectionHandle,
    principals: MemoryAdmission,
    principal_tenants: Arc<BTreeMap<String, String>>,
    reflections: bool,
}

impl ExtensionTools {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        port: Arc<MindKnowledgePort>,
        split: Arc<SplitKnowledgePort>,
        repos: Arc<TenantRepos>,
        connection: ConnectionHandle,
        principals: MemoryAdmission,
        principal_tenants: Arc<BTreeMap<String, String>>,
        reflections: bool,
    ) -> Self {
        Self {
            // One entry per surface: history, delete and receipt carry no per-session issuance
            // state, so the tools and each session's standard face share one implementation.
            scoped: Arc::new(ScopedKnowledge::new(
                Arc::clone(&port),
                Arc::new(SessionNegotiation::new(Vec::new())),
            )),
            port,
            split,
            repos,
            connection,
            principals,
            principal_tenants,
            reflections,
        }
    }

    /// The six extension tools, advertised and installable.
    pub(crate) fn registrations(&self) -> Vec<ToolRegistration> {
        let advertised: [(&'static str, &'static str, Value, Value); 6] = [
            (
                KNOWLEDGE_WRITE_RECEIPT,
                "Resolve one of the caller's own document writes from its recorded receipt.",
                knowledge_write_receipt_input(),
                knowledge_write_receipt_output(),
            ),
            (
                DELETE_KNOWLEDGE_DOCUMENT,
                "Delete one document through the write gate and answer its tombstone.",
                delete_knowledge_document_input(),
                delete_knowledge_document_output(),
            ),
            (
                KNOWLEDGE_PUBLISH_BATCH,
                "Submit one declared document batch and answer its BatchReceipt.",
                knowledge_publish_batch_input(),
                knowledge_publish_batch_output(),
            ),
            (
                KNOWLEDGE_BATCH_IDENTITY,
                "Derive a document batch's item request ids and item_list_digest, so any peer can \
                 construct the carrier request without reimplementing the canonical form.",
                knowledge_batch_identity_input(),
                knowledge_batch_identity_output(),
            ),
            (
                KNOWLEDGE_HISTORY_GET,
                "Replay one document version inside the admitted read set.",
                knowledge_history_get_input(),
                knowledge_history_get_output(),
            ),
            (
                ASSEMBLE_MIND_FRAME,
                "Assemble the deterministic Mind frame from its complete replay request.",
                crate::frame_tool::input(),
                crate::frame_tool::output(),
            ),
        ];
        advertised
            .into_iter()
            .map(|(capability_id, description, input, output)| {
                self.install(
                    capability_id,
                    descriptor(capability_id, description, input, output),
                )
            })
            .collect()
    }

    fn install(&self, capability_id: &'static str, descriptor: ToolDescriptor) -> ToolRegistration {
        let port = Arc::clone(&self.port);
        let split = Arc::clone(&self.split);
        let scoped = Arc::clone(&self.scoped);
        let repos = Arc::clone(&self.repos);
        let connection = self.connection.clone();
        let principals = Arc::clone(&self.principals);
        let principal_tenants = Arc::clone(&self.principal_tenants);
        let reflections = self.reflections;
        ToolRegistration::new(descriptor, move |responder| {
            let session: Weak<ConnectResponder> = Arc::downgrade(responder);
            let port = Arc::clone(&port);
            let split = Arc::clone(&split);
            let scoped = Arc::clone(&scoped);
            let repos = Arc::clone(&repos);
            let connection = connection.clone();
            let principals = Arc::clone(&principals);
            let principal_tenants = Arc::clone(&principal_tenants);
            let handler: ToolHandler = Arc::new(move |arguments: Value| {
                let session = session.clone();
                let port = Arc::clone(&port);
                let split = Arc::clone(&split);
                let scoped = Arc::clone(&scoped);
                let repos = Arc::clone(&repos);
                let connection = connection.clone();
                let principals = Arc::clone(&principals);
                let principal_tenants = Arc::clone(&principal_tenants);
                Box::pin(async move {
                    let peer_id = match authenticated_peer(&session) {
                        Ok(peer_id) => peer_id,
                        Err(reject) => return SpokeResult::Reject(reject),
                    };
                    let principal = match principals(&peer_id) {
                        SpokeResult::Ok(principal) => principal,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    if capability_id == ASSEMBLE_MIND_FRAME {
                        return crate::frame_tool::assemble(
                            &principal,
                            &repos,
                            &connection,
                            reflections,
                            arguments,
                        )
                        .await;
                    }
                    if capability_id == KNOWLEDGE_BATCH_IDENTITY {
                        return serve_batch_identity(arguments).await;
                    }
                    let Some(session_id) = session
                        .upgrade()
                        .and_then(|responder| responder.session_id())
                    else {
                        return SpokeResult::Reject(not_admitted());
                    };
                    let Some(tenant) = principal_tenants
                        .get(principal.principal_id.as_str())
                        .cloned()
                    else {
                        return SpokeResult::Reject(not_admitted());
                    };
                    serve_extension(
                        capability_id,
                        &port,
                        &split,
                        &scoped,
                        &principal,
                        &tenant,
                        &session_id,
                        arguments,
                    )
                    .await
                })
            });
            handler
        })
    }
}

/// Serve one extension tool call for an already authenticated principal.
#[allow(clippy::too_many_arguments)]
async fn serve_extension(
    capability_id: &str,
    port: &MindKnowledgePort,
    split: &SplitKnowledgePort,
    scoped: &ScopedKnowledge,
    principal: &Principal,
    tenant: &str,
    session: &str,
    arguments: Value,
) -> SpokeResult<Value> {
    let scope = |scope_id: &str| {
        let mut scope = crate::base_scope(scope_id.to_string());
        bind_caller(&mut scope, &principal.principal_id, tenant, session);
        scope
    };
    match capability_id {
        KNOWLEDGE_WRITE_RECEIPT => {
            let arguments: ReceiptArguments = match decode(arguments) {
                Ok(arguments) => arguments,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            let scope = scope(&arguments.scope_id);
            let receipt = match scoped
                .write_receipt(&scope, &arguments.request_id, arguments.digest.as_deref())
                .await
            {
                SpokeResult::Ok(receipt) => receipt,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            SpokeResult::Ok(write_receipt_value(
                receipt,
                &arguments.request_id,
                arguments.digest.as_deref(),
            ))
        }
        DELETE_KNOWLEDGE_DOCUMENT => {
            let arguments: DeleteArguments = match decode(arguments) {
                Ok(arguments) => arguments,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            let scope = scope(&arguments.scope_id);
            match scoped
                .delete(
                    &scope,
                    &arguments.document_ref.document(),
                    &arguments.request_id,
                )
                .await
            {
                SpokeResult::Ok(deleted) => SpokeResult::Ok(deleted.to_value()),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            }
        }
        KNOWLEDGE_PUBLISH_BATCH => {
            let arguments: BatchArguments = match decode(arguments) {
                Ok(arguments) => arguments,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            let scope = scope(&arguments.scope_id);
            // The batch write's grant is the document put's, checked before the split runs.
            if let SpokeResult::Reject(reject) = port.batch_context(&scope).await {
                return SpokeResult::Reject(reject);
            }
            let identity = BatchIdentity {
                batch_id: arguments.batch_id,
                family: arguments.family,
                correction_round: arguments.correction_round,
            };
            let mut items = Vec::with_capacity(arguments.items.len());
            for item in &arguments.items {
                let request_id =
                    match identity.request_id(&arguments.scope_id, item.item_id.as_str()) {
                        SpokeResult::Ok(request_id) => request_id,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                if request_id != item.request_id {
                    return SpokeResult::Reject(SpokeReject {
                        code: SpokeRejectCode::InvalidInput,
                        message: format!(
                            "the declared request id for {} is not this identity's",
                            item.item_id
                        ),
                        details: Some(reason_details(batch::BATCH_IDENTITY_INVALID)),
                    });
                }
                let entry: KnowledgeEntry = match serde_json::from_value(item.entry.clone()) {
                    Ok(entry) => entry,
                    Err(error) => {
                        return SpokeResult::Reject(SpokeReject {
                            code: SpokeRejectCode::InvalidInput,
                            message: format!("the item's entry does not decode: {error}"),
                            details: None,
                        })
                    }
                };
                items.push(DocumentItem {
                    item_id: item.item_id.clone(),
                    entry,
                    collection: item.collection.as_deref(),
                    base: item.base,
                    bytes: item
                        .document
                        .as_ref()
                        .map(|document| document.clone().into_bytes()),
                });
            }
            // The carrier's declared list must be the list this tool would run: the digest names
            // the same bytes, so a peer cannot submit one list under another's digest.
            let declared = match batch::documents_declared_digest(&identity, &items) {
                SpokeResult::Ok(declared) => declared,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if declared != arguments.item_list_digest {
                return SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::IdempotencyConflict,
                    message: "the declared item list digest names another list".into(),
                    details: Some(reason_details(
                        crate::spoke::entry::intent::REQUEST_DIGEST_MISMATCH,
                    )),
                });
            }
            match batch::documents(
                split,
                &scope,
                &identity,
                &items,
                arguments.dependencies.as_ref(),
            )
            .await
            {
                SpokeResult::Ok(receipt) => match serde_json::to_value(&receipt) {
                    Ok(value) => SpokeResult::Ok(value),
                    Err(error) => SpokeResult::Reject(SpokeReject {
                        code: SpokeRejectCode::InternalError,
                        message: format!("the batch receipt could not encode: {error}"),
                        details: None,
                    }),
                },
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            }
        }
        KNOWLEDGE_HISTORY_GET => {
            let arguments: HistoryArguments = match decode(arguments) {
                Ok(arguments) => arguments,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            let scope = scope(&arguments.scope_id);
            let document = arguments.document_ref.document();
            scoped.history(&scope, &document, arguments.revision).await
        }
        other => SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: format!("unknown mindcore tool {other}"),
            details: None,
        }),
    }
}

/// Derive the carrier fields a peer would otherwise have to reimplement: each item's request id and
/// the declared `item_list_digest` over the submitted document list. Pure: no tenant, grant or
/// storage is read.
async fn serve_batch_identity(arguments: Value) -> SpokeResult<Value> {
    let arguments: BatchIdentityArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let identity = BatchIdentity {
        batch_id: arguments.batch_id,
        family: arguments.family,
        correction_round: arguments.correction_round,
    };
    let mut items = Vec::with_capacity(arguments.items.len());
    let mut derived = Vec::with_capacity(arguments.items.len());
    for item in &arguments.items {
        let request_id = match identity.request_id(&arguments.scope_id, item.item_id.as_str()) {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entry: KnowledgeEntry = match serde_json::from_value(item.entry.clone()) {
            Ok(entry) => entry,
            Err(error) => {
                return SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::InvalidInput,
                    message: format!("the item's entry does not decode: {error}"),
                    details: None,
                })
            }
        };
        derived.push(json!({
            "item_id": item.item_id,
            "request_id": request_id,
        }));
        items.push(DocumentItem {
            item_id: item.item_id.clone(),
            entry,
            collection: item.collection.as_deref(),
            base: item.base,
            bytes: item
                .document
                .as_ref()
                .map(|document| document.clone().into_bytes()),
        });
    }
    let item_list_digest = match batch::documents_declared_digest(&identity, &items) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    SpokeResult::Ok(json!({
        "batch_id": identity.batch_id,
        "family": identity.family.name(),
        "correction_round": identity.correction_round,
        "items": derived,
        "item_list_digest": item_list_digest,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchIdentityArguments {
    scope_id: String,
    batch_id: String,
    family: Family,
    #[serde(default)]
    correction_round: u32,
    items: Vec<BatchIdentityItemArguments>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchIdentityItemArguments {
    item_id: String,
    entry: Value,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    base: Option<u64>,
    #[serde(default)]
    document: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptArguments {
    scope_id: String,
    request_id: String,
    #[serde(default)]
    digest: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DeleteArguments {
    scope_id: String,
    document_ref: DocumentRefArgument,
    request_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryArguments {
    scope_id: String,
    document_ref: DocumentRefArgument,
    revision: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DocumentRefArgument {
    collection: String,
    entry_id: String,
}

impl DocumentRefArgument {
    fn document(&self) -> mindcore_spi::knowledge::DocumentRef {
        mindcore_spi::knowledge::DocumentRef {
            collection: self.collection.clone(),
            entry_id: self.entry_id.clone(),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchArguments {
    scope_id: String,
    batch_id: String,
    family: Family,
    #[serde(default)]
    correction_round: u32,
    items: Vec<BatchItemArguments>,
    item_list_digest: String,
    #[serde(default)]
    dependencies: Option<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BatchItemArguments {
    item_id: String,
    request_id: String,
    entry: Value,
    #[serde(default)]
    collection: Option<String>,
    #[serde(default)]
    base: Option<u64>,
    /// The document bytes; omission is a delete, as on the single-item face.
    #[serde(default)]
    document: Option<String>,
}

fn knowledge_write_receipt_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/knowledge-write-receipt.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["scope_id", "request_id"],
        "properties": {
            "scope_id": {
                "type": "string",
                "minLength": 1,
                "description": "The admitted Mind the write targeted. Required: a caller with \
                                several Minds has no default."
            },
            "request_id": {
                "type": "string",
                "minLength": 1,
                "description": "The request id the write carried."
            },
            "digest": {
                "type": "string",
                "minLength": 1,
                "description": "Optional. The request digest the write carried; another digest \
                                on the same id is IDEMPOTENCY_CONFLICT. Omit it to resolve a \
                                dropped response, whose digest the peer may not have received."
            }
        }
    })
}

fn knowledge_write_receipt_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["request_id", "state", "outcomes"],
        "properties": {
            "request_id": { "type": "string" },
            "digest": {
                "type": "string",
                "description": "The caller's request digest, present only when the request \
                                supplied one."
            },
            "state": {
                "type": "string",
                "enum": ["committed", "incomplete", "in_flight", "unknown"],
                "description": "The decider's state; `unknown` is the only state in which a \
                                resend is safe."
            },
            "outcomes": {
                "type": "array",
                "items": { "type": "object" },
                "description": "Per-target publication results for the two terminal states."
            }
        }
    })
}

fn delete_knowledge_document_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/delete-knowledge-document.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["scope_id", "document_ref", "request_id"],
        "properties": {
            "scope_id": {
                "type": "string",
                "minLength": 1,
                "description": "The admitted Mind whose collection the document lives in."
            },
            "document_ref": {
                "type": "object",
                "additionalProperties": false,
                "required": ["collection", "entry_id"],
                "properties": {
                    "collection": { "type": "string", "minLength": 1 },
                    "entry_id": { "type": "string", "minLength": 1 }
                }
            },
            "request_id": {
                "type": "string",
                "minLength": 1,
                "description": "The delete's intent key; a repeated id with another target is \
                                IDEMPOTENCY_CONFLICT and a lost response replays from it."
            }
        }
    })
}

fn delete_knowledge_document_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "collection", "entry_id", "revision", "status", "canonical_name", "sections"
        ],
        "properties": {
            "collection": { "type": "string" },
            "entry_id": { "type": "string" },
            "revision": { "type": "integer", "minimum": 1 },
            "status": { "type": "string", "enum": ["deleted"] },
            "canonical_name": { "type": "string" },
            "sections": { "type": "array", "maxItems": 0 }
        }
    })
}

fn knowledge_publish_batch_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/knowledge-publish-batch.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": [
            "scope_id", "batch_id", "family", "items", "item_list_digest"
        ],
        "properties": {
            "scope_id": {
                "type": "string",
                "minLength": 1,
                "description": "The admitted Mind the batch writes."
            },
            "batch_id": {
                "type": "string",
                "minLength": 1,
                "description": "The caller's batch token, 1 to 128 bytes."
            },
            "family": {
                "type": "string",
                "enum": ["documents"],
                "description": "The peer batch carrier carries the document batch; the other \
                                families take the single-item face."
            },
            "correction_round": {
                "type": "integer",
                "minimum": 0,
                "description": "0 for the first production of a set; part of the identity."
            },
            "items": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_id", "request_id", "entry"],
                    "properties": {
                        "item_id": { "type": "string", "minLength": 1 },
                        "request_id": {
                            "type": "string",
                            "description": "The item's derived request id \
                                            (b.<digest>); it must be this identity's."
                        },
                        "entry": {
                            "type": "object",
                            "additionalProperties": true,
                            "description": "A SPOKE KnowledgeEntry of type spec."
                        },
                        "collection": { "type": "string" },
                        "base": { "type": "integer", "minimum": 1 },
                        "document": {
                            "type": "string",
                            "description": "The document bytes; omit to delete the item."
                        }
                    }
                }
            },
            "item_list_digest": {
                "type": "string",
                "description": "The declared list digest; another digest on the same list is \
                                IDEMPOTENCY_CONFLICT."
            },
            "dependencies": {
                "type": ["object", "null"],
                "description": "The declared version fence, as on the single-item put."
            }
        }
    })
}

fn knowledge_publish_batch_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "batch_id", "family", "mode", "n", "item_list_digest", "correction_round",
            "committed", "incomplete", "skipped", "state"
        ],
        "properties": {
            "batch_id": { "type": "string" },
            "family": { "type": "string", "enum": ["documents"] },
            "mode": { "type": "string", "enum": ["gate", "sequential"] },
            "n": { "type": "integer", "minimum": 1 },
            "item_list_digest": { "type": "string" },
            "correction_round": { "type": "integer", "minimum": 0 },
            "committed": {
                "type": "array",
                "items": { "type": "object" }
            },
            "incomplete": {
                "type": "array",
                "items": { "type": "object" }
            },
            "skipped": {
                "type": "array",
                "items": { "type": "object" }
            },
            "state": {
                "type": "string",
                "enum": ["committed", "in_flight", "incomplete", "unknown"]
            }
        }
    })
}

fn knowledge_batch_identity_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/knowledge-batch-identity.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["scope_id", "batch_id", "family", "items"],
        "properties": {
            "scope_id": { "type": "string", "minLength": 1 },
            "batch_id": { "type": "string", "minLength": 1 },
            "family": { "type": "string", "enum": ["documents"] },
            "correction_round": { "type": "integer", "minimum": 0 },
            "items": {
                "type": "array",
                "minItems": 1,
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_id", "entry"],
                    "properties": {
                        "item_id": { "type": "string", "minLength": 1 },
                        "entry": { "type": "object", "additionalProperties": true },
                        "collection": { "type": "string" },
                        "base": { "type": "integer", "minimum": 1 },
                        "document": { "type": "string" }
                    }
                }
            }
        }
    })
}

fn knowledge_batch_identity_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "batch_id", "family", "correction_round", "items", "item_list_digest"
        ],
        "properties": {
            "batch_id": { "type": "string" },
            "family": { "type": "string", "enum": ["documents"] },
            "correction_round": { "type": "integer", "minimum": 0 },
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["item_id", "request_id"],
                    "properties": {
                        "item_id": { "type": "string" },
                        "request_id": {
                            "type": "string",
                            "description": "b. + 64 lowercase hex."
                        }
                    }
                }
            },
            "item_list_digest": { "type": "string" }
        }
    })
}

fn knowledge_history_get_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/knowledge-history-get.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["scope_id", "document_ref", "revision"],
        "properties": {
            "scope_id": {
                "type": "string",
                "minLength": 1,
                "description": "The validated Mind scope; a missing scope is refused, never \
                                inferred from the collection or the path."
            },
            "document_ref": {
                "type": "object",
                "additionalProperties": false,
                "required": ["collection", "entry_id"],
                "properties": {
                    "collection": { "type": "string", "minLength": 1 },
                    "entry_id": { "type": "string", "minLength": 1 }
                }
            },
            "revision": { "type": "integer", "minimum": 1 }
        }
    })
}

fn knowledge_history_get_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "entity_id", "entity_kind", "collection", "revision", "deleted", "bytes"
        ],
        "properties": {
            "entity_id": { "type": "string" },
            "entity_kind": { "type": "string", "enum": ["knowledge_entry"] },
            "collection": { "type": "string" },
            "revision": { "type": "integer", "minimum": 1 },
            "deleted": {
                "type": "boolean",
                "description": "True when the replayed version is a tombstone."
            },
            "bytes": {
                "type": "string",
                "description": "The replayed version's exact text; empty for a tombstone."
            }
        }
    })
}

/// The authenticated peer of the session a handler was installed on.
///
/// The session is held weakly, so a handler serves its session without extending its lifetime; a
/// handler bound to one session must not be installed on another, so an upgraded session that
/// carries no peer is the terminal refusal rather than a call resolved against another caller.
fn authenticated_peer(session: &Weak<ConnectResponder>) -> Result<String, SpokeReject> {
    match session
        .upgrade()
        .and_then(|responder| responder.remote_peer_id())
    {
        Some(peer_id) => Ok(peer_id),
        None => Err(SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: "the responder session carries no authenticated peer".into(),
            details: None,
        }),
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve(
    workflows: Arc<dyn MindWorkflows>,
    principals: MemoryAdmission,
    providers: MindProviders,
    services: HostServices,
    connection: ConnectionHandle,
    served_mind: Option<ServedMindContext>,
    capability_id: &str,
    peer_id: &str,
    arguments: Value,
) -> SpokeResult<Value> {
    let principal = match principals(peer_id) {
        SpokeResult::Ok(principal) => principal,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match capability_id {
        RECALL_CONTEXT => {
            recall_context(&*workflows, &principal, arguments, &providers, &services).await
        }
        ABSORB => absorb(&*workflows, &principal, arguments, &providers, &services).await,
        ABSORB_PENDING => {
            absorb_pending_handler(&principal, arguments, &providers, served_mind.as_ref()).await
        }
        CONSOLIDATE => {
            consolidate_handler(&principal, arguments, &providers, served_mind.as_ref()).await
        }
        DELIBERATE => {
            deliberate(
                &*workflows,
                &principal,
                arguments,
                &providers,
                &services,
                &connection,
            )
            .await
        }
        READ_COGNITION => read_cognition(&principal, arguments, &connection).await,
        other => SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: format!("unknown mindcore tool {other}"),
            details: None,
        }),
    }
}

async fn recall_context(
    workflows: &dyn MindWorkflows,
    principal: &Principal,
    arguments: Value,
    providers: &MindProviders,
    services: &HostServices,
) -> SpokeResult<Value> {
    let arguments: RecallArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let caps = providers.capabilities(services);
    match workflows
        .recall_context(principal, &arguments.request, arguments.max_tokens, &caps)
        .await
    {
        Ok(ContextPack {
            records,
            knowledge,
            tokens_used,
        }) => SpokeResult::Ok(json!({
            "records": records,
            "knowledge": knowledge,
            "tokens_used": tokens_used,
        })),
        Err(error) => SpokeResult::Reject(workflow_reject(error)),
    }
}

async fn absorb(
    workflows: &dyn MindWorkflows,
    principal: &Principal,
    arguments: Value,
    providers: &MindProviders,
    services: &HostServices,
) -> SpokeResult<Value> {
    let arguments: AbsorbArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let caps = providers.capabilities(services);
    match workflows
        .absorb(
            principal,
            &arguments.request,
            providers.lens.as_deref(),
            &caps,
        )
        .await
    {
        Ok(outcomes) => SpokeResult::Ok(Value::Array(
            outcomes.into_iter().map(absorb_outcome).collect(),
        )),
        Err(error) => SpokeResult::Reject(workflow_reject(error)),
    }
}

/// The stable refusal when a self-loop tool is called on a `WorkflowTools` without a served Mind.
fn served_mind_unavailable() -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "the served Mind context is unavailable".into(),
        details: None,
    }
}

/// Open the served Mind handle over the served context with the surface's providers and publisher.
async fn open_served_mind(
    principal: &Principal,
    space_id: &str,
    providers: &MindProviders,
    context: &ServedMindContext,
) -> SpokeResult<Mind> {
    let principal = principal.clone();
    let providers = providers.clone();
    let store = Arc::clone(&context.store);
    let repos = Arc::clone(&context.repos);
    let publish = Arc::clone(&context.publish);
    match Mind::open_authenticated(&store, principal, space_id, &repos).await {
        SpokeResult::Ok(mind) => SpokeResult::Ok(
            mind.with_providers(providers)
                .with_journal_publisher(move |targets| publish(targets)),
        ),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// `tools.mindcore.absorb_pending`: delegate to `Mind::absorb_pending` over the served Mind.
async fn absorb_pending_handler(
    principal: &Principal,
    arguments: Value,
    providers: &MindProviders,
    served_mind: Option<&ServedMindContext>,
) -> SpokeResult<Value> {
    let arguments: AbsorbPendingArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let Some(context) = served_mind else {
        return SpokeResult::Reject(served_mind_unavailable());
    };
    let mind = match open_served_mind(principal, &arguments.space_id, providers, context).await {
        SpokeResult::Ok(mind) => mind,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let request = AbsorbPendingRequest {
        subject_id: arguments.subject_id.as_str(),
        context: arguments.context.as_deref(),
        max_candidates: arguments.max_candidates,
        idempotency_key: arguments.idempotency_key.as_str(),
        cursor: arguments.cursor.as_deref(),
        skip_escalated: arguments.skip_escalated,
    };
    match mind.absorb_pending(&request).await {
        SpokeResult::Ok(report) => SpokeResult::Ok(absorb_pending_report(report)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// `tools.mindcore.consolidate`: delegate to `Mind::consolidate` over the served Mind.
async fn consolidate_handler(
    principal: &Principal,
    arguments: Value,
    providers: &MindProviders,
    served_mind: Option<&ServedMindContext>,
) -> SpokeResult<Value> {
    let arguments: ConsolidateArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let Some(context) = served_mind else {
        return SpokeResult::Reject(served_mind_unavailable());
    };
    let mind = match open_served_mind(principal, &arguments.space_id, providers, context).await {
        SpokeResult::Ok(mind) => mind,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let request = ConsolidateRequest {
        subject_id: arguments.subject_id.as_str(),
        context: arguments.context.as_deref(),
        max_records: arguments.max_records,
        target: arguments.target,
        idempotency_key: arguments.idempotency_key.as_str(),
        cursor: arguments.cursor.as_deref(),
    };
    match mind.consolidate(&request).await {
        SpokeResult::Ok(report) => match serde_json::to_value(&report) {
            Ok(value) => SpokeResult::Ok(value),
            Err(error) => SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::InternalError,
                message: format!("the consolidate report does not serialize: {error}"),
                details: None,
            }),
        },
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The absorb-pending report as the tool's closed result shape.
fn absorb_pending_report(report: AbsorbPendingReport) -> Value {
    let items: Vec<Value> = report
        .items
        .into_iter()
        .map(|item| {
            let mut value = absorb_outcome(item.outcome);
            if let Some(escalation) = item.escalation {
                let mut escalation_value = json!({
                    "candidate_id": escalation.candidate_id,
                    "rationale": escalation.rationale,
                });
                if !escalation.cited_record_ids.is_empty() {
                    escalation_value["cited_record_ids"] = json!(escalation.cited_record_ids);
                }
                value["escalation"] = escalation_value;
            }
            value
        })
        .collect();
    json!({
        "items": items,
        "has_more": report.has_more,
        "next_cursor": report.next_cursor,
    })
}

/// The longest budget a client may hold this tool for. `deliberate` answers at this ceiling, so no
/// client can keep an admission worker (and the responder session behind it) busy past it, and the
/// advertised `timeout_ms` maximum is this same number.
#[cfg(feature = "deliberation")]
const MAX_DELIBERATE_BUDGET_MS: u64 = 60_000;

/// The budget the workflow still has after `spent`: a pre-check that consumed the request's
/// deadline leaves `None`, and a zero remainder is spent rather than an empty allowance.
fn remaining_budget(budget: Duration, spent: Duration) -> Option<Duration> {
    budget.checked_sub(spent).filter(|left| !left.is_zero())
}

/// Wait `left` on the host's own clock for `work`, dropping it at the deadline: the runtime-free
/// replacement for a timed await. `None` is the deadline, never the work's own answer.
async fn within<T>(
    timer: &dyn mindcore_spi::Timer,
    left: Duration,
    work: impl Future<Output = T>,
) -> Option<T> {
    let mut work = Box::pin(work);
    let mut delay = timer.sleep(left);
    poll_fn(move |cx| {
        if let Poll::Ready(output) = work.as_mut().poll(cx) {
            return Poll::Ready(Some(output));
        }
        if delay.poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        Poll::Pending
    })
    .await
}

/// Test-only: the one space whose admission panics on the worker, so the failure channel is
/// exercised without a store fault.
#[cfg(test)]
const PANICKING_SPACE: &str = "spc_panic";

/// The admitted carrier a deliberate write binds to, read on the host's worker rather than on the
/// awaiting caller.
///
/// Submitting the whole admission — its lease and its transaction — to the host's blocking seam
/// keeps it outliving a caller timeout: the timeout stops only this wait, while the guard is
/// completed on the worker. A guard dropped mid-transaction would quarantine the host's shared
/// store and every later workflow tool on the same route would refuse.
///
/// A worker that never answered would read as that deadline, so its answer is unconditional: an
/// unwind — which is how the lease and guard code signal state it cannot prove — and a thread the
/// host refused both answer this invocation with their own typed refusal.
async fn admitted_carrier_on_host(
    connection: &ConnectionHandle,
    principal_id: &str,
    space_id: &str,
) -> Result<String, SpokeReject> {
    let connection = connection.clone();
    let principal_id = principal_id.to_owned();
    let space_id = space_id.to_owned();
    // A deadline-bound serving admission is a short SQL read and rollback, never provider work
    // that needs the host's ambient runtime. One plain thread owns it for every composition — a
    // bare host, an inline worker with a host executor, or a mixed one — so a held store can never
    // hold the caller past its deadline: a timeout drops that wait, never the transaction the
    // worker is completing itself.
    let answer = Arc::new(AdmissionAnswer::default());
    let worker = Arc::clone(&answer);
    let started = std::thread::Builder::new()
        .name("mindcore-admit".into())
        .spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                #[cfg(test)]
                if space_id == PANICKING_SPACE {
                    panic!("the admission worker panics on the test's own space");
                }
                LocalExecutor::run(crate::spoke::admitted_carrier_entry(
                    &connection,
                    &principal_id,
                    &space_id,
                ))
            }))
            .unwrap_or_else(|_| Err(admission_panicked()));
            worker.send(outcome);
        });
    if let Err(error) = started {
        return Err(admission_worker_refused(&error));
    }
    answer.recv().await
}

/// The worker unwound before it answered. The lease code signals its state by unwinding, so the
/// admission's own outcome is unknown — answered as uncertain, never as the retryable deadline a
/// caller would read as "the store is merely slow" and repeat against a quarantined connection.
fn admission_panicked() -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::OutcomeUncertain,
        message: "the admission worker did not answer; the store's state is unknown".into(),
        details: Some(Map::from_iter([
            ("kind".to_string(), json!("admission_worker_panicked")),
            ("retry_class".to_string(), json!("uncertain")),
        ])),
    }
}

/// The host refused the worker a thread before the admission started: nothing was read and nothing
/// is pending, so this is the terminal internal refusal and the handler itself never panics.
fn admission_worker_refused(error: &std::io::Error) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: format!("the admission worker could not start: {error}"),
        details: Some(Map::from_iter([(
            "kind".to_string(),
            json!("admission_worker_unavailable"),
        )])),
    }
}

/// One admission worker's answer, woken into the caller's task.
struct AdmissionAnswer<T> {
    state: Mutex<AdmissionAnswerState<T>>,
}

struct AdmissionAnswerState<T> {
    value: Option<T>,
    waiter: Option<std::task::Waker>,
}

impl<T> Default for AdmissionAnswer<T> {
    fn default() -> Self {
        Self {
            state: Mutex::new(AdmissionAnswerState {
                value: None,
                waiter: None,
            }),
        }
    }
}

impl<T> AdmissionAnswer<T> {
    fn send(&self, value: T) {
        let waiter = {
            let mut state = self.state.lock().expect("the admission answer");
            state.value = Some(value);
            state.waiter.take()
        };
        if let Some(waiter) = waiter {
            waiter.wake();
        }
    }

    async fn recv(&self) -> T {
        poll_fn(|cx| {
            let mut state = self.state.lock().expect("the admission answer");
            if let Some(value) = state.value.take() {
                return Poll::Ready(value);
            }
            state.waiter = Some(cx.waker().clone());
            Poll::Pending
        })
        .await
    }
}

#[cfg(feature = "deliberation")]
async fn deliberate(
    workflows: &dyn MindWorkflows,
    principal: &Principal,
    arguments: Value,
    providers: &MindProviders,
    services: &HostServices,
    connection: &ConnectionHandle,
) -> SpokeResult<Value> {
    let arguments: DeliberateArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    // The caller's value is a request, not the wait: a budget above the ceiling is clamped to it,
    // so no client can pin this invocation's worker for longer than the advertised maximum.
    let budget = Duration::from_millis(
        arguments
            .timeout_ms
            .get()
            .min(MAX_DELIBERATE_BUDGET_MS as usize) as u64,
    );
    let started = Instant::now();
    let carrier_entry_id = match within(
        services.timer(),
        budget,
        admitted_carrier_on_host(connection, &principal.principal_id, &arguments.space_id),
    )
    .await
    {
        Some(Ok(carrier_entry_id)) => carrier_entry_id,
        Some(Err(reject)) => return SpokeResult::Reject(reject),
        None => return SpokeResult::Reject(workflow_retryable("deadline_exceeded")),
    };
    let Some(timeout) = remaining_budget(budget, started.elapsed()) else {
        return SpokeResult::Reject(workflow_retryable("deadline_exceeded"));
    };
    let holder: CognitionReference = match serde_json::from_value(json!({
        "kind": "knowledge_entry",
        "namespace": "mindcore",
        "id": carrier_entry_id,
    })) {
        Ok(holder) => holder,
        Err(error) => {
            return SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::InternalError,
                message: format!("the carrier reference does not decode: {error}"),
                details: None,
            })
        }
    };
    let evidence: Vec<Evidence<'_>> = arguments
        .evidence
        .iter()
        .map(|evidence| Evidence {
            id: evidence.id.as_str(),
            text: evidence.text.as_str(),
        })
        .collect();
    let request = DeliberateRequest {
        space_id: &arguments.space_id,
        subject_id: Some(&arguments.subject_id),
        assessment_context_id: None,
        holder: &holder,
        target: &arguments.target,
        evidence: &evidence,
        timeout,
    };
    let caps = providers.capabilities(services);
    match workflows
        .deliberate(principal, request, providers.lens.as_deref(), &caps)
        .await
    {
        Ok(outcome) => SpokeResult::Ok(deliberate_outcome(outcome)),
        Err(error) => SpokeResult::Reject(workflow_reject(error)),
    }
}

/// `tools.mindcore.read_cognition`: one admitted Mind's judgment, read in one transaction.
///
/// [`MemoryAdapter::read_cognition`] runs admission before any read — the caller's own grant
/// rows and the registry row in this transaction — so an unadmitted caller learns nothing about
/// whether the Mind exists, and a granted one gets `{carrier_revision, records, mind_state}`.
/// A carrier holding no record yet answers `records: []` and a null `mind_state`.
async fn read_cognition(
    principal: &Principal,
    arguments: Value,
    connection: &ConnectionHandle,
) -> SpokeResult<Value> {
    let arguments: ReadCognitionArguments = match decode(arguments) {
        Ok(arguments) => arguments,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let begin = |error: &dyn std::fmt::Display| {
        SpokeResult::Reject(SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: format!("the cognition read could not begin: {error}"),
            details: None,
        })
    };
    // The shared guard owns the read's terminal: it rolls back on the way out, and a rollback the
    // database did not answer quarantines the lease instead of serving it again.
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(error) => return begin(&error),
    };
    let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
        Ok(transaction) => transaction,
        Err(error) => return begin(&error),
    };
    let cognition =
        MemoryAdapter::read_cognition(&mut transaction, principal, &arguments.space_id).await;
    let _ = transaction.rollback().await;
    match cognition {
        Ok(cognition) => SpokeResult::Ok(json!({
            "carrier_revision": cognition.carrier_revision,
            "records": cognition.records,
            "mind_state": cognition.mind_state,
        })),
        Err(reject) => SpokeResult::Reject(reject),
    }
}

fn absorb_outcome(outcome: AbsorbCandidateOutcome) -> Value {
    match outcome {
        AbsorbCandidateOutcome::Pending { candidate_id } => {
            json!({ "status": "pending", "candidate_id": candidate_id })
        }
        AbsorbCandidateOutcome::Dropped { candidate_id } => {
            json!({ "status": "dropped", "candidate_id": candidate_id })
        }
        AbsorbCandidateOutcome::Settled {
            candidate_id,
            record_ids,
        } => json!({
            "status": "settled",
            "candidate_id": candidate_id,
            "record_ids": record_ids,
        }),
    }
}

#[cfg(feature = "deliberation")]
fn deliberate_outcome(outcome: DeliberateOutcome) -> Value {
    match outcome {
        DeliberateOutcome::NoChange { verdict, judgment } => {
            json!({ "status": "no_change", "verdict": verdict, "judgment": judgment })
        }
        DeliberateOutcome::NeedsReview {
            verdict,
            draft,
            judgment,
        } => json!({
            "status": "needs_review",
            "verdict": verdict,
            "draft": draft,
            "judgment": judgment,
        }),
        DeliberateOutcome::Settled {
            verdict,
            record,
            mind_state_version,
            judgment,
        } => json!({
            "status": "settled",
            "verdict": verdict,
            "record": record,
            "mind_state_version": mind_state_version,
            "judgment": judgment,
        }),
    }
}

fn reason_details(reason: &str) -> Map<String, Value> {
    Map::from_iter([("reason".to_string(), Value::String(reason.to_string()))])
}

fn decode<T: DeserializeOwned>(arguments: Value) -> Result<T, SpokeReject> {
    serde_json::from_value(arguments).map_err(|error| SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: format!("invalid tool arguments: {error}"),
        details: None,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallArguments {
    request: MemoryRecallRequest,
    max_tokens: NonZeroUsize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AbsorbArguments {
    request: MemoryCaptureRequest,
}

/// The default page size of the self-loop tools, matching the SPI request defaults.
fn default_max_batch() -> usize {
    32
}

fn default_consolidate_target() -> ConsolidateTarget {
    ConsolidateTarget::Both
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AbsorbPendingArguments {
    space_id: String,
    subject_id: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default = "default_max_batch")]
    max_candidates: usize,
    idempotency_key: String,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    skip_escalated: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConsolidateArguments {
    space_id: String,
    subject_id: String,
    #[serde(default)]
    context: Option<String>,
    #[serde(default = "default_max_batch")]
    max_records: usize,
    #[serde(default = "default_consolidate_target")]
    target: ConsolidateTarget,
    idempotency_key: String,
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(feature = "deliberation")]
struct DeliberateArguments {
    space_id: String,
    subject_id: String,
    target: CognitionTarget,
    evidence: Vec<EvidenceArgument>,
    timeout_ms: NonZeroUsize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
#[cfg(feature = "deliberation")]
struct EvidenceArgument {
    id: String,
    text: String,
}

/// The cognition read names one Mind and nothing else: the carrier and its revision come from
/// the registry row, never from the caller.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadCognitionArguments {
    space_id: String,
}

/// The container read names one Mind — there is no default — a container path and its layers, and
/// optionally the continuation a previous page returned.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadContainerViewArguments {
    scope_id: String,
    path: String,
    layers: Vec<String>,
    #[serde(default)]
    after: Option<ContainerAfter>,
    /// An admitted shared collection to read; the Mind's primary collection is the default.
    #[serde(default)]
    collection: Option<String>,
}

fn descriptor(
    capability_id: &str,
    description: &str,
    input: Value,
    output: Value,
) -> ToolDescriptor {
    serde_json::from_value(json!({
        "schema_version": 1,
        "capability_id": capability_id,
        "op": capability_id,
        "description": description,
        "input": input,
        "output": output,
    }))
    .expect("the static mindcore tool descriptor matches the schema")
}

/// The served argument shapes. This one, [`absorb_input`] and [`deliberate_input`] each build a
/// self-contained draft-07 subschema — own `$id`, so its local `#/definitions/…` resolve inside a
/// manifest — mirroring the pinned `spoke-schemas` request DTOs the handler decodes. A client that
/// only reads the manifest can build a valid call; the mapping tests pin each shape against the
/// DTO. The cognition shapes are too large to restate by hand, so [`absorb_input`] and
/// [`deliberate_input`] splice the pinned document's definitions in.
fn recall_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/recall-context.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["request", "max_tokens"],
        "properties": {
            "request": {
                "type": "object",
                "additionalProperties": false,
                "required": ["space_id", "subject_id", "selection", "budget"],
                "description": "A SPOKE MemoryRecallRequest. `cognition_filter` is refused by this \
                                provider, so it is not advertised.",
                "properties": {
                    "space_id": { "type": "string", "minLength": 1 },
                    "subject_id": { "type": "string", "minLength": 1 },
                    "selection": { "$ref": "#/definitions/read_selection" },
                    "filter": { "$ref": "#/definitions/provenance_filter" },
                    "query": {
                        "type": "string",
                        "description": "Ranking hint only; never an authorization input.",
                    },
                    "budget": { "$ref": "#/definitions/budget" },
                    "cursor": { "type": "string", "minLength": 1 },
                    "extensions": { "$ref": "#/definitions/extension_map" },
                },
            },
            "max_tokens": { "type": "integer", "minimum": 1 },
        },
        "definitions": {
            "read_selection": {
                "description": "Placement selection (§6.12): one closed variant per mode.",
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["mode"],
                        "properties": { "mode": { "const": "subject_all" } },
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["mode"],
                        "properties": { "mode": { "const": "shared_only" } },
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["mode", "context_ids"],
                        "properties": {
                            "mode": { "const": "selected_contexts" },
                            "context_ids": {
                                "type": "array",
                                "minItems": 1,
                                "items": { "type": "string" },
                            },
                            "include_shared": { "type": "boolean" },
                        },
                    },
                ],
            },
            "provenance_filter": {
                "type": "object",
                "additionalProperties": false,
                "required": ["source_context_ids"],
                "properties": {
                    "source_context_ids": {
                        "type": "array",
                        "minItems": 1,
                        "items": { "type": "string" },
                    },
                },
            },
            "budget": {
                "type": "object",
                "additionalProperties": false,
                "required": ["max_items"],
                "properties": {
                    "max_items": { "type": "integer", "minimum": 1 },
                    "max_bytes": { "type": "integer", "minimum": 1 },
                },
            },
            "extension_map": {
                "type": "object",
                "propertyNames": { "pattern": "^[a-z][a-z0-9_-]*$" },
                "additionalProperties": { "type": "object" },
            },
        },
    })
}

fn recall_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["records", "knowledge", "tokens_used"],
        "properties": {
            "records": { "type": "array", "items": { "type": "object" } },
            "knowledge": { "type": "array", "items": { "type": "object" } },
            "tokens_used": { "type": "integer", "minimum": 0 },
        },
    })
}

/// The pinned `spoke-schemas` cognition document, verbatim from spoke commit `470e7ad`,
/// `schemas/data/cognition.schema.json` — the source that crate was generated from.
const COGNITION_SCHEMA: &str = include_str!("schemas/cognition.schema.json");
/// The same commit's `schemas/common/common.schema.json`; only the definitions the cognition
/// document names are spliced.
const COMMON_SCHEMA: &str = include_str!("schemas/common.schema.json");
/// Upstream `$ref` prefixes of the pinned documents; every reference uses one of them.
const COGNITION_REFERENCE: &str =
    "https://spoke42.invalid/schemas/data/cognition.schema.json#/definitions/";
const COMMON_REFERENCE: &str =
    "https://spoke42.invalid/schemas/common/common.schema.json#/definitions/";

/// The pinned definitions `roots` name, closed over every definition they reference, as an
/// advertised subschema's flat `definitions`.
///
/// Two mechanical rewrites keep the advertised manifest self-contained, and the mapping tests hold
/// every descriptor to both: absolute `$ref`s become local, and every object states its
/// `additionalProperties`, so openness is never an omission a client must guess at. Only the
/// definitions the roots reach are spliced, so one advertised document carries no unused pinned
/// shape.
fn cognition_definitions(roots: &[&str]) -> Map<String, Value> {
    let pinned: Value =
        serde_json::from_str(COGNITION_SCHEMA).expect("the pinned cognition schema parses");
    let common: Value =
        serde_json::from_str(COMMON_SCHEMA).expect("the pinned common schema parses");

    let mut record = pinned
        .as_object()
        .expect("the pinned cognition schema is an object")
        .clone();
    let mut definitions = record
        .remove("definitions")
        .and_then(|definitions| definitions.as_object().cloned())
        .expect("the pinned cognition schema declares its definitions");
    record.remove("$id");
    record.remove("$schema");
    definitions.insert("cognition_record".to_string(), Value::Object(record));

    let common = common["definitions"]
        .as_object()
        .expect("the pinned common schema declares its definitions");
    for name in ["ExtensionMap", "ForkId", "OpaqueJson", "Timestamp"] {
        definitions.insert(
            name.to_string(),
            common
                .get(name)
                .unwrap_or_else(|| panic!("the pinned common schema defines {name}"))
                .clone(),
        );
    }

    for definition in definitions.values_mut() {
        localize_refs(definition);
        state_openness(definition);
    }

    let mut selected = Map::new();
    let mut pending: Vec<String> = roots.iter().map(|root| (*root).to_string()).collect();
    while let Some(name) = pending.pop() {
        if selected.contains_key(&name) {
            continue;
        }
        let definition = definitions
            .get(&name)
            .unwrap_or_else(|| panic!("the pinned cognition schema defines {name}"))
            .clone();
        referenced(&definition, &mut pending);
        selected.insert(name, definition);
    }
    selected
}

/// Every local definition name one advertised definition references.
fn referenced(schema: &Value, names: &mut Vec<String>) {
    match schema {
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref").and_then(Value::as_str) {
                names.push(
                    reference
                        .strip_prefix("#/definitions/")
                        .unwrap_or_else(|| {
                            panic!("the advertised definition references {reference}")
                        })
                        .to_string(),
                );
            }
            for field in fields.values() {
                referenced(field, names);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| referenced(item, names)),
        _ => {}
    }
}

/// Point a pinned definition's `$ref`s at the advertised document's own `definitions`.
fn localize_refs(schema: &mut Value) {
    match schema {
        Value::Object(fields) => {
            if let Some(reference) = fields.get("$ref").and_then(Value::as_str) {
                let local = reference
                    .strip_prefix(COGNITION_REFERENCE)
                    .or_else(|| reference.strip_prefix(COMMON_REFERENCE))
                    .unwrap_or_else(|| {
                        panic!("the pinned cognition schema references {reference}")
                    });
                fields.insert("$ref".into(), Value::from(format!("#/definitions/{local}")));
            }
            for field in fields.values_mut() {
                localize_refs(field);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(localize_refs),
        _ => {}
    }
}

/// Spell out draft-07's implicit open-object default.
fn state_openness(schema: &mut Value) {
    match schema {
        Value::Object(fields) => {
            if fields.get("type").and_then(Value::as_str) == Some("object")
                && !fields.contains_key("additionalProperties")
            {
                fields.insert("additionalProperties".into(), Value::Object(Map::new()));
            }
            for field in fields.values_mut() {
                state_openness(field);
            }
        }
        Value::Array(items) => items.iter_mut().for_each(state_openness),
        _ => {}
    }
}

fn absorb_input() -> Value {
    let mut schema = json!({
        "$id": "https://mindcore.invalid/schemas/tools/absorb.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["request"],
        "properties": {
            "request": {
                "type": "object",
                "additionalProperties": false,
                "required": ["space_id", "subject_id", "content", "capture_scope", "idempotency_key"],
                "description": "A SPOKE MemoryCaptureRequest.",
                "properties": {
                    "space_id": { "type": "string", "minLength": 1 },
                    "subject_id": { "type": "string", "minLength": 1 },
                    "content": { "$ref": "#/definitions/content" },
                    "capture_scope": { "$ref": "#/definitions/placement_scope" },
                    "source_context_ids": {
                        "type": "array",
                        "items": { "type": "string" },
                    },
                    "anchors": {
                        "type": "array",
                        "items": { "$ref": "#/definitions/source_anchor" },
                    },
                    "kind_hint": { "type": "string", "minLength": 1 },
                    "occurred_at": { "type": "string", "format": "date-time" },
                    "idempotency_key": { "type": "string", "minLength": 1, "maxLength": 128 },
                    "extensions": { "$ref": "#/definitions/extension_map" },
                },
            },
        },
        "definitions": {
            "content": {
                "type": "object",
                "additionalProperties": false,
                "required": ["text"],
                "properties": {
                    "text": { "type": "string" },
                    "structured": {
                        "description": "Opaque product JSON; stored and returned unchanged.",
                    },
                    "cognition": {
                        "type": "array",
                        "description": "Recorded-at-time cognition: each entry is a closed pinned \
                                        SPOKE CognitionRecord.",
                        "items": { "$ref": "#/definitions/cognition_record" },
                    },
                },
            },
            "placement_scope": {
                "oneOf": [
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["visibility"],
                        "properties": { "visibility": { "const": "shared" } },
                    },
                    {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["visibility", "context_id"],
                        "properties": {
                            "visibility": { "const": "context" },
                            "context_id": { "type": "string", "minLength": 1 },
                        },
                    },
                ],
            },
            "source_anchor": {
                "type": "object",
                "additionalProperties": false,
                "required": ["schema_version", "source_id", "extensions"],
                "properties": {
                    "schema_version": { "type": "integer", "minimum": 1 },
                    "source_id": { "type": "string" },
                    "span": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["start", "end"],
                        "properties": {
                            "start": { "type": "number" },
                            "end": { "type": "number" },
                        },
                    },
                    "label": { "type": "string" },
                    "mime_type": { "type": "string" },
                    "extensions": { "$ref": "#/definitions/extension_map" },
                },
            },
            "extension_map": {
                "type": "object",
                "propertyNames": { "pattern": "^[a-z][a-z0-9_-]*$" },
                "additionalProperties": { "type": "object" },
            },
        },
    });
    schema["definitions"]
        .as_object_mut()
        .expect("the advertised absorb input declares its definitions")
        .extend(cognition_definitions(&["cognition_record"]));
    schema
}

/// The absorb results as the seam's closed branches: a manifest-only consumer reads `status` and
/// knows exactly which members its outcome carries.
fn absorb_output() -> Value {
    json!({
        "type": "array",
        "items": {
            "oneOf": [
                {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["status", "candidate_id"],
                    "properties": {
                        "status": { "const": "pending" },
                        "candidate_id": { "type": "string" },
                    },
                },
                {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["status", "candidate_id"],
                    "properties": {
                        "status": { "const": "dropped" },
                        "candidate_id": { "type": "string" },
                    },
                },
                {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["status", "candidate_id", "record_ids"],
                    "properties": {
                        "status": { "const": "settled" },
                        "candidate_id": { "type": "string" },
                        "record_ids": { "type": "array", "items": { "type": "string" } },
                    },
                },
            ],
        },
    })
}

/// The pending-candidate sweep's arguments: one subject and the caller's idempotency key, plus
/// the optional context filter, page size, continuation cursor and escalation skip.
fn absorb_pending_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/absorb-pending.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["space_id", "subject_id", "idempotency_key"],
        "properties": {
            "space_id": { "type": "string", "minLength": 1 },
            "subject_id": { "type": "string", "minLength": 1 },
            "context": { "type": "string", "minLength": 1 },
            "max_candidates": {
                "type": "integer", "minimum": 1, "maximum": 256, "default": 32
            },
            "idempotency_key": { "type": "string", "minLength": 1 },
            "cursor": { "type": "string", "minLength": 1 },
            "skip_escalated": { "type": "boolean", "default": false }
        }
    })
}

/// The absorb-pending report: item outcomes, whether more candidates remain, and the cursor.
fn absorb_pending_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["items", "has_more", "next_cursor"],
        "properties": {
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["status", "candidate_id"],
                    "properties": {
                        "status": { "type": "string", "enum": ["pending", "dropped", "settled"] },
                        "candidate_id": { "type": "string" },
                        "record_ids": { "type": "array", "items": { "type": "string" } },
                        "escalation": {
                            "type": "object",
                            "additionalProperties": false,
                            "required": ["candidate_id", "rationale"],
                            "properties": {
                                "candidate_id": { "type": "string" },
                                "rationale": { "type": "string" },
                                "cited_record_ids": {
                                    "type": "array", "items": { "type": "string" }
                                }
                            }
                        }
                    }
                }
            },
            "has_more": { "type": "boolean" },
            "next_cursor": { "type": ["string", "null"] }
        }
    })
}

/// The explicit consolidation's arguments: one subject and the caller's idempotency key, plus the
/// optional context filter, page size, target layers and continuation cursor.
fn consolidate_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/consolidate.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["space_id", "subject_id", "idempotency_key"],
        "properties": {
            "space_id": { "type": "string", "minLength": 1 },
            "subject_id": { "type": "string", "minLength": 1 },
            "context": { "type": "string", "minLength": 1 },
            "max_records": {
                "type": "integer", "minimum": 1, "maximum": 256, "default": 32
            },
            "target": {
                "type": "string",
                "enum": ["knowledge", "cognition", "both"],
                "default": "both"
            },
            "idempotency_key": { "type": "string", "minLength": 1 },
            "cursor": { "type": "string", "minLength": 1 }
        }
    })
}

/// The consolidation report's escalation shape, as the SPI DTO serializes it.
fn consolidate_escalation_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["rationale"],
        "properties": {
            "rationale": { "type": "string" },
            "cited_ids": { "type": "array", "items": { "type": "string" } },
            "proposed_action": { "type": "string" },
            "proposed_draft": {
                "type": ["object", "array", "string", "number", "boolean", "null"]
            }
        }
    })
}

/// The consolidation report's item union, mirroring `ConsolidateItemOutcome`'s serde tag.
fn consolidate_item_output() -> Value {
    let escalation = consolidate_escalation_output();
    json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "entry_id", "cited_record_ids"],
                "properties": {
                    "kind": { "const": "knowledge_distilled" },
                    "entry_id": { "type": "string" },
                    "cited_record_ids": { "type": "array", "items": { "type": "string" } }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "entry_id", "superseded_entry_id", "cited_record_ids"],
                "properties": {
                    "kind": { "const": "knowledge_superseded" },
                    "entry_id": { "type": "string" },
                    "superseded_entry_id": { "type": "string" },
                    "cited_record_ids": { "type": "array", "items": { "type": "string" } }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "record_id", "cited_ids"],
                "properties": {
                    "kind": { "const": "cognition_appended" },
                    "record_id": { "type": "string" },
                    "cited_ids": { "type": "array", "items": { "type": "string" } }
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "escalation"],
                "properties": {
                    "kind": { "const": "escalated" },
                    "escalation": escalation
                }
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind"],
                "properties": {
                    "kind": { "const": "no_change" }
                }
            }
        ]
    })
}

/// The consolidation report, mirroring `ConsolidateReport`'s serde shape.
fn consolidate_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": [
            "items",
            "settled_knowledge_ids",
            "superseded_knowledge_ids",
            "settled_cognition_ids",
            "escalations",
            "has_more",
            "replayed",
            "next_cursor"
        ],
        "properties": {
            "items": {
                "type": "array",
                "items": consolidate_item_output()
            },
            "settled_knowledge_ids": { "type": "array", "items": { "type": "string" } },
            "superseded_knowledge_ids": { "type": "array", "items": { "type": "string" } },
            "settled_cognition_ids": { "type": "array", "items": { "type": "string" } },
            "escalations": {
                "type": "array",
                "items": consolidate_escalation_output()
            },
            "has_more": { "type": "boolean" },
            "replayed": { "type": "boolean" },
            "next_cursor": { "type": ["string", "null"] }
        }
    })
}

/// The deliberation arguments, mirroring the pinned `spoke-schemas` request DTOs. The carrier is
/// the Mind's own record and never a wire member: a peer still sending the retired `holder` hits
/// the closed object's unknown-field refusal. `target` splices the same pinned definitions
/// `absorb` advertises — the workflow decodes exactly those DTOs, so the manifest and the handler
/// cannot drift apart.
#[cfg(feature = "deliberation")]
fn deliberate_input() -> Value {
    let mut schema = json!({
        "$id": "https://mindcore.invalid/schemas/tools/deliberate.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["space_id", "subject_id", "target", "evidence", "timeout_ms"],
        "properties": {
            "space_id": { "type": "string", "minLength": 1 },
            "subject_id": { "type": "string", "minLength": 1 },
            "target": { "$ref": "#/definitions/CognitionTarget" },
            "evidence": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["id", "text"],
                    "properties": {
                        "id": { "type": "string" },
                        "text": { "type": "string" },
                    },
                },
            },
            "timeout_ms": {
                "type": "integer",
                "minimum": 1,
                "maximum": MAX_DELIBERATE_BUDGET_MS,
            },
        },
    });
    schema["definitions"] = Value::Object(cognition_definitions(&["CognitionTarget"]));
    schema
}

/// The deliberation results as the seam's closed branches: `status` alone tells a manifest-only
/// consumer which members the outcome carries. `verdict`, `draft` and `record` are opaque product
/// objects, so their openness is stated rather than left to draft-07's implicit default.
#[cfg(feature = "deliberation")]
fn deliberate_output() -> Value {
    json!({
        "oneOf": [
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["status", "verdict", "judgment"],
                "properties": {
                    "status": { "const": "no_change" },
                    "verdict": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The validated reasoner verdict.",
                    },
                    "judgment": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The SPOKE Judgment of this deliberation (spoke-judgment)",
                    },
                },
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": ["status", "verdict", "draft", "judgment"],
                "properties": {
                    "status": { "const": "needs_review" },
                    "verdict": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The validated reasoner verdict.",
                    },
                    "draft": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The pinned SPOKE CognitionRecord under review.",
                    },
                    "judgment": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The SPOKE Judgment of this deliberation (spoke-judgment)",
                    },
                },
            },
            {
                "type": "object",
                "additionalProperties": false,
                "required": [
                    "status",
                    "verdict",
                    "record",
                    "mind_state_version",
                    "judgment",
                ],
                "properties": {
                    "status": { "const": "settled" },
                    "verdict": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The validated reasoner verdict.",
                    },
                    "record": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The pinned SPOKE CognitionRecord the carrier holds.",
                    },
                    "mind_state_version": { "type": "integer", "minimum": 0 },
                    "judgment": {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The SPOKE Judgment of this deliberation (spoke-judgment)",
                    },
                },
            },
        ],
    })
}

/// The cognition read's arguments: the closed `{space_id}` object, mirroring
/// [`ReadCognitionArguments`]. The Mind's carrier is never a wire member.
fn read_cognition_input() -> Value {
    json!({
        "$id": "https://mindcore.invalid/schemas/tools/read-cognition.input.schema.json",
        "type": "object",
        "additionalProperties": false,
        "required": ["space_id"],
        "properties": {
            "space_id": {
                "type": "string",
                "minLength": 1,
                "description": "The Mind to read; the same id its memory requests carry.",
            },
        },
    })
}

/// The cognition read's result: the carrier revision the read served, its current-view records in
/// carrier order, and the derived `MindState` — `null` for a Mind that holds no judgment yet.
/// `records` and `mind_state` are opaque product objects, so their openness is stated rather than
/// left to draft-07's implicit default.
fn read_cognition_output() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": ["carrier_revision", "records", "mind_state"],
        "properties": {
            "carrier_revision": {
                "type": "integer",
                "minimum": 0,
                "description": "The carrier revision the read served.",
            },
            "records": {
                "type": "array",
                "items": {
                    "type": "object",
                    "additionalProperties": {},
                    "description": "One current-view SPOKE CognitionRecord, in carrier order.",
                },
                "description": "The carrier's current judgment; empty before its first record.",
            },
            "mind_state": {
                "oneOf": [
                    { "type": "null" },
                    {
                        "type": "object",
                        "additionalProperties": {},
                        "description": "The derived SPOKE MindState (spoke-judgment).",
                    },
                ],
                "description": "The derived MindState, or null for a Mind with no judgment yet.",
            },
        },
    })
}

#[cfg(test)]
mod tests;
