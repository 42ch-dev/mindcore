//! The session scoped-knowledge entry: SPOKE 0.20's standard view and hydration path over the
//! one served knowledge port.
//!
//! One `ScopedKnowledge` per session owns the issued table (`standard-cohort.md` §3.2), keyed by
//! the issuing Mind as well as `(entry_id, revision)` so two Minds never replace each other's
//! issuance. `view`/`list` record the catalog and the exact standard handle of every document
//! they authorize and return, and `read_span` serves only an exact issued handle, re-authorizes
//! the session principal on the issuing scope and answers the pinned bytes. The standard faces
//! in `mindcore-spoke` delegate here; a peer that never demands a standard view never reaches
//! this table or these reads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use async_trait::async_trait;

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
    /// `(issuing Mind, entry_id, revision) -> issuance`. The Mind is part of the key: two Minds
    /// may pin the same id and revision to different documents, and one must never replace the
    /// other's catalog or handle.
    issued: Mutex<HashMap<(String, String, u64), IssuedView>>,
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

    /// The standard view of one primary-collection document: the catalog issued here is the one
    /// the responder's projection reads back through [`KnowledgeViewFace`](mindcore_spoke::KnowledgeViewFace).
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
        let (entry, layered, collection) = match self.document_entry(scope, entry_id).await {
            SpokeResult::Ok(served) => served,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let revision = match pinned_revision(&entry) {
            SpokeResult::Ok(revision) => revision,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let catalog = match self
            .record_catalog(&layered, &collection, scope, &entry, revision)
            .await
        {
            SpokeResult::Ok(catalog) => catalog,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        project_knowledge_view_entry(&entry, &validated, &catalog)
    }

    /// The standard view of every admitted document in the primary collection.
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
    /// the issuing scope. An unissued `(Mind, entry_id, revision)` or section, or a handle whose
    /// label, size, range or digest was altered, omits.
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
            match issued.get(&(
                scope.scope_id.clone(),
                handle.entry_id.clone(),
                handle.revision,
            )) {
                Some(issued) => issued
                    .sections
                    .iter()
                    .find(|(standard, _)| same_handle(standard, handle))
                    .cloned(),
                None => None,
            }
        };
        let Some((standard, section)) = issued else {
            // Not an exact handle this Mind issued: the standard's one generic absence.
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

    /// The catalog issued for `(entry_id, revision)`.
    ///
    /// The 0.20 catalog port names no Mind (limit L1), so two Minds may have issued the same
    /// pinned key. Identical catalogs are the same bytes and answer either; two different
    /// catalogs cannot be told apart by this call, and the only safe answer is absence.
    fn catalog(&self, entry_id: &str, revision: u64) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let issued = self.issued.lock().expect("issued table lock");
        let mut found: Option<&KnowledgeViewSectionCatalog> = None;
        for view in issued.values() {
            if view.catalog.entry_id != entry_id || view.catalog.revision != revision {
                continue;
            }
            match found {
                None => found = Some(&view.catalog),
                Some(previous) => {
                    if previous != &view.catalog {
                        return not_issued();
                    }
                }
            }
        }
        match found {
            Some(catalog) => SpokeResult::Ok(catalog.clone()),
            None => not_issued(),
        }
    }

    /// The standard view's served entries: one per admitted document card, after the collection
    /// read brought the projection to its heads. A collection item that is not a document (the
    /// Mind's cognition carrier, a note) refuses the request by name (`V1`).
    async fn standard_list(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<(KnowledgeEntry, KnowledgeViewSectionCatalog)>> {
        let rows = match self.port.list_scoped_knowledge_entries(scope).await {
            SpokeResult::Ok(rows) => rows,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if rows.iter().any(|row| row.entry_type != DOCUMENT_TYPE) {
            return invalid_view_entry();
        }
        let layered = match self.port.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return layer_refusal(error, &scope.scope_id),
        };
        let cards = match layered.l0(&collection, None).await {
            Ok(cards) => cards,
            Err(error) => return layer_refusal(error, &collection),
        };
        let mut entries = Vec::with_capacity(cards.len());
        for card in cards {
            let entry = match document_entry(&card) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
                SpokeResult::Ok(visible) if visible.is_empty() => continue,
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            entries.push(entry);
        }
        // The frozen revision refusal runs over every candidate before any catalog read.
        for entry in &entries {
            if let SpokeResult::Reject(reject) = pinned_revision(entry) {
                return SpokeResult::Reject(reject);
            }
        }
        let mut served = Vec::with_capacity(entries.len());
        for entry in entries {
            let revision = entry.revision.expect("the revision preflight passed");
            match self
                .record_catalog(&layered, &collection, scope, &entry, revision)
                .await
            {
                SpokeResult::Ok(catalog) => served.push((entry, catalog)),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        SpokeResult::Ok(served)
    }

    /// One document's standard entry, its layered read and the collection it lives in.
    ///
    /// The document's wire shape is the card's (the same entry a list serves), never its
    /// disclosure row: V3 compares the get with V2's list item. The port read runs first, so
    /// the projection is current and an absence or a hidden document keeps the store's answer.
    async fn document_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<(KnowledgeEntry, ServedLayeredRead, String)> {
        let row = match self.port.get_scoped_knowledge_entry(scope, entry_id).await {
            SpokeResult::Ok(row) => row,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if row.entry_type != DOCUMENT_TYPE {
            return invalid_view_entry();
        }
        let layered = match self.port.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match layered.registered_collection().await {
            Ok(collection) => collection,
            Err(error) => return layer_refusal(error, entry_id),
        };
        let cards = match layered.l0(&collection, None).await {
            Ok(cards) => cards,
            Err(error) => return layer_refusal(error, entry_id),
        };
        let card = match cards.into_iter().find(|card| card.entry_id == entry_id) {
            Some(card) => card,
            // No admitted card means no document view; the row is not a standard entry.
            None => return absent_entry(entry_id),
        };
        let entry = match document_entry(&card) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
            SpokeResult::Ok(visible) if visible.is_empty() => return absent_entry(entry_id),
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        SpokeResult::Ok((entry, layered, collection))
    }

    /// One document's catalog and exact standard handles, recorded before the entry leaves this
    /// function. The handles are the pinned projection's own: catalog order, label, byte size,
    /// byte range and digest are the standard's, so a caller can only replay an exact handle.
    async fn record_catalog(
        &self,
        layered: &ServedLayeredRead,
        collection: &str,
        scope: &Scope,
        entry: &KnowledgeEntry,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let sections = match layered
            .view_sections(collection, &entry.entry_id, revision)
            .await
        {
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
            (scope.scope_id.clone(), entry.entry_id.clone(), revision),
            IssuedView {
                scope: scope.clone(),
                catalog: catalog.clone(),
                sections,
            },
        );
        SpokeResult::Ok(catalog)
    }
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

/// The standard's one generic catalog absence.
fn not_issued<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::KnowledgeEntryNotFound,
        message: "no knowledge view catalog was issued for this entry revision".to_owned(),
        details: None,
    })
}

/// One absent document: the answer a standard view of an unseen id gives, so a read cannot tell
/// a hidden document apart from an id that never existed.
fn absent_entry<T>(entry_id: &str) -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::KnowledgeEntryNotFound,
        message: format!("no knowledge entry {entry_id} in the admitted scope"),
        details: None,
    })
}

