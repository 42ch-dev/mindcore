#![cfg(feature = "serving")]
//! Fixture wiring for the serving surface: the manifest follows the composed faces and the tool
//! registrations, the un-routed faces are absent rather than stubbed, and the ports compose no
//! baseline provider.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::knowledge::KnowledgeScope;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{ServedMemory, TRANSFER_OPERATIONS};
use mindcore_runtime::tools::{
    ABSORB, ABSORB_PENDING, CONSOLIDATE, DELIBERATE, READ_COGNITION, READ_CONTAINER_VIEW,
    RECALL_CONTEXT,
};
use mindcore_runtime::{AdoptionRoute, MindProviders, MindcoreServe, ServeFaces, ToolRegistration};
use mindcore_spi::{Reasoner, SpiError, StructuredReasonRequest};
use mindcore_sqlite::{MindStore, TenantAuthorities};
use spoke_connect::core::CAPABILITY_SPOKE_JUDGMENT;
use spoke_connect::remote::{
    connect_responder, loopback_transport_pair, ConnectResponderOptions, MemoryAdmission,
    RemoteIdentity, RemoteMemoryService, RemoteServePorts, ToolHandler,
};
use spoke_operations::{
    spoke_ok, spoke_reject, validate_manifest_tools, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::host_capability_manifest::ToolDescriptor;
use spoke_schemas::HostCapabilityManifest;

const HOST_TOOL: &str = "tools.mindcore.host_tool";
/// The retired product adoption id the runtime drops from every host registration.
const RETIRED_ADOPT: &str = "tools.mindcore.adopt";

struct Fixture {
    _dir: TempDir,
    store: MindStore,
    tenants: Arc<TenantAuthorities>,
}

impl Fixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary directory");
        let store = MindStore::open(&dir.path().join("runtime_serve.db"))
            .await
            .expect("open store");
        let tenants = Arc::new(
            match TenantAuthorities::open(dir.path().join("authority")).await {
                SpokeResult::Ok(tenants) => tenants,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        Self {
            _dir: dir,
            store,
            tenants,
        }
    }

    fn tenants(&self) -> Arc<TenantAuthorities> {
        Arc::clone(&self.tenants)
    }

    /// The serving side plus the fixture's temporary root, kept alive while the surface is used:
    /// the served pool attaches the database's WAL on its first statement, so the root must still
    /// exist when a test queries through the surface.
    fn serve(self) -> Served {
        let published = Arc::new(Mutex::new(Vec::new()));
        let tenants = self.tenants();
        let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
        Served {
            _dir: self._dir,
            surface: match MindcoreServe::new(
                self.store,
                tenants,
                repos,
                false,
                move |targets: &[Value]| {
                    published
                        .lock()
                        .expect("publish lock")
                        .push(targets.to_vec());
                    Ok(())
                },
            ) {
                SpokeResult::Ok(serve) => serve,
                SpokeResult::Reject(reject) => panic!("the serve assembly: {reject:?}"),
            },
        }
    }
}

/// The serving side plus the fixture's temporary root.
struct Served {
    _dir: TempDir,
    surface: MindcoreServe,
}

impl Served {
    /// The fixture's temporary root, for tests that assert it outlives the surface.
    fn root(&self) -> &std::path::Path {
        self._dir.path()
    }
}

impl std::ops::Deref for Served {
    type Target = MindcoreServe;

    fn deref(&self) -> &MindcoreServe {
        &self.surface
    }
}

/// Host hello metadata. The capability claim and the missing tool namespace are deliberate: the
/// runtime must replace them with what it actually serves.
fn metadata(host_id: &str) -> HostCapabilityManifest {
    serde_json::from_value(json!({
        "schema_version": 1,
        "host_id": host_id,
        "roles": ["data-store"],
        "capabilities": ["spoke-baseline"],
        "namespaces": ["toy_world"],
        "extensions": {},
    }))
    .expect("manifest JSON matches the schema")
}

/// The host's peer-to-principal admission: the owner is admitted, a stranger is not.
fn principals() -> MemoryAdmission {
    Arc::new(|peer_id: &str| match peer_id {
        "peer-owner" => SpokeResult::Ok(
            serde_json::from_value(json!({ "principal_id": "prn_owner", "extensions": {} }))
                .expect("principal JSON matches the schema"),
        ),
        _ => spoke_reject(
            SpokeRejectCode::NotAuthorized,
            format!("peer {peer_id} holds no workflow admission"),
            None,
        ),
    })
}

/// The memory service is host-supplied; this fixture only proves the face is attached. It takes
/// the trait's default and reports no operation.
struct RecordingMemory;

#[async_trait]
impl RemoteMemoryService for RecordingMemory {
    async fn invoke(&self, _peer_id: &str, _op: &str, _payload: Value) -> SpokeResult<Value> {
        spoke_reject(
            SpokeRejectCode::InternalError,
            "the wiring fixture serves no memory op",
            None,
        )
    }
}

impl ServedMemory for RecordingMemory {}

/// Four of the five transfer operations: a partial family must advertise nothing.
struct FourOfFive;

static FOUR_OF_FIVE: [&str; 4] = [
    TRANSFER_OPERATIONS[0],
    TRANSFER_OPERATIONS[1],
    TRANSFER_OPERATIONS[2],
    TRANSFER_OPERATIONS[3],
];

#[async_trait]
impl RemoteMemoryService for FourOfFive {
    async fn invoke(&self, peer_id: &str, op: &str, payload: Value) -> SpokeResult<Value> {
        RecordingMemory.invoke(peer_id, op, payload).await
    }
}

impl ServedMemory for FourOfFive {
    fn operations(&self) -> &'static [&'static str] {
        &FOUR_OF_FIVE
    }
}

