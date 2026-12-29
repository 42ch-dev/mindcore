//! The session scoped-knowledge entry: SPOKE 0.20's standard view and hydration path over the
//! one served knowledge port.
//!
//! Every standard identity on the wire is the v1 id
//! `v1:<enc(scope_id)>:<enc(entry_id)>` (`standard-cohort.md` §1.4): the Mind is inside the
//! bytes the pinned key already carries, so two Minds with the same local id never share a
//! catalog or a handle. One `ScopedKnowledge` per session owns the issued table, keyed by the v1
//! id and the pinned revision. Inbound ids decode before any store access; outbound entries,
//! catalogs and handles carry the v1 id while the store and cards keep local ids.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::knowledge::standard_id::{decode, encode, Error as IdError};
use crate::spoke::{
    carrier, document_entry, layer_refusal, retired_primary_carrier, view_request_refusal,
    ContainerCursor, ContainerView, DeletedDocument, MindHistoryReads, MindKnowledgePort,
    ServedWriteReceipt, StandardKnowledgeSource, DOCUMENT_TYPE,
};
use mindcore_spi::knowledge::{DocumentRef, SectionHandle};
use mindcore_sqlite::bound_caller;
use spoke_operations::{
    filter_knowledge_entries_by_scope, hydrate_knowledge, project_knowledge_view_entry,
    spoke_reject, validate_knowledge_view_request, KnowledgeHydrationPort,
    KnowledgeViewSectionCatalog, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
    ValidatedKnowledgeViewRequest, KNOWLEDGE_VIEW_CAPABILITY,
};
use spoke_schemas::{
    HydrationHandle, KnowledgeEntry, KnowledgeHydrateResponse, KnowledgeHydrateSpan,
    KnowledgeViewEntry, KnowledgeViewEntryLayer, KnowledgeViewRequest, Principal, Scope,
};

/// Largest exact revision the standard view domain carries (`2^53`).
const MAX_REVISION: u64 = 1 << 53;

/// Owner-approved per-session compact issuance bounds (`standard-cohort.md` §3.2): distinct
/// `(v1 entry_id, revision)` keys, compact handles and serialized record bytes. Over any bound a
/// new L1 request refuses; nothing is evicted.
const SESSION_ISSUANCE_KEYS: usize = 1024;
const SESSION_ISSUANCE_HANDLES: usize = 16_384;
const SESSION_ISSUANCE_BYTES: usize = 4 * 1024 * 1024;

/// The per-connection negotiation fact: whether this responder and its dialer agreed on
/// `spoke-knowledge-view`.
///
/// SPOKE 0.20 gives the serving ports no per-request capability context, so the host binds the one
/// source that knows what the dialer advertised, and the intersection is decided here. The first
/// retirement decision reads and caches it; the fact is per connection, not per request, so no
/// probe can leak into a later request.
pub struct SessionNegotiation {
    local: Vec<String>,
    /// How the dialer's advertised set is read, once the host has bound the connection.
    remote: OnceLock<Box<RemoteCapabilities>>,
    /// 0 unknown, 1 negotiated, 2 not negotiated.
    state: AtomicU8,
}

/// The dialer's advertised capabilities, or `None` while the session has no remote manifest yet.
type RemoteCapabilities = dyn Fn() -> Option<Vec<String>> + Send + Sync;

impl SessionNegotiation {
    pub fn new(local: Vec<String>) -> Self {
        Self {
            local,
            remote: OnceLock::new(),
            state: AtomicU8::new(0),
        }
    }

    /// Bind the source the host reads the dialer's advertised set from.
    ///
    /// The answer is asked at the first retirement decision, not here: a host binds its responder
    /// before the dialer's hello arrives, and a session that never negotiated must not cache an
    /// answer it did not have.
    pub fn bind_remote(&self, remote: impl Fn() -> Option<Vec<String>> + Send + Sync + 'static) {
        let _ = self.remote.set(Box::new(remote));
    }

    /// Whether this connection negotiated `spoke-knowledge-view`.
    ///
    /// An unbound connection or a session not yet established answers false without caching: a
    /// knowledge invoke cannot be dispatched before the manifest is recorded, so the first real
    /// decision is definitive.
    pub fn negotiated(&self) -> bool {
        match self.state.load(Ordering::Acquire) {
            1 => true,
            2 => false,
            _ => {
                let Some(remote) = self.remote.get().and_then(|read| read()) else {
                    return false;
                };
                let view = self
                    .local
                    .iter()
                    .any(|capability| capability == KNOWLEDGE_VIEW_CAPABILITY)
                    && remote
                        .iter()
                        .any(|capability| capability == KNOWLEDGE_VIEW_CAPABILITY);
                self.state
                    .store(if view { 1 } else { 2 }, Ordering::Release);
                view
            }
        }
    }
}

/// The continuation a previous container page returned: both ordering fields, so a facade caller
/// names the same cursor the wire tool decodes.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContainerAfter {
    pub canonical_path: String,
    pub entry_id: String,
}

impl ContainerAfter {
    /// The pinned read cursor the one container derivation consumes.
    pub fn into_cursor(self) -> ContainerCursor {
        ContainerCursor {
            canonical_path: self.canonical_path,
            entry_id: self.entry_id,
        }
    }
}

