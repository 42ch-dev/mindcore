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
use std::sync::{Arc, Mutex, OnceLock, Weak};

use async_trait::async_trait;

use mindcore_knowledge::standard_id::{decode, encode, Error as IdError};
use mindcore_spi::knowledge::SectionHandle;
use mindcore_spoke::{
    document_entry, layer_refusal, retired_primary_carrier, view_request_refusal,
    MindKnowledgePort, ServedLayeredRead, StandardKnowledgeSource, DOCUMENT_TYPE,
};
use mindcore_sqlite::bound_caller;
use spoke_connect::core::{negotiated_capabilities, CAPABILITY_SPOKE_KNOWLEDGE_VIEW};
use spoke_connect::remote::ConnectResponder;
use spoke_operations::{
    filter_knowledge_entries_by_scope, project_knowledge_view_entry, spoke_reject,
    validate_knowledge_view_request, KnowledgeViewSectionCatalog, ScopedKnowledgePort, SpokeReject,
    SpokeRejectCode, SpokeResult, ValidatedKnowledgeViewRequest, KNOWLEDGE_VIEW_CAPABILITY,
};
use spoke_schemas::{
    HydrationHandle, KnowledgeEntry, KnowledgeHydrateSpan, KnowledgeViewEntry,
    KnowledgeViewEntryLayer, KnowledgeViewRequest, Principal, Scope,
};

/// Largest exact revision the standard view domain carries (`2^53`).
const MAX_REVISION: u64 = 1 << 53;

/// The per-connection negotiation fact: whether this responder and its dialer agreed on
/// `spoke-knowledge-view`.
///
/// SPOKE 0.20 gives the serving ports no per-request capability context, but the responder's
/// public `remote_manifest()` plus [`negotiated_capabilities`] reconstruct exactly the
/// intersection its dispatch gate uses. The host binds the responder once, and the first
/// retirement decision reads and caches it; the fact is per connection, not per request, so no
/// probe can leak into a later request.
pub struct SessionNegotiation {
    local: Vec<String>,
    responder: OnceLock<Weak<ConnectResponder>>,
    /// 0 unknown, 1 negotiated, 2 not negotiated.
    state: AtomicU8,
}

impl SessionNegotiation {
    pub fn new(local: Vec<String>) -> Self {
        Self {
            local,
            responder: OnceLock::new(),
            state: AtomicU8::new(0),
        }
    }

    /// The host binds the connection's responder after creating it. Until then the connection
    /// has no negotiation fact, and the conservative answer is "not negotiated".
    pub fn bind(&self, responder: &Arc<ConnectResponder>) {
        let _ = self.responder.set(Arc::downgrade(responder));
    }

    /// Whether this connection negotiated `spoke-knowledge-view`.
    ///
    /// An unbound responder or a session not yet established answers false without caching: a
    /// knowledge invoke cannot be dispatched before the manifest is recorded, so the first real
    /// decision is definitive.
    pub fn negotiated(&self) -> bool {
        match self.state.load(Ordering::Acquire) {
            1 => true,
            2 => false,
            _ => {
                let Some(responder) = self.responder.get().and_then(Weak::upgrade) else {
                    return false;
                };
                let Some(remote) = responder.remote_manifest() else {
                    return false;
                };
                let view = negotiated_capabilities(&self.local, &remote.capabilities)
                    .iter()
                    .any(|capability| capability == CAPABILITY_SPOKE_KNOWLEDGE_VIEW);
                self.state
                    .store(if view { 1 } else { 2 }, Ordering::Release);
                view
            }
        }
    }
}

/// The standard view and hydration entry one session shares with its faces.
pub struct ScopedKnowledge {
    port: Arc<MindKnowledgePort>,
    negotiation: Arc<SessionNegotiation>,
    /// `(v1 entry_id, revision) -> issuance`. The v1 id carries the Mind, so two Minds in one
    /// session never share a key and a later revision never replaces an issued catalog.
    issued: Mutex<HashMap<(String, u64), IssuedView>>,
    /// The responder is serving a request that declared `knowledge_view`: the only signal the
    /// 0.20 responder gives a host before the store call, and the gate of the standard view
    /// routing only. Retirement reads [`SessionNegotiation`], never this bit.
    view_request: AtomicBool,
}

struct IssuedView {
    scope: Scope,
    catalog: KnowledgeViewSectionCatalog,
    /// The exact standard handle and the pinned read handle it names, in catalog order.
    sections: Vec<(HydrationHandle, SectionHandle)>,
}