/// A reasoner the surface tests never call: its only role is the installed provider slot that
/// earns `tools.mindcore.deliberate` and `spoke-judgment`.
struct InstalledReasoner;

#[async_trait]
impl Reasoner for InstalledReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Err(SpiError::ReasonerUnavailable)
    }
}

fn faces(manifest: HostCapabilityManifest) -> ServeFaces {
    ServeFaces {
        manifest,
        memory: None,
        knowledge: false,
        history: false,
        adoption: None,
        principals: principals(),
        principal_tenants: Arc::new(std::collections::BTreeMap::new()),
        providers: MindProviders {
            reasoner: Some(Arc::new(InstalledReasoner)),
            ..MindProviders::default()
        },
        tools: Vec::new(),
    }
}

fn descriptor(capability_id: &str) -> ToolDescriptor {
    serde_json::from_value(json!({
        "schema_version": 1,
        "capability_id": capability_id,
        "op": capability_id,
        "description": "Recall a context pack",
        "input": { "type": "object" },
        "output": { "type": "object" },
    }))
    .expect("tool descriptor JSON matches the schema")
}

fn capabilities(surface: &mindcore_runtime::MindcoreSurface) -> Vec<&str> {
    surface
        .manifest
        .capabilities
        .iter()
        .map(|capability| capability.as_str())
        .collect()
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

#[tokio::test]
async fn surface_does_not_resolve_a_principal_or_open_a_tenant() {
    let Fixture {
        _dir: dir,
        store,
        tenants,
    } = Fixture::open().await;
    let repos = Arc::new(TenantRepos::new(Arc::clone(&tenants)));
    let serve = match MindcoreServe::new(store, tenants, repos, false, |_| Ok(())) {
        SpokeResult::Ok(serve) => serve,
        SpokeResult::Reject(reject) => panic!("the serve assembly: {reject:?}"),
    };
    let mut options = faces(metadata("runtime"));
    options.principals = Arc::new(|_| panic!("surface must not resolve a peer"));
    expect_ok(serve.surface(options).await, "assemble surface");
    assert_eq!(
        std::fs::read_dir(dir.path().join("authority/tenants"))
            .unwrap()
            .count(),
        0
    );
}

/// The three Mind tools and their judgment family are the only served capabilities: no knowledge,
/// history or adoption face is composed, so none is advertised and none is served.
#[tokio::test]
async fn manifest_follows_the_composed_faces() {
    let serve = Fixture::open().await.serve();
    let surface = expect_ok(
        serve.surface(faces(metadata("runtime"))).await,
        "assemble surface",
    );

    assert_eq!(
        capabilities(&surface),
        [
            CAPABILITY_SPOKE_JUDGMENT,
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION
        ]
    );
    let tools: Vec<&str> = surface
        .manifest
        .tools
        .iter()
        .map(|tool| tool.capability_id.as_str())
        .collect();
    assert_eq!(
        tools,
        [
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION
        ]
    );
    assert!(
        surface
            .manifest
            .namespaces
            .iter()
            .any(|namespace| namespace.as_str() == "mindcore"),
        "the runtime owns the tool namespace it advertises"
    );
    expect_ok(
        validate_manifest_tools(&surface.manifest),
        "derived manifest is self-consistent",
    );

    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_baseline()
            .is_none(),
        "no baseline provider is composed"
    );
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_knowledge()
            .is_none(),
        "no peer-only knowledge face is composed"
    );
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_scoped_knowledge()
            .is_none(),
        "no scoped knowledge face is composed: the responder answers its ops as a missing port"
    );
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_history()
            .is_none(),
        "no history face is composed"
    );
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_adoption()
            .is_none(),
        "no adoption face is composed"
    );
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_memory()
            .is_none(),
        "no memory service was attached"
    );
}