/// The wire answer of one receipt lookup: the decider's state, its outcomes and the caller's own
/// digest when one was declared. The tool handler and the native binding share this projection.
pub fn write_receipt_value(
    receipt: ServedWriteReceipt,
    request_id: &str,
    digest: Option<&str>,
) -> Value {
    let (state, outcomes) = match receipt.receipt {
        crate::spoke::entry::receipt::Receipt::Committed(outcomes) => ("committed", outcomes),
        crate::spoke::entry::receipt::Receipt::Incomplete(outcomes) => ("incomplete", outcomes),
        crate::spoke::entry::receipt::Receipt::InFlight => ("in_flight", Vec::new()),
        crate::spoke::entry::receipt::Receipt::Unknown => ("unknown", Vec::new()),
    };
    let mut result = json!({
        "request_id": request_id,
        "state": state,
        "outcomes": outcomes,
    });
    // The digest is the caller's own request identity, not a decider result: an omitted one is
    // absent from the answer, never a null that the schema cannot admit.
    if let Some(digest) = digest {
        result["digest"] = json!(digest);
    }
    result
}

/// The facade's hydration port: the opened Mind's scope is the boundary. A handle naming another
/// Mind in a shared issuance table is not issued here and omits; the SPOKE face keeps the
/// session-wide `KnowledgeHydrationFace` lookup.
struct MindHydration<'a> {
    source: &'a ScopedKnowledge,
    mind: &'a str,
}

#[async_trait]
impl KnowledgeHydrationPort for MindHydration<'_> {
    async fn read_knowledge_hydration_span(
        &self,
        principal: &Principal,
        admitted: &Scope,
        handle: &HydrationHandle,
    ) -> SpokeResult<Option<KnowledgeHydrateSpan>> {
        match decode(&handle.entry_id) {
            Ok(decoded) if decoded.scope_id == self.mind => {}
            Ok(_) => return SpokeResult::Ok(None),
            Err(error) => return identity_refusal(error, "handles.entry_id"),
        }
        self.source.read_span(principal, admitted, handle).await
    }
}

/// The standard view and hydration entry one session shares with its faces.
pub struct ScopedKnowledge {
    port: Arc<MindKnowledgePort>,
    negotiation: Arc<SessionNegotiation>,
    /// `(v1 entry_id, revision) -> issuance`. The v1 id carries the Mind, so two Minds in one
    /// session never share a key and a later revision never replaces an old pin. Compact only:
    /// the issuing scope, the exact handles and their pinned read coordinates, no section text.
    issued: Mutex<HashMap<(String, u64), CompactIssuance>>,
    /// The current request's full catalogs, consumed once per entry by the catalog port. L0
    /// requests and legacy requests never populate it; the next request replaces what is left.
    active: Mutex<Option<PreparedRequest>>,
    /// The responder is serving a request that declared `knowledge_view`: the only signal the
    /// 0.20 responder gives a host before the store call, and the gate of the standard view
    /// routing only. Retirement reads [`SessionNegotiation`], never this bit.
    view_request: AtomicBool,
}

/// One key's long-lived pin: the issuing scope, the exact standard handles and the pinned
/// coordinates each names, never section text.
struct CompactIssuance {
    scope: Arc<Scope>,
    handles: Vec<IssuedHandle>,
    serialized_bytes: usize,
}

/// One standard handle and the pinned read coordinates it names.
#[derive(Clone, Serialize)]
struct IssuedHandle {
    standard: HydrationHandle,
    section: SectionHandle,
}

/// Everything one request prepares before any long-lived publication.
struct PreparedRequest {
    /// One shared scope per request, not per section.
    scope: Arc<Scope>,
    entries: Vec<PreparedEntry>,
}

/// One entry's catalog within the active request. `Deferred` and `Consumed` both hold no
/// catalog, but only `Consumed` means the catalog port took it: clearing the active request on
/// "no catalog" would discard the unbuilt catalogs of documents later in the sorted answer.
enum PreparedCatalog {
    /// A document's L1 catalog, not built yet; the catalog builder runs once for it.
    Deferred,
    /// Built and still available to the catalog port.
    Ready(KnowledgeViewSectionCatalog),
    /// Taken by the catalog port; the request must not answer from it again.
    Consumed,
}

/// One prepared entry: its v1 identity and, once the catalog builder runs, its full catalog and
/// the projection's exact handles.
struct PreparedEntry {
    /// The served entry under its v1 id.
    entry: KnowledgeEntry,
    /// The store/card id the catalog builder reads.
    local_id: String,
    revision: u64,
    /// The document collection when the entry is an admitted document card.
    collection: Option<String>,
    /// The entry's catalog availability within this request.
    catalog: PreparedCatalog,
    /// The catalog's pinned read coordinates, in catalog order.
    section_handles: Vec<SectionHandle>,
    /// The exact standard handles the projection produced, in outline order.
    handles: Vec<(HydrationHandle, SectionHandle)>,
}

impl PreparedEntry {
    /// Take this entry's built catalog for the catalog port. A deferred or already-consumed
    /// catalog answers `None` and stays in its state.
    fn take_catalog(&mut self) -> Option<KnowledgeViewSectionCatalog> {
        if !matches!(self.catalog, PreparedCatalog::Ready(_)) {
            return None;
        }
        match std::mem::replace(&mut self.catalog, PreparedCatalog::Consumed) {
            PreparedCatalog::Ready(catalog) => Some(catalog),
            _ => None,
        }
    }

    /// Whether the catalog port already took this entry's catalog.
    fn consumed(&self) -> bool {
        matches!(self.catalog, PreparedCatalog::Consumed)
    }
}

/// The compact record's measured form: the issuing scope and exact handles, never section text.
#[derive(Serialize)]
struct CompactRecord<'a> {
    scope: &'a Scope,
    handles: &'a [IssuedHandle],
}

impl ScopedKnowledge {
    pub fn new(port: Arc<MindKnowledgePort>, negotiation: Arc<SessionNegotiation>) -> Self {
        Self {
            port,
            negotiation,
            issued: Mutex::new(HashMap::new()),
            active: Mutex::new(None),
            view_request: AtomicBool::new(false),
        }
    }