impl ScopedKnowledge {
    pub fn new(port: Arc<MindKnowledgePort>, negotiation: Arc<SessionNegotiation>) -> Self {
        Self {
            port,
            negotiation,
            issued: Mutex::new(HashMap::new()),
            view_request: AtomicBool::new(false),
        }
    }

    /// The responder is about to serve this connection's next knowledge request: clear the view
    /// routing bit a previous request (or a probe that failed before the store) left set.
    ///
    /// shortcut: routing only. The responder dispatches each invoke on its own task, so two
    /// in-flight knowledge requests on one session can share this bit; exact per-request routing
    /// needs an upstream view-aware port seam. Retirement never reads it, so the guard's answer
    /// stays correct under concurrency.
    pub fn begin_request(&self) {
        self.view_request.store(false, Ordering::SeqCst);
    }

    /// The standard view of one primary-collection entry named by its v1 id.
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
        let local = match local_id(scope, entry_id) {
            SpokeResult::Ok(local) => local,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let (entry, source) = match self.served_entry(scope, &local).await {
            SpokeResult::Ok(served) => served,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entry = match identify(scope, entry) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let catalog = match self.issue(scope, &local, &entry, source).await {
            SpokeResult::Ok(catalog) => catalog,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        project_knowledge_view_entry(&entry, &validated, &catalog)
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
        let served = match self.standard_list(scope).await {
            SpokeResult::Ok(served) => served,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut views = Vec::with_capacity(served.len());
        for (entry, catalog) in &served {
            match project_knowledge_view_entry(entry, &validated, catalog) {
                SpokeResult::Ok(view) => views.push(view),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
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
                .and_then(|issued| {
                    issued
                        .sections
                        .iter()
                        .find(|(standard, _)| same_handle(standard, handle))
                        .cloned()
                })
        };
        let Some((standard, section)) = issued else {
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
                handle: standard,
                text,
            })),
            Err(_) => spoke_reject(
                SpokeRejectCode::InvalidInput,
                "a pinned section is not UTF-8 text",
                None,
            ),
        }
    }

    /// The catalog issued for a `(v1 entry_id, revision)` key.
    ///
    /// The v1 id carries the Mind, so the key is unique within the session and the lookup is
    /// exact. An unissued key answers `KNOWLEDGE_ENTRY_NOT_FOUND`.
    fn catalog(&self, entry_id: &str, revision: u64) -> SpokeResult<KnowledgeViewSectionCatalog> {
        match self
            .issued
            .lock()
            .expect("issued table lock")
            .get(&(entry_id.to_owned(), revision))
        {
            Some(issued) => SpokeResult::Ok(issued.catalog.clone()),
            None => not_issued(),
        }
    }

    /// The standard list: non-document rows from the bare list plus one item per document card,
    /// identified as v1 ids and sorted by that id ascending (section 3.6).
    async fn standard_list(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<(KnowledgeEntry, KnowledgeViewSectionCatalog)>> {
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
        let mut served = Vec::with_capacity(rows.len() + cards.len());
        for row in rows {
            let revision = match pinned_revision(&row) {
                SpokeResult::Ok(revision) => revision,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let entry = match identify(scope, row) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let catalog = self.record_empty(scope, &entry.entry_id, revision);
            served.push((entry, catalog));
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
            let entry = match identify(scope, local) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let catalog = match self
                .record_catalog(
                    &layered,
                    &collection,
                    scope,
                    &card.entry_id,
                    &entry,
                    revision,
                )
                .await
            {
                SpokeResult::Ok(catalog) => catalog,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            served.push((entry, catalog));
        }
        served.sort_by(|(left, _), (right, _)| left.entry_id.cmp(&right.entry_id));
        SpokeResult::Ok(served)
    }

    /// One primary-collection id's standard entry and the catalog source it carries.
    ///
    /// Document visibility is the same admitted L0 card path the standard list uses: a document
    /// with an admitted, disclosed card takes the card's shape and pinned revision and a catalog
    /// source. A document without such a card answers absent and its file-backed data is never
    /// read. Every other entry is its authorized row with no sections.
    async fn served_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<(KnowledgeEntry, Option<(ServedLayeredRead, String)>)> {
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
            let cards = match layered.l0(&collection, None).await {
                Ok(cards) => cards,
                Err(error) => return layer_refusal(error, entry_id),
            };
            if let Some(card) = cards.into_iter().find(|card| card.entry_id == entry_id) {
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
                return SpokeResult::Ok((entry, Some((layered, collection))));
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

    /// The catalog one served entry carries: the pinned outline for a document card, or the
    /// standard's empty catalog for an entry without sections (compass D16). `local_id` names
    /// the store/card id; the entry (and therefore the catalog and handles) carries the v1 id.
    async fn issue(
        &self,
        scope: &Scope,
        local_id: &str,
        entry: &KnowledgeEntry,
        source: Option<(ServedLayeredRead, String)>,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let revision = match pinned_revision(entry) {
            SpokeResult::Ok(revision) => revision,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match source {
            Some((layered, collection)) => {
                self.record_catalog(&layered, &collection, scope, local_id, entry, revision)
                    .await
            }
            None => SpokeResult::Ok(self.record_empty(scope, &entry.entry_id, revision)),
        }
    }

    /// Record an entry without sections: the standard projects it with an empty outline and
    /// issues no handle.
    fn record_empty(
        &self,
        scope: &Scope,
        entry_id: &str,
        revision: u64,
    ) -> KnowledgeViewSectionCatalog {
        let catalog = KnowledgeViewSectionCatalog {
            entry_id: entry_id.to_owned(),
            revision,
            sections: Vec::new(),
        };
        self.issued.lock().expect("issued table lock").insert(
            (entry_id.to_owned(), revision),
            IssuedView {
                scope: scope.clone(),
                catalog: catalog.clone(),
                sections: Vec::new(),
            },
        );
        catalog
    }

    /// One document's catalog and exact standard handles, recorded before the entry leaves this
    /// function. `local_id` is read from the store; the entry's v1 id is the catalog and handle
    /// identity.
    async fn record_catalog(
        &self,
        layered: &ServedLayeredRead,
        collection: &str,
        scope: &Scope,
        local_id: &str,
        entry: &KnowledgeEntry,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let sections = match layered.view_sections(collection, local_id, revision).await {
            SpokeResult::Ok(sections) => sections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let catalog = KnowledgeViewSectionCatalog {
            entry_id: entry.entry_id.clone(),
            revision,
            sections: sections.iter().map(|view| view.section.clone()).collect(),
        };
        let projected = match project_knowledge_view_entry(entry, &l1_request(), &catalog) {
            SpokeResult::Ok(projected) => projected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let standard = projected.outline.unwrap_or_default();
        let sections: Vec<(HydrationHandle, SectionHandle)> = standard
            .into_iter()
            .zip(sections.into_iter().map(|view| view.handle))
            .collect();
        self.issued.lock().expect("issued table lock").insert(
            (entry.entry_id.clone(), revision),
            IssuedView {
                scope: scope.clone(),
                catalog: catalog.clone(),
                sections,
            },
        );
        SpokeResult::Ok(catalog)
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
        self.catalog(entry_id, revision)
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
                Some(issued) => issued.scope.clone(),
                None => return SpokeResult::Ok(None),
            }
        };
        self.read_span(principal, &scope, handle).await
    }
}

#[async_trait]
impl ScopedKnowledgePort for ScopedKnowledge {
    /// A request that declared `knowledge_view` is prepared here: its retired or mixed extension
    /// carriers are refused before the store, its v1 id decodes before any read, and a served
    /// entry has its catalog issued before the responder projects it.
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        let view = self.view_request.swap(false, Ordering::SeqCst);
        if view {
            if let Some(reject) = view_request_refusal(scope) {
                return SpokeResult::Reject(reject);
            }
            let local = match local_id(scope, entry_id) {
                SpokeResult::Ok(local) => local,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let (entry, source) = match self.served_entry(scope, &local).await {
                SpokeResult::Ok(served) => served,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let entry = match identify(scope, entry) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if let SpokeResult::Reject(reject) = self.issue(scope, &local, &entry, source).await {
                return SpokeResult::Reject(reject);
            }
            return SpokeResult::Ok(entry);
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
            if let Some(reject) = view_request_refusal(scope) {
                return SpokeResult::Reject(reject);
            }
            return match self.standard_list(scope).await {
                SpokeResult::Ok(served) => {
                    SpokeResult::Ok(served.into_iter().map(|(entry, _)| entry).collect())
                }
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            };
        }
        if self.negotiation.negotiated() {
            if let Some(reject) = retired_primary_carrier(scope) {
                return SpokeResult::Reject(reject);
            }
        }
        self.port.list_scoped_knowledge_entries(scope).await
    }
}