/// A collection item the standard view cannot serve: `V1`'s named refusal.
fn invalid_view_entry<T>() -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "field".to_owned(),
        serde_json::Value::String("knowledge_view".to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the standard knowledge view serves documents; this collection item is not one",
        Some(details),
    )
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
        let matches = {
            let issued = self.issued.lock().expect("issued table lock");
            let mut matches = Vec::new();
            for view in issued.values() {
                if view.catalog.entry_id != handle.entry_id
                    || view.catalog.revision != handle.revision
                {
                    continue;
                }
                if let Some((standard, section)) = view
                    .sections
                    .iter()
                    .find(|(standard, _)| same_handle(standard, handle))
                {
                    matches.push((view.scope.clone(), standard.clone(), section.clone()));
                }
            }
            matches
        };
        let Some((scope, standard, section)) = matches.first() else {
            return SpokeResult::Ok(None);
        };
        // Two Minds can issue the same exact handle only when their bytes are identical; a
        // differing pinned section under one handle means the handle cannot name one Mind, so
        // the standard's generic absence is safer than serving another Mind's bytes.
        if matches.iter().any(|(_, _, other)| other != section) {
            return SpokeResult::Ok(None);
        }
        self.read_span(principal, scope, standard).await
    }
}

#[async_trait]
impl ScopedKnowledgePort for ScopedKnowledge {
    /// A request that declared `knowledge_view` is prepared here: its retired or mixed extension
    /// carriers are refused before the store, and a served document has its catalog issued
    /// before the responder projects it.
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
            let (entry, layered, collection) = match self.document_entry(scope, entry_id).await {
                SpokeResult::Ok(served) => served,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let revision = match pinned_revision(&entry) {
                SpokeResult::Ok(revision) => revision,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if let SpokeResult::Reject(reject) = self
                .record_catalog(&layered, &collection, scope, &entry, revision)
                .await
            {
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