    /// The responder is about to serve this connection's next knowledge request: clear the view
    /// routing bit a previous request (or a probe that failed before the store) left set, and
    /// drop the previous request's transient catalogs.
    ///
    /// shortcut: routing only. The responder dispatches each invoke on its own task, so two
    /// in-flight knowledge requests on one session can share this bit and this slot; exact
    /// per-request routing needs an upstream view-aware port seam. Retirement never reads the
    /// bit, so the guard's answer stays correct under concurrency.
    pub fn begin_request(&self) {
        self.finish_request();
    }

    /// The matching knowledge request is complete: clear the view routing bit and every catalog
    /// still held for that request. The pinned 0.20 responder gives the host no completion
    /// callback, so the daemon's per-session gate (T3) calls this after the signed response send;
    /// until then a request that never reaches its catalog port keeps a transient prepared
    /// request, but no catalog text it did not already build.
    pub fn finish_request(&self) {
        self.view_request.store(false, Ordering::SeqCst);
        *self.active.lock().expect("active request lock") = None;
    }

    /// The one standard-view refusal gate shared by the direct host methods and the wire port
    /// methods: a scope carrying a retired primary carrier or a mixed extension is refused before
    /// any store read.
    fn standard_view_gate(scope: &Scope) -> SpokeResult<()> {
        match view_request_refusal(scope) {
            Some(reject) => SpokeResult::Reject(reject),
            None => SpokeResult::Ok(()),
        }
    }