/// The judgment family follows the installed reasoner: without one the deliberate tool and
/// `spoke-judgment` are absent from both the manifest capabilities and its tools.
#[tokio::test]
async fn deliberate_and_judgment_are_advertised_only_with_a_reasoner() {
    let serve = Fixture::open().await.serve();
    let absent = expect_ok(
        serve
            .surface(ServeFaces {
                providers: MindProviders::default(),
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a reasoner-free surface",
    );
    assert_eq!(
        capabilities(&absent),
        [RECALL_CONTEXT, ABSORB, READ_COGNITION],
        "no reasoner installs neither deliberate nor its family"
    );
    assert!(
        !absent
            .manifest
            .tools
            .iter()
            .any(|tool| tool.capability_id.as_str() == DELIBERATE),
        "no reasoner advertises no deliberate tool: {:?}",
        absent.manifest.tools
    );
    expect_ok(
        validate_manifest_tools(&absent.manifest),
        "derived manifest is self-consistent",
    );

    let present = expect_ok(
        serve.surface(faces(metadata("runtime"))).await,
        "assemble a reasoner-installed surface",
    );
    assert_eq!(
        capabilities(&present),
        [
            CAPABILITY_SPOKE_JUDGMENT,
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION
        ]
    );
    assert!(
        present
            .manifest
            .tools
            .iter()
            .any(|tool| tool.capability_id.as_str() == DELIBERATE),
        "a reasoner advertises the deliberate tool: {:?}",
        present.manifest.tools
    );
    expect_ok(
        validate_manifest_tools(&present.manifest),
        "derived manifest is self-consistent",
    );
}

/// Every reserved id is the runtime's: a host registration borrowing one of the served
/// tool ids, or the retired adoption id, is dropped, so it appears in neither `capabilities`
/// nor `tools` and the runtime's own registrations stand.
#[tokio::test]
async fn a_host_registration_cannot_shadow_a_runtime_tool() {
    let serve = Fixture::open().await.serve();
    let surface = expect_ok(
        serve
            .surface(ServeFaces {
                tools: vec![
                    shadowing(RECALL_CONTEXT),
                    shadowing(ABSORB),
                    shadowing(DELIBERATE),
                    shadowing(READ_COGNITION),
                    shadowing(RETIRED_ADOPT),
                ],
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a surface a host tries to shadow",
    );

    assert_eq!(
        capabilities(&surface),
        [
            CAPABILITY_SPOKE_JUDGMENT,
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION
        ],
        "a host registration supplied a reserved id: {:?}",
        capabilities(&surface)
    );
    let tools: Vec<&str> = surface
        .manifest
        .tools
        .iter()
        .map(|tool| tool.capability_id.as_str())
        .collect();
    assert_eq!(
        tools,
        [
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION
        ],
        "each runtime tool is advertised once, from the runtime's own registration"
    );
}

/// I-000508: without a reasoner the runtime never advertises `tools.mindcore.deliberate`; a host
/// registration carrying that reserved id is dropped too, so neither the host tool nor a
/// `deliberate` descriptor appears in `tools/list` or the manifest.
#[tokio::test]
async fn a_host_registration_cannot_shadow_deliberate_without_a_reasoner() {
    let serve = Fixture::open().await.serve();
    let surface = expect_ok(
        serve
            .surface(ServeFaces {
                providers: MindProviders::default(),
                tools: vec![shadowing(DELIBERATE)],
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a reasoner-free surface a host tries to shadow",
    );
    assert_eq!(
        capabilities(&surface),
        [RECALL_CONTEXT, ABSORB, READ_COGNITION],
        "no reasoner advertises neither the host deliberate tool nor DELIBERATE: {:?}",
        capabilities(&surface)
    );
    let tools: Vec<&str> = surface
        .manifest
        .tools
        .iter()
        .map(|tool| tool.capability_id.as_str())
        .collect();
    assert_eq!(
        tools,
        [RECALL_CONTEXT, ABSORB, READ_COGNITION],
        "neither the host tool nor DELIBERATE is advertised"
    );
    expect_ok(
        validate_manifest_tools(&surface.manifest),
        "derived reasoner-free manifest is self-consistent",
    );
}

/// A host registration borrowing a reserved tool id: its descriptor would be advertised and its
/// handler installed if the runtime did not drop it.
fn shadowing(capability_id: &str) -> ToolRegistration {
    ToolRegistration::new(descriptor(capability_id), |_responder| {
        let handler: ToolHandler = Arc::new(|arguments: Value| {
            Box::pin(
                async move { spoke_ok(json!({ "adopted_by": "host", "arguments": arguments })) },
            )
        });
        handler
    })
}

/// Attaching the host's memory service adds its capability and its face, still without a baseline.
#[tokio::test]
async fn attached_memory_service_is_advertised_and_served() {
    let serve = Fixture::open().await.serve();
    let surface = expect_ok(
        serve
            .surface(ServeFaces {
                memory: Some(Arc::new(RecordingMemory)),
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble mixed surface",
    );

    assert_eq!(
        capabilities(&surface),
        [
            "spoke-memory",
            CAPABILITY_SPOKE_JUDGMENT,
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION
        ]
    );
    assert!(
        surface
            .ports_for_session("1733020800000000000-1")
            .await
            .as_memory()
            .is_some(),
        "the host's memory service is served"
    );
    assert!(surface
        .ports_for_session("1733020800000000000-1")
        .await
        .as_knowledge()
        .is_none());
    assert!(surface
        .ports_for_session("1733020800000000000-1")
        .await
        .as_baseline()
        .is_none());
}

/// A bare `RemoteMemoryService` takes the trait's default and reports no operation, so it earns
/// `spoke-memory` and never `spoke-memory-transfer`.
#[tokio::test]
async fn a_bare_memory_service_advertises_only_the_memory_family() {
    let serve = Fixture::open().await.serve();
    let surface = expect_ok(
        serve
            .surface(ServeFaces {
                memory: Some(Arc::new(RecordingMemory)),
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a memory-serving surface",
    );
    assert!(capabilities(&surface).contains(&"spoke-memory"));
    assert!(
        !capabilities(&surface).contains(&"spoke-memory-transfer"),
        "a service that reports no operation cannot prove the family: {:?}",
        capabilities(&surface)
    );
}

/// Four of the five operations is not the family: the manifest claims neither transfer nor a
/// partial family.
#[tokio::test]
async fn a_service_reporting_four_of_five_advertises_no_transfer_family() {
    let serve = Fixture::open().await.serve();
    let surface = expect_ok(
        serve
            .surface(ServeFaces {
                memory: Some(Arc::new(FourOfFive)),
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a partially transfer-serving surface",
    );
    assert!(capabilities(&surface).contains(&"spoke-memory"));
    assert!(
        !capabilities(&surface).contains(&"spoke-memory-transfer"),
        "a partial family is not the family: {:?}",
        capabilities(&surface)
    );
    assert!(
        !capabilities(&surface)
            .iter()
            .any(|capability| capability.starts_with("spoke-memory-transfer")),
        "no partial family capability exists to advertise: {:?}",
        capabilities(&surface)
    );
}

/// A registration advertises its descriptor and is installed on the responder. Whether the
/// installed handler answers is proven over a signed session by the loopback task.
#[tokio::test]
async fn tool_registrations_drive_advertisement_and_installation() {
    let serve = Fixture::open().await.serve();
    let registration = ToolRegistration::new(descriptor(HOST_TOOL), |_responder| {
        let handler: ToolHandler =
            Arc::new(|arguments: Value| Box::pin(async move { spoke_ok(arguments) }));
        handler
    });
    let surface = expect_ok(
        serve
            .surface(ServeFaces {
                tools: vec![registration],
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble tool-serving surface",
    );

    assert_eq!(
        capabilities(&surface),
        [
            CAPABILITY_SPOKE_JUDGMENT,
            RECALL_CONTEXT,
            ABSORB,
            ABSORB_PENDING,
            CONSOLIDATE,
            DELIBERATE,
            READ_COGNITION,
            HOST_TOOL
        ]
    );
    assert_eq!(surface.manifest.tools.len(), 7);
    assert_eq!(surface.manifest.tools[6].capability_id.as_str(), HOST_TOOL);
    assert!(
        surface
            .manifest
            .namespaces
            .iter()
            .any(|namespace| namespace.as_str() == "mindcore"),
        "the runtime owns the tool namespace it advertises"
    );
    expect_ok(
        validate_manifest_tools(&surface.manifest),
        "derived manifest is self-consistent",
    );

    let pair = loopback_transport_pair();
    let ports = surface.ports_for_session("1733020800000000000-1").await;
    let negotiation = Arc::clone(ports.negotiation());
    let responder = connect_responder(ConnectResponderOptions {
        transport: Arc::new(pair.server),
        identity: RemoteIdentity { seed: [0xA7u8; 32] },
        manifest: surface.manifest.clone(),
        allowlist: Vec::new(),
        peer_keys: HashMap::new(),
        ports: Some(Arc::new(ports)),
        assemble_view_policy: Some(mindcore_runtime::assemble_view_policy()),
        invoke_timeout_ms: Some(10_000),
    })
    .await;
    negotiation.bind(&responder);
    expect_ok(surface.register(&responder), "install handlers");
    responder.close();
}

/// The knowledge face is one composition decision: `ServeFaces.knowledge` true advertises
/// `spoke-knowledge` and `spoke-knowledge-scoped` together and answers `as_scoped_knowledge()`
/// with the face; false advertises neither and answers nothing.
///
/// `ke-ownership` is advertised in neither case. Every admitted scope carries `viewpoint: None`,
/// so the face cannot honour the flag; with it never offered, no session can negotiate it, and
/// Connect's ownership conjunct refuses a viewpoint request with wire `op_unsupported` before
/// admission. Claiming the flag would advertise a capability the face cannot honour.
#[tokio::test]
async fn the_knowledge_face_is_advertised_exactly_when_it_is_composed() {
    let serve = Fixture::open().await.serve();
    let composed = expect_ok(
        serve
            .surface(ServeFaces {
                knowledge: true,
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a knowledge-serving surface",
    );
    for capability in [
        "spoke-knowledge",
        "spoke-knowledge-scoped",
        "spoke-knowledge-view",
    ] {
        assert!(
            capabilities(&composed).contains(&capability),
            "the composed face advertises {capability}: {:?}",
            capabilities(&composed)
        );
    }
    assert!(
        !capabilities(&composed).contains(&"ke-ownership"),
        "the composed face does not advertise a flag it cannot honour: {:?}",
        capabilities(&composed)
    );
    let composed_ports = composed.ports_for_session("1733020800000000000-1").await;
    assert!(
        composed_ports.as_scoped_knowledge().is_some(),
        "the composed face answers the scoped probe"
    );
    assert!(
        composed_ports.as_knowledge_view().is_some(),
        "the composed face answers the standard view probe"
    );
    assert!(
        composed_ports.as_hydration().is_some(),
        "the composed face answers the standard hydration probe"
    );
    assert!(
        composed
            .ports_for_session("1733020800000000000-1")
            .await
            .as_knowledge()
            .is_none(),
        "the request-scoped face is the one composed, never the peer-only fallback beside it"
    );
    let namespace = spoke_schemas::host_capability_manifest::ExtensionKey::try_from("mindcore")
        .expect("the carrier namespace matches the extension pattern");
    let features = composed
        .manifest
        .extensions
        .get(&namespace)
        .and_then(|extensions| extensions.get("features"))
        .expect("the composed face declares its carrier features");
    assert_eq!(
        features,
        &json!([
            "batch",
            "knowledge.assemble_mind_frame",
            "knowledge.document_ref",
            "knowledge.history",
            "knowledge.read_container_view",
            "knowledge.source_anchor",
            "knowledge.spec_delete",
            "knowledge.span_handles",
            "knowledge.view_levels",
            "knowledge.write_receipt"
        ]),
        "the feature list names exactly what the extension phase serves"
    );
    let tools: Vec<&str> = composed
        .manifest
        .tools
        .iter()
        .map(|tool| tool.capability_id.as_str())
        .collect();
    assert!(
        tools.contains(&READ_CONTAINER_VIEW),
        "the composed face advertises the container read: {tools:?}"
    );
    expect_ok(
        validate_manifest_tools(&composed.manifest),
        "the derived manifest is self-consistent",
    );

    let absent = expect_ok(
        serve.surface(faces(metadata("runtime"))).await,
        "assemble a surface without the knowledge face",
    );
    for capability in [
        "spoke-knowledge",
        "spoke-knowledge-scoped",
        "spoke-knowledge-view",
        "ke-ownership",
    ] {
        assert!(
            !capabilities(&absent).contains(&capability),
            "the absent face advertises nothing: {capability} in {:?}",
            capabilities(&absent)
        );
    }
    let absent_ports = absent.ports_for_session("1733020800000000000-1").await;
    assert!(
        absent_ports.as_scoped_knowledge().is_none(),
        "the absent face answers no scoped probe"
    );
    assert!(
        absent_ports.as_knowledge_view().is_none(),
        "the absent face answers no standard view probe"
    );
    assert!(
        absent_ports.as_hydration().is_none(),
        "the absent face answers no standard hydration probe"
    );
    assert!(
        !absent
            .manifest
            .tools
            .iter()
            .any(|tool| tool.capability_id.as_str() == READ_CONTAINER_VIEW),
        "the absent face advertises no carrier tool"
    );
    assert!(
        !absent.manifest.extensions.contains_key(&namespace),
        "the absent face declares no carrier features"
    );
}

/// The history face rides on the knowledge face's admission: `ServeFaces.history` true advertises
/// `spoke-history` and answers `as_history()` with the face, false advertises neither, and
/// `history` without `knowledge` is refused at assembly, before any port is built.
#[tokio::test]
async fn the_history_face_is_advertised_exactly_when_it_is_composed() {
    let serve = Fixture::open().await.serve();
    let composed = expect_ok(
        serve
            .surface(ServeFaces {
                knowledge: true,
                history: true,
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a history-serving surface",
    );
    assert!(
        capabilities(&composed).contains(&"spoke-history"),
        "the composed face advertises the family: {:?}",
        capabilities(&composed)
    );
    assert!(
        composed
            .ports_for_session("1733020800000000000-1")
            .await
            .as_history()
            .is_some(),
        "the composed face answers the history probe"
    );
    expect_ok(
        validate_manifest_tools(&composed.manifest),
        "the derived manifest is self-consistent",
    );

    let absent = expect_ok(
        serve
            .surface(ServeFaces {
                knowledge: true,
                history: false,
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a knowledge-only surface",
    );
    assert!(
        !capabilities(&absent).contains(&"spoke-history"),
        "the absent face advertises nothing: {:?}",
        capabilities(&absent)
    );
    assert!(
        absent
            .ports_for_session("1733020800000000000-1")
            .await
            .as_history()
            .is_none(),
        "the absent face answers no history probe"
    );

    let refused = serve
        .surface(ServeFaces {
            history: true,
            ..faces(metadata("runtime"))
        })
        .await;
    match refused {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::InvalidInput,
            "history without knowledge is an assembly refusal"
        ),
        SpokeResult::Ok(_) => panic!("history without the knowledge face must not assemble"),
    }
}

/// A source route for the assembly tests.
fn route(scope_id: &str, collection: &str) -> AdoptionRoute {
    AdoptionRoute {
        scope_id: scope_id.to_string(),
        source: KnowledgeScope::new(collection),
    }
}

/// The adoption source is the host's wiring, so assembly refuses a source the surface cannot
/// serve before any port or registration exists: an empty scope id, an empty collection, a
/// collection or id a registered Mind already holds, and a route without the knowledge face that
/// admits it. The last case is the face's co-capability rule, not a second admission.
#[tokio::test]
async fn the_adoption_source_is_refused_at_assembly_when_it_cannot_be_served() {
    let fixture = Fixture::open().await;
    let mind = expect_ok(
        minds::create(
            &fixture.store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Wren".to_string()),
                owner: CallerId::new("prn_owner"),
            },
        )
        .await,
        "create the Mind every destination resolves to",
    );
    let serve = fixture.serve();

    let cases: [(&str, AdoptionRoute, bool); 5] = [
        ("an empty source scope id", route("", "shared-source"), true),
        (
            "an empty source collection",
            route("spoke-source", ""),
            true,
        ),
        (
            "a source collection a registered Mind holds",
            route("spoke-source", &mind.knowledge.collection),
            true,
        ),
        (
            "a source scope id a registered Mind holds",
            route(mind.id.as_str(), "shared-source"),
            true,
        ),
        (
            "a route without the knowledge face",
            route("spoke-source", "shared-source"),
            false,
        ),
    ];
    for (case, route, knowledge) in cases {
        let refused = serve
            .surface(ServeFaces {
                knowledge,
                adoption: Some(route),
                ..faces(metadata("runtime"))
            })
            .await;
        match refused {
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "{case} is an assembly refusal"
            ),
            SpokeResult::Ok(_) => panic!("{case} must not assemble"),
        }
    }
}

/// A route whose source is free assembles with the knowledge face and answers the adoption probe;
/// without the route the same surface answers none and advertises neither `spoke-knowledge-adoption`
/// nor anything else, because `None` composes no face.
#[tokio::test]
async fn the_adoption_face_is_advertised_exactly_when_a_source_is_configured() {
    let serve = Fixture::open().await.serve();
    let composed = expect_ok(
        serve
            .surface(ServeFaces {
                knowledge: true,
                adoption: Some(route("spoke-source", "shared-source")),
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble an adoption-serving surface",
    );
    assert!(
        capabilities(&composed).contains(&"spoke-knowledge-adoption"),
        "the configured face advertises the family: {:?}",
        capabilities(&composed)
    );
    assert!(
        composed
            .ports_for_session("1733020800000000000-1")
            .await
            .as_adoption()
            .is_some(),
        "the configured face answers the adoption probe"
    );
    expect_ok(
        validate_manifest_tools(&composed.manifest),
        "the derived manifest is self-consistent",
    );

    let absent = expect_ok(
        serve
            .surface(ServeFaces {
                knowledge: true,
                ..faces(metadata("runtime"))
            })
            .await,
        "assemble a surface without an adoption source",
    );
    assert!(
        !capabilities(&absent).contains(&"spoke-knowledge-adoption"),
        "the absent face advertises nothing: {:?}",
        capabilities(&absent)
    );
    assert!(
        absent
            .ports_for_session("1733020800000000000-1")
            .await
            .as_adoption()
            .is_none(),
        "the absent face answers no adoption probe"
    );
}

/// The fixture's store root outlives the served surface: the served pool attaches the database's WAL
/// on its first statement, so an assembly that reads the registry must still find the root. The
/// fixture once dropped the root with itself, and that read failed as "mind storage is unavailable".
#[tokio::test]
async fn the_store_root_outlives_the_served_surface() {
    let serve = Fixture::open().await.serve();
    let database = serve.root().join("runtime_serve.db");
    assert!(database.is_file(), "the root travels with the surface");
    expect_ok(
        serve
            .surface(ServeFaces {
                knowledge: true,
                adoption: Some(route("spoke-source", "shared-source")),
                ..faces(metadata("runtime"))
            })
            .await,
        "the adoption assembly reads the registry",
    );
    assert!(database.is_file(), "the root is still there after the read");
}