    /// Prepare one standard-view entry under the shared refusal gate.
    async fn prepare_standard_view_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<PreparedEntry> {
        if let SpokeResult::Reject(reject) = Self::standard_view_gate(scope) {
            return SpokeResult::Reject(reject);
        }
        let local = match local_id(scope, entry_id) {
            SpokeResult::Ok(local) => local,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        self.prepare_entry(scope, &local).await
    }

    /// Prepare one standard-view list under the shared refusal gate.
    async fn prepare_standard_view_list(&self, scope: &Scope) -> SpokeResult<Vec<PreparedEntry>> {
        if let SpokeResult::Reject(reject) = Self::standard_view_gate(scope) {
            return SpokeResult::Reject(reject);
        }
        self.prepare_list(scope).await
    }

    /// The standard view of one primary-collection entry named by its v1 id.
    ///
    /// Prepare the entry (and, for L1, one full catalog), project every prepared entry, and only
    /// then publish compact issuance. A failed projection publishes nothing.
    pub async fn view(
        &self,
        scope: &Scope,
        entry_id: &str,
        request: KnowledgeViewRequest,
    ) -> SpokeResult<KnowledgeViewEntry> {
        let validated = match validate_knowledge_view_request(&request) {
            SpokeResult::Ok(validated) => validated,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entry = match self.prepare_standard_view_entry(scope, entry_id).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut prepared = PreparedRequest {
            scope: Arc::new(scope.clone()),
            entries: vec![entry],
        };
        if wants_l1(&validated) {
            if let SpokeResult::Reject(reject) = self.build_catalogs(&mut prepared).await {
                return SpokeResult::Reject(reject);
            }
        }
        let mut views = match self.project_prepared(&mut prepared, &validated) {
            SpokeResult::Ok(views) => views,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = self.publish(&prepared) {
            return SpokeResult::Reject(reject);
        }
        match views.pop() {
            Some(view) => SpokeResult::Ok(view),
            None => not_issued(),
        }
    }

    /// The standard view of the primary collection: the bare list's non-document rows plus one
    /// item per document card, each under its v1 id, sorted by that id (section 3.6).
    pub async fn list(
        &self,
        scope: &Scope,
        request: KnowledgeViewRequest,
    ) -> SpokeResult<Vec<KnowledgeViewEntry>> {
        let validated = match validate_knowledge_view_request(&request) {
            SpokeResult::Ok(validated) => validated,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entries = match self.prepare_standard_view_list(scope).await {
            SpokeResult::Ok(entries) => entries,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut prepared = PreparedRequest {
            scope: Arc::new(scope.clone()),
            entries,
        };
        if wants_l1(&validated) {
            if let SpokeResult::Reject(reject) = self.build_catalogs(&mut prepared).await {
                return SpokeResult::Reject(reject);
            }
        }
        let views = match self.project_prepared(&mut prepared, &validated) {
            SpokeResult::Ok(views) => views,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = self.publish(&prepared) {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok(views)
    }

    /// The pinned span the exact issued handle names, re-authorized as the session principal on
    /// the issuing scope. An unissued `(v1 id, revision)` or section, or a handle whose label,
    /// size, range or digest was altered, omits.
    pub async fn read_span(
        &self,
        principal: &Principal,
        scope: &Scope,
        handle: &HydrationHandle,
    ) -> SpokeResult<Option<KnowledgeHydrateSpan>> {
        // The scope in the table is the one an earlier read authorized for this caller; a
        // principal that is not its bound caller is a foreign handle, answered as absent.
        if bound_caller(scope) != Some(principal.principal_id.as_str()) {
            return SpokeResult::Ok(None);
        }
        let issued = {
            let issued = self.issued.lock().expect("issued table lock");
            issued
                .get(&(handle.entry_id.clone(), handle.revision))
                .and_then(|issuance| {
                    issuance
                        .handles
                        .iter()
                        .find(|issued| same_handle(&issued.standard, handle))
                        .map(|issued| issued.section.clone())
                })
        };
        let Some(section) = issued else {
            // Not an exact handle this session issued: the standard's one generic absence.
            return SpokeResult::Ok(None);
        };
        let layered = match self.port.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let hydrated = match layered.hydrate(&section).await {
            SpokeResult::Ok(hydrated) => hydrated,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match String::from_utf8(hydrated.bytes) {
            Ok(text) => SpokeResult::Ok(Some(KnowledgeHydrateSpan {
                handle: handle.clone(),
                text,
            })),
            Err(_) => spoke_reject(
                SpokeRejectCode::InvalidInput,
                "a pinned section is not UTF-8 text",
                None,
            ),
        }
    }

    /// Hydrate the exact handles this opened Mind issued. The facade's own scope is the
    /// boundary: a handle naming another Mind in a shared issuance table is not issued here and
    /// omits, while the SPOKE face keeps its session-wide multi-Mind lookup.
    pub async fn hydrate(
        &self,
        principal: &Principal,
        scope: &Scope,
        handles: Vec<HydrationHandle>,
    ) -> SpokeResult<KnowledgeHydrateResponse> {
        let port = MindHydration {
            source: self,
            mind: &scope.scope_id,
        };
        let request = json!({ "handles": handles });
        hydrate_knowledge(&port, principal, scope, &request).await
    }

    /// The wire container read: one selection pass, the same derivation and the tool's wire
    /// value. The handler calls this entry so it never validates the selection twice.
    pub async fn container_wire(
        &self,
        scope: &Scope,
        collection: Option<&str>,
        path: &str,
        layers: &[String],
        after: Option<ContainerAfter>,
    ) -> SpokeResult<Value> {
        let after = after.map(ContainerAfter::into_cursor);
        carrier::read_container_view(&self.port, scope, collection, path, layers, after.as_ref())
            .await
    }

    /// The retained M24 container read: one admitted scope's bounded L0 card and L1 child
    /// navigation, with the wire tool's own layer rules and the typed view it derives.
    pub async fn container(
        &self,
        scope: &Scope,
        collection: Option<&str>,
        path: &str,
        layers: &[carrier::ViewLayer],
        after: Option<ContainerAfter>,
    ) -> SpokeResult<ContainerView> {
        let after = after.map(ContainerAfter::into_cursor);
        carrier::container_view(&self.port, scope, collection, path, layers, after.as_ref()).await
    }

    /// The retained M24 history read: one document version inside the admitted read set, answered
    /// as the tool's wire value. The scope's bound caller and tenant are the only identity, so no
    /// separately supplied principal can diverge from the scope.
    pub async fn history(
        &self,
        scope: &Scope,
        document: &DocumentRef,
        revision: u64,
    ) -> SpokeResult<Value> {
        let Some(repos) = self.port.repos() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the served history face was built over a document-store cache of another authority root",
                None,
            );
        };
        let history = MindHistoryReads::new(Arc::clone(self.port.authorities()), Arc::clone(repos));
        let revision = match history.history_scoped(scope, document, revision).await {
            SpokeResult::Ok(revision) => revision,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let bytes = match String::from_utf8(revision.bytes) {
            Ok(bytes) => bytes,
            Err(_) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    "the replayed document is not UTF-8",
                    None,
                )
            }
        };
        SpokeResult::Ok(json!({
            "entity_id": document.entry_id,
            "entity_kind": "knowledge_entry",
            "collection": document.collection,
            "revision": revision.version.version,
            "deleted": revision.deleted,
            "bytes": bytes,
        }))
    }

    /// The retained M24 delete: the write gate's own steps, answering the tombstone projection.
    pub async fn delete(
        &self,
        scope: &Scope,
        document: &DocumentRef,
        request_id: &str,
    ) -> SpokeResult<DeletedDocument> {
        self.port.delete_document(scope, document, request_id).await
    }

    /// The retained M24 receipt lookup: the decider's state and whether this call wrote it.
    pub async fn write_receipt(
        &self,
        scope: &Scope,
        request_id: &str,
        digest: Option<&str>,
    ) -> SpokeResult<ServedWriteReceipt> {
        self.port.write_receipt(scope, request_id, digest).await
    }

    /// One entry's standard preparation: its v1 identity and, for an entry without sections, the
    /// standard's empty catalog. A document card defers its catalog to the L1 phase.
    async fn prepare_entry(&self, scope: &Scope, local: &str) -> SpokeResult<PreparedEntry> {
        let (served, collection) = match self.served_entry(scope, local).await {
            SpokeResult::Ok(served) => served,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entry = match identify(scope, served) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let revision = match pinned_revision(&entry) {
            SpokeResult::Ok(revision) => revision,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let catalog = match collection {
            None => PreparedCatalog::Ready(empty_catalog(&entry.entry_id, revision)),
            Some(_) => PreparedCatalog::Deferred,
        };
        SpokeResult::Ok(PreparedEntry {
            entry,
            local_id: local.to_owned(),
            revision,
            collection,
            catalog,
            section_handles: Vec::new(),
            handles: Vec::new(),
        })
    }

    /// The standard list preparation: non-document rows from the bare list plus one item per
    /// document card, each under its v1 id and sorted by that id ascending (section 3.6). No
    /// catalog is built here; a document card carries its collection for the L1 phase.
    async fn prepare_list(&self, scope: &Scope) -> SpokeResult<Vec<PreparedEntry>> {
        let layered = match self.port.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return layer_refusal(error, &scope.scope_id),
        };
        // The storage ref bound is 64 bytes. A longer collection names no document ref at all,
        // so its rows still list while its card source is empty (V32's 65-byte Mind). The bare
        // list itself is unchanged: it keeps its own catch-up and its own answer.
        let encodable = collection.len() <= 64;
        let rows = if encodable {
            match self.port.list_scoped_knowledge_entries(scope).await {
                SpokeResult::Ok(rows) => rows,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        } else {
            match self.port.rows(scope).await {
                SpokeResult::Ok(rows) => rows,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let cards = if encodable {
            match layered.l0(&collection, None).await {
                Ok(cards) => cards,
                Err(error) => return layer_refusal(error, &collection),
            }
        } else {
            Vec::new()
        };
        let mut entries = Vec::with_capacity(rows.len() + cards.len());
        for row in rows {
            let revision = match pinned_revision(&row) {
                SpokeResult::Ok(revision) => revision,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let local_id = row.entry_id.clone();
            let entry = match identify(scope, row) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            entries.push(PreparedEntry {
                catalog: PreparedCatalog::Ready(empty_catalog(&entry.entry_id, revision)),
                entry,
                local_id,
                revision,
                collection: None,
                section_handles: Vec::new(),
                handles: Vec::new(),
            });
        }
        for card in cards {
            let local = match document_entry(&card) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            match filter_knowledge_entries_by_scope(std::slice::from_ref(&local), scope) {
                SpokeResult::Ok(visible) if visible.is_empty() => continue,
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            let revision = match pinned_revision(&local) {
                SpokeResult::Ok(revision) => revision,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let local_id = local.entry_id.clone();
            let entry = match identify(scope, local) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            entries.push(PreparedEntry {
                entry,
                local_id,
                revision,
                collection: Some(collection.clone()),
                catalog: PreparedCatalog::Deferred,
                section_handles: Vec::new(),
                handles: Vec::new(),
            });
        }
        entries.sort_by(|left, right| left.entry.entry_id.cmp(&right.entry.entry_id));
        SpokeResult::Ok(entries)
    }

    /// One primary-collection id's standard entry and the document collection its catalog reads.
    ///
    /// Document visibility is the same admitted L0 card path the standard list uses: a document
    /// with an admitted, disclosed card takes the card's shape and pinned revision. A document
    /// without such a card answers absent and its file-backed data is never read. Every other
    /// entry is its authorized row with no sections.
    async fn served_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<(KnowledgeEntry, Option<String>)> {
        let layered = match self.port.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return layer_refusal(error, entry_id),
        };
        // The storage ref bound is 64 bytes; a longer collection names no document ref at all,
        // so it has no card and never needs the catch-up (V32's 65-byte Mind).
        let encodable = collection.len() <= 64;
        if encodable {
            if let SpokeResult::Reject(reject) = self.port.ensure(scope, &collection).await {
                return SpokeResult::Reject(reject);
            }
            match layered.card_by_id(&collection, entry_id).await {
                Ok(Some(card)) => {
                    let entry = match document_entry(&card) {
                        SpokeResult::Ok(entry) => entry,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
                        SpokeResult::Ok(visible) if visible.is_empty() => {
                            return absent_entry(entry_id);
                        }
                        SpokeResult::Ok(_) => {}
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                    return SpokeResult::Ok((entry, Some(collection)));
                }
                Ok(None) => {}
                Err(error) => return layer_refusal(error, entry_id),
            }
        }
        // No admitted/disclosed card: a document answers absent without its file-backed row; a
        // non-document entry is its authorized row with an empty catalog.
        let row = match self.port.row(scope, entry_id).await {
            SpokeResult::Ok(row) => row,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if row.entry_type == DOCUMENT_TYPE {
            return absent_entry(entry_id);
        }
        match filter_knowledge_entries_by_scope(std::slice::from_ref(&row), scope) {
            SpokeResult::Ok(visible) if visible.is_empty() => absent_entry(entry_id),
            SpokeResult::Ok(_) => SpokeResult::Ok((row, None)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Build every deferred document catalog in one prepared request, each through the batch
    /// builder: one admitted pinned read and compile per document, never a section loop.
    async fn build_catalogs(&self, prepared: &mut PreparedRequest) -> SpokeResult<()> {
        if prepared
            .entries
            .iter()
            .all(|entry| !matches!(entry.catalog, PreparedCatalog::Deferred))
        {
            return SpokeResult::Ok(());
        }
        let layered = match self.port.layered_read(&prepared.scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for entry in &mut prepared.entries {
            if !matches!(entry.catalog, PreparedCatalog::Deferred) {
                continue;
            }
            let Some(collection) = entry.collection.clone() else {
                continue;
            };
            let sections = match layered
                .view_catalog(&collection, &entry.local_id, entry.revision)
                .await
            {
                SpokeResult::Ok(sections) => sections,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            entry.catalog = PreparedCatalog::Ready(KnowledgeViewSectionCatalog {
                entry_id: entry.entry.entry_id.clone(),
                revision: entry.revision,
                sections: sections.iter().map(|view| view.section.clone()).collect(),
            });
            entry.section_handles = sections.into_iter().map(|view| view.handle).collect();
        }
        SpokeResult::Ok(())
    }

    /// Project every prepared entry with the request's validated layers. Any failure discards
    /// the whole request: nothing was published yet. The projection's exact handles are what the
    /// publish phase records.
    fn project_prepared(
        &self,
        prepared: &mut PreparedRequest,
        validated: &ValidatedKnowledgeViewRequest,
    ) -> SpokeResult<Vec<KnowledgeViewEntry>> {
        let mut views = Vec::with_capacity(prepared.entries.len());
        for entry in &mut prepared.entries {
            let catalog = match &entry.catalog {
                PreparedCatalog::Ready(catalog) => catalog.clone(),
                PreparedCatalog::Deferred | PreparedCatalog::Consumed => {
                    empty_catalog(&entry.entry.entry_id, entry.revision)
                }
            };
            let view = match project_knowledge_view_entry(&entry.entry, validated, &catalog) {
                SpokeResult::Ok(view) => view,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            entry.handles = match view.outline.as_ref() {
                Some(outline) => outline
                    .iter()
                    .cloned()
                    .zip(entry.section_handles.iter().cloned())
                    .collect(),
                None => Vec::new(),
            };
            views.push(view);
        }
        SpokeResult::Ok(views)
    }

    /// Publish the request's compact issuance atomically after every projection succeeded. Over
    /// any session bound the whole request refuses and nothing from it is published; old pins are
    /// never evicted. An entry without handles (L0, or no sections) issues nothing.
    fn publish(&self, prepared: &PreparedRequest) -> SpokeResult<()> {
        let mut records = Vec::new();
        for entry in &prepared.entries {
            if entry.handles.is_empty() {
                continue;
            }
            let handles: Vec<IssuedHandle> = entry
                .handles
                .iter()
                .map(|(standard, section)| IssuedHandle {
                    standard: standard.clone(),
                    section: section.clone(),
                })
                .collect();
            let Ok(serialized) = serde_json::to_vec(&CompactRecord {
                scope: prepared.scope.as_ref(),
                handles: &handles,
            }) else {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    "a compact issuance record",
                    None,
                );
            };
            records.push((
                (entry.entry.entry_id.clone(), entry.revision),
                CompactIssuance {
                    scope: Arc::clone(&prepared.scope),
                    serialized_bytes: serialized.len(),
                    handles,
                },
            ));
        }
        if records.is_empty() {
            return SpokeResult::Ok(());
        }
        let mut issued = self.issued.lock().expect("issued table lock");
        let (keys, handles, bytes) = budget_totals(&issued, &records);
        if !within_issuance_budget(keys, handles, bytes) {
            return issuance_budget();
        }
        for (key, record) in records {
            issued.insert(key, record);
        }
        SpokeResult::Ok(())
    }

    /// Consume one prepared catalog from the active request, once, for the responder's
    /// projection. The text is dropped with the returned value; when that was the last built
    /// catalog, the active slot is left empty. `None` when this request has no built catalog for
    /// the key.
    fn take_active_catalog(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> Option<KnowledgeViewSectionCatalog> {
        let mut active = self.active.lock().expect("active request lock");
        let prepared = active.as_mut()?;
        let catalog = prepared
            .entries
            .iter_mut()
            .find(|entry| entry.entry.entry_id == entry_id && entry.revision == revision)
            .and_then(PreparedEntry::take_catalog)?;
        if prepared.entries.iter().all(PreparedEntry::consumed) {
            *active = None;
        }
        Some(catalog)
    }

    /// The catalog an old pin's `(v1 entry_id, revision)` names, rebuilt from its issuing scope
    /// through the same batch builder. The pin carries no text, so this is the only way the
    /// catalog port answers after the request that built it: one pinned read and compile.
    async fn catalog_for_pin(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let scope = {
            let issued = self.issued.lock().expect("issued table lock");
            match issued.get(&(entry_id.to_owned(), revision)) {
                Some(issuance) => Arc::clone(&issuance.scope),
                None => return not_issued(),
            }
        };
        let local = match local_id(&scope, entry_id) {
            SpokeResult::Ok(local) => local,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let layered = match self.port.layered_read(&scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return layer_refusal(error, entry_id),
        };
        let sections = match layered.view_catalog(&collection, &local, revision).await {
            SpokeResult::Ok(sections) => sections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(KnowledgeViewSectionCatalog {
            entry_id: entry_id.to_owned(),
            revision,
            sections: sections.into_iter().map(|view| view.section).collect(),
        })
    }
}

/// Decode a request's v1 id and require it to name the request's Mind.
fn local_id(scope: &Scope, entry_id: &str) -> SpokeResult<String> {
    match decode(entry_id) {
        Ok(identity) if identity.scope_id == scope.scope_id => SpokeResult::Ok(identity.entry_id),
        Ok(_) => scope_mismatch(),
        Err(error) => identity_refusal(error, "entry_id"),
    }
}

/// Rewrite a served entry's local id as its v1 id.
fn identify(scope: &Scope, mut entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry> {
    match encode(&scope.scope_id, &entry.entry_id) {
        Ok(identity) => {
            entry.entry_id = identity;
            SpokeResult::Ok(entry)
        }
        Err(error) => identity_refusal(error, "entry_id"),
    }
}

/// The named identity refusal (`ENTRY_ID_BARE` / `ENTRY_ID_MALFORMED` / `ENTRY_ID_UNENCODABLE`).
fn identity_refusal<T>(error: IdError, field: &str) -> SpokeResult<T> {
    let reason = match error {
        IdError::Bare => "ENTRY_ID_BARE",
        IdError::Malformed => "ENTRY_ID_MALFORMED",
        IdError::Unencodable => "ENTRY_ID_UNENCODABLE",
    };
    let mut details = serde_json::Map::new();
    details.insert(
        "field".to_owned(),
        serde_json::Value::String(field.to_owned()),
    );
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String(reason.to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the standard entry id is not a canonical v1 identity",
        Some(details),
    )
}

/// The routing refusal for a valid v1 id that names another Mind than the request.
fn scope_mismatch<T>() -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "field".to_owned(),
        serde_json::Value::String("entry_id".to_owned()),
    );
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("ENTRY_ID_SCOPE_MISMATCH".to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the standard entry id names another Mind than the request",
        Some(details),
    )
}

/// The exact standard layer pair a catalog projection needs to emit one handle per section.
fn l1_request() -> ValidatedKnowledgeViewRequest {
    ValidatedKnowledgeViewRequest {
        layers: vec![KnowledgeViewEntryLayer::L0, KnowledgeViewEntryLayer::L1],
    }
}

/// Whether the validated request asks for an L1 catalog.
fn wants_l1(request: &ValidatedKnowledgeViewRequest) -> bool {
    request.layers.contains(&KnowledgeViewEntryLayer::L1)
}

/// One entry's catalog with no sections: the standard projects it with an empty outline.
fn empty_catalog(entry_id: &str, revision: u64) -> KnowledgeViewSectionCatalog {
    KnowledgeViewSectionCatalog {
        entry_id: entry_id.to_owned(),
        revision,
        sections: Vec::new(),
    }
}

/// The session totals after replacing `records` in `issued`: distinct keys, compact handles and
/// serialized record bytes, never section text.
fn budget_totals(
    issued: &HashMap<(String, u64), CompactIssuance>,
    records: &[((String, u64), CompactIssuance)],
) -> (usize, usize, usize) {
    let mut keys = issued.len();
    let mut handles = issued
        .values()
        .map(|record| record.handles.len())
        .sum::<usize>();
    let mut bytes = issued
        .values()
        .map(|record| record.serialized_bytes)
        .sum::<usize>();
    for (key, record) in records {
        if let Some(replaced) = issued.get(key) {
            handles -= replaced.handles.len();
            bytes -= replaced.serialized_bytes;
        } else {
            keys += 1;
        }
        handles += record.handles.len();
        bytes += record.serialized_bytes;
    }
    (keys, handles, bytes)
}

/// Whether the session stays inside every owner-approved issuance bound.
fn within_issuance_budget(keys: usize, handles: usize, bytes: usize) -> bool {
    keys <= SESSION_ISSUANCE_KEYS
        && handles <= SESSION_ISSUANCE_HANDLES
        && bytes <= SESSION_ISSUANCE_BYTES
}

/// The one named budget refusal: the whole standard L1 request is refused and nothing from it is
/// published.
fn issuance_budget<T>() -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "field".to_owned(),
        serde_json::Value::String("knowledge_view".to_owned()),
    );
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("SESSION_ISSUANCE_BUDGET".to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the session's compact issuance budget is exhausted",
        Some(details),
    )
}

/// A candidate without a concrete in-domain revision keeps the shared projector's frozen refusal.
fn pinned_revision(entry: &KnowledgeEntry) -> SpokeResult<u64> {
    match entry.revision {
        Some(revision) if revision <= MAX_REVISION => SpokeResult::Ok(revision),
        _ => {
            let mut details = serde_json::Map::new();
            details.insert(
                "entry_id".to_owned(),
                serde_json::Value::String(entry.entry_id.clone()),
            );
            details.insert(
                "field".to_owned(),
                serde_json::Value::String("revision".to_owned()),
            );
            details.insert(
                "capability".to_owned(),
                serde_json::Value::String(KNOWLEDGE_VIEW_CAPABILITY.to_owned()),
            );
            spoke_reject(
                SpokeRejectCode::InvalidPacketInput,
                "knowledge view candidate requires a concrete revision",
                Some(details),
            )
        }
    }
}

/// One absent primary-collection id: no admitted/disclosed card and no document data.
fn absent_entry<T>(entry_id: &str) -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::KnowledgeEntryNotFound,
        message: format!("no knowledge entry {entry_id} in the admitted scope"),
        details: None,
    })
}

/// The standard's one generic catalog absence.
fn not_issued<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::KnowledgeEntryNotFound,
        message: "no knowledge view catalog was issued for this entry revision".to_owned(),
        details: None,
    })
}

/// Whether two standard handles are byte-for-byte the same handle (every member, not only the
/// identifiers). The generated handle has no `PartialEq`, so its wire value is the comparison.
fn same_handle(left: &HydrationHandle, right: &HydrationHandle) -> bool {
    match (serde_json::to_value(left), serde_json::to_value(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

#[async_trait]
impl StandardKnowledgeSource for ScopedKnowledge {
    fn note_view_request(&self) {
        self.view_request.store(true, Ordering::SeqCst);
    }

    async fn issued_catalog(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        // A catalog this request already built is consumed once for the responder's projection.
        if let Some(catalog) = self.take_active_catalog(entry_id, revision) {
            return SpokeResult::Ok(catalog);
        }
        let prepared = self.active.lock().expect("active request lock").take();
        if let Some(mut prepared) = prepared {
            let ours = prepared
                .entries
                .iter()
                .any(|entry| entry.entry.entry_id == entry_id && entry.revision == revision);
            if ours {
                let triggering = prepared
                    .entries
                    .iter()
                    .find(|entry| entry.entry.entry_id == entry_id && entry.revision == revision);
                let deferred = triggering
                    .is_some_and(|entry| matches!(entry.catalog, PreparedCatalog::Deferred));
                if deferred {
                    // The first L1 catalog call builds every deferred catalog of this request,
                    // then projects and publishes it atomically: a failed build or projection
                    // publishes nothing and discards the request.
                    if let SpokeResult::Reject(reject) = self.build_catalogs(&mut prepared).await {
                        return SpokeResult::Reject(reject);
                    }
                    if let SpokeResult::Reject(reject) =
                        self.project_prepared(&mut prepared, &l1_request())
                    {
                        return SpokeResult::Reject(reject);
                    }
                    if let SpokeResult::Reject(reject) = self.publish(&prepared) {
                        return SpokeResult::Reject(reject);
                    }
                }
                // Consume the triggering catalog before restoring the request: the responder
                // projects with this value once and never asks for that entry again. Only still
                // unconsumed entries stay active, so an unbuilt document later in the sorted
                // answer never loses the request, and the slot empties with the last entry.
                let catalog = prepared
                    .entries
                    .iter_mut()
                    .find(|entry| entry.entry.entry_id == entry_id && entry.revision == revision)
                    .and_then(PreparedEntry::take_catalog);
                let remaining = prepared.entries.iter().any(|entry| !entry.consumed());
                *self.active.lock().expect("active request lock") = remaining.then_some(prepared);
                if let Some(catalog) = catalog {
                    return SpokeResult::Ok(catalog);
                }
                // The entry was consumed earlier: answer from its compact pin, or the standard's
                // generic absence when no pin was ever issued.
                return self.catalog_for_pin(entry_id, revision).await;
            }
            *self.active.lock().expect("active request lock") = Some(prepared);
        }
        self.catalog_for_pin(entry_id, revision).await
    }

    async fn issued_span(
        &self,
        principal: &Principal,
        handle: &HydrationHandle,
    ) -> SpokeResult<Option<KnowledgeHydrateSpan>> {
        if let Err(error) = decode(&handle.entry_id) {
            return identity_refusal(error, "handles.entry_id");
        }
        let scope = {
            let issued = self.issued.lock().expect("issued table lock");
            match issued.get(&(handle.entry_id.clone(), handle.revision)) {
                Some(issuance) => Arc::clone(&issuance.scope),
                None => return SpokeResult::Ok(None),
            }
        };
        self.read_span(principal, &scope, handle).await
    }
}

#[async_trait]
impl ScopedKnowledgePort for ScopedKnowledge {
    /// A request that declared `knowledge_view` is prepared here: its retired or mixed extension
    /// carriers are refused before the store, its v1 id decodes before any read, and the served
    /// entry is prepared for the responder's later catalog call. L0 requests never reach the
    /// catalog builder because the responder only calls the catalog port for L1.
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        let view = self.view_request.swap(false, Ordering::SeqCst);
        if view {
            let entry = match self.prepare_standard_view_entry(scope, entry_id).await {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let served = entry.entry.clone();
            *self.active.lock().expect("active request lock") = Some(PreparedRequest {
                scope: Arc::new(scope.clone()),
                entries: vec![entry],
            });
            return SpokeResult::Ok(served);
        }
        if self.negotiation.negotiated() {
            if let Some(reject) = retired_primary_carrier(scope) {
                return SpokeResult::Reject(reject);
            }
        }
        self.port.get_scoped_knowledge_entry(scope, entry_id).await
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        self.port
            .put_scoped_knowledge_entry(scope, entry, expected_base_revision)
            .await
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        let view = self.view_request.swap(false, Ordering::SeqCst);
        if view {
            let entries = match self.prepare_standard_view_list(scope).await {
                SpokeResult::Ok(entries) => entries,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let served = entries
                .iter()
                .map(|entry| entry.entry.clone())
                .collect::<Vec<_>>();
            *self.active.lock().expect("active request lock") = Some(PreparedRequest {
                scope: Arc::new(scope.clone()),
                entries,
            });
            return SpokeResult::Ok(served);
        }
        if self.negotiation.negotiated() {
            if let Some(reject) = retired_primary_carrier(scope) {
                return SpokeResult::Reject(reject);
            }
        }
        self.port.list_scoped_knowledge_entries(scope).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issuance(bytes: usize) -> CompactIssuance {
        CompactIssuance {
            scope: Arc::new(
                serde_json::from_value(json!({ "scope_id": "spc_wren" })).expect("scope JSON"),
            ),
            handles: Vec::new(),
            serialized_bytes: bytes,
        }
    }

    /// The distinct-key bound is exclusive above 1024, re-issuing one key never grows it, and the
    /// byte total replaces the old record rather than adding to it.
    #[test]
    fn the_session_issuance_budget_bounds_keys_and_bytes() {
        let mut issued = HashMap::new();
        for index in 0..SESSION_ISSUANCE_KEYS - 1 {
            issued.insert((format!("v1:a:{index}"), 1), issuance(1));
        }
        let last = vec![(
            (format!("v1:a:{}", SESSION_ISSUANCE_KEYS - 1), 1),
            issuance(1),
        )];
        let (keys, handles, bytes) = budget_totals(&issued, &last);
        assert!(
            within_issuance_budget(keys, handles, bytes),
            "1024 distinct keys is the last valid session"
        );
        for (key, record) in last {
            issued.insert(key, record);
        }
        let overflow = vec![((String::from("v1:a:overflow"), 1), issuance(1))];
        let (keys, handles, bytes) = budget_totals(&issued, &overflow);
        assert!(!within_issuance_budget(keys, handles, bytes), "1025 keys");

        let again = vec![((String::from("v1:a:0"), 1), issuance(2))];
        let (keys, _, bytes) = budget_totals(&issued, &again);
        assert_eq!(keys, SESSION_ISSUANCE_KEYS);
        assert_eq!(bytes, SESSION_ISSUANCE_KEYS + 1);
    }

    #[test]
    fn the_session_issuance_budget_bounds_handles_and_serialized_bytes() {
        assert!(within_issuance_budget(0, SESSION_ISSUANCE_HANDLES, 0));
        assert!(!within_issuance_budget(0, SESSION_ISSUANCE_HANDLES + 1, 0));
        assert!(within_issuance_budget(0, 0, SESSION_ISSUANCE_BYTES));
        assert!(!within_issuance_budget(0, 0, SESSION_ISSUANCE_BYTES + 1));
    }

    #[test]
    fn the_budget_refusal_names_the_session_reason() {
        let reject = match issuance_budget::<()>() {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(()) => panic!("the budget refusal"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        let details = reject.details.expect("the named field");
        assert_eq!(details["field"], json!("knowledge_view"));
        assert_eq!(details["reason"], json!("SESSION_ISSUANCE_BUDGET"));
    }
}
