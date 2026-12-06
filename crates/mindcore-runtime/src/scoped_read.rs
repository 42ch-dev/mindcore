//! The session scoped-knowledge entry: SPOKE 0.20's standard view and hydration path over the
//! one served knowledge port.
//!
//! One `ScopedKnowledge` per session owns the issued `(entry_id, revision)` table
//! (`standard-cohort.md` §3.2): `view`/`list` record the catalog of every document they authorize
//! and return, and `read_span` resolves a handle through that table, re-authorizes the session
//! principal and answers the pinned bytes. The standard faces in `mindcore-spoke` delegate here;
//! a peer that never demands a standard view never reaches this table or these reads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;

use mindcore_spi::knowledge::SectionHandle;
use mindcore_spoke::{
    document_entry, layer_refusal, view_request_refusal, MindKnowledgePort, ServedLayeredRead,
    StandardKnowledgeSource, DOCUMENT_TYPE,
};
use mindcore_sqlite::bound_caller;
use spoke_operations::{
    filter_knowledge_entries_by_scope, project_knowledge_view_entry, spoke_reject,
    validate_knowledge_view_request, KnowledgeViewSectionCatalog, ScopedKnowledgePort, SpokeReject,
    SpokeRejectCode, SpokeResult, KNOWLEDGE_VIEW_CAPABILITY,
};
use spoke_schemas::{
    HydrationHandle, KnowledgeEntry, KnowledgeHydrateSpan, KnowledgeViewEntry,
    KnowledgeViewRequest, Principal, Scope,
};

/// Largest exact revision the standard view domain carries (`2^53`).
const MAX_REVISION: u64 = 1 << 53;

/// The standard view and hydration entry one session shares with its faces.
pub struct ScopedKnowledge {
    port: Arc<MindKnowledgePort>,
    /// `(entry_id, revision) -> (issuing scope, catalog, pinned handles)`; the pinned key means
    /// a later revision never replaces an issued handle's catalog.
    issued: Mutex<HashMap<(String, u64), IssuedView>>,
    /// The responder is serving a request that declared `knowledge_view`.
    ///
    /// It is the only signal the 0.20 responder gives a host before the store call, so the
    /// retirement and mixing refusals are gated on it: a peer that does not demand a standard
    /// view keeps the `1a036ae` answer.
    view_request: AtomicBool,
}

struct IssuedView {
    scope: Scope,
    catalog: KnowledgeViewSectionCatalog,
    handles: Vec<SectionHandle>,
}

impl ScopedKnowledge {
    pub fn new(port: Arc<MindKnowledgePort>) -> Self {
        Self {
            port,
            issued: Mutex::new(HashMap::new()),
            view_request: AtomicBool::new(false),
        }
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
            .record_catalog(&layered, &collection, scope, entry_id, revision)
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
        let entries = match self.standard_list(scope).await {
            SpokeResult::Ok(entries) => entries,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut views = Vec::with_capacity(entries.len());
        for entry in &entries {
            let revision = match pinned_revision(entry) {
                SpokeResult::Ok(revision) => revision,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let catalog = match self.catalog(&entry.entry_id, revision) {
                SpokeResult::Ok(catalog) => catalog,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            match project_knowledge_view_entry(entry, &validated, &catalog) {
                SpokeResult::Ok(view) => views.push(view),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        SpokeResult::Ok(views)
    }

    /// The pinned span one issued handle names, re-authorized as the session principal on the
    /// issuing scope. An unissued `(entry_id, revision)` or `section_id` omits.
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
        let section_handle = {
            let issued = self.issued.lock().expect("issued table lock");
            match issued.get(&(handle.entry_id.clone(), handle.revision)) {
                Some(issued) => {
                    match issued
                        .handles
                        .iter()
                        .find(|section| section.section.as_str() == handle.section_id.as_str())
                    {
                        Some(section) => section.clone(),
                        None => return SpokeResult::Ok(None),
                    }
                }
                None => return SpokeResult::Ok(None),
            }
        };
        let layered = match self.port.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let hydrated = match layered.hydrate(&section_handle).await {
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

    /// The catalog issued for `(entry_id, revision)`, or the standard's entry-specific absence.
    fn catalog(&self, entry_id: &str, revision: u64) -> SpokeResult<KnowledgeViewSectionCatalog> {
        match self
            .issued
            .lock()
            .expect("issued table lock")
            .get(&(entry_id.to_owned(), revision))
        {
            Some(issued) => SpokeResult::Ok(issued.catalog.clone()),
            None => SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::KnowledgeEntryNotFound,
                message: "no knowledge view catalog was issued for this entry revision".to_owned(),
                details: None,
            }),
        }
    }

    /// The standard view's served entries: one per admitted document card, after the collection
    /// read brought the projection to its heads. A collection item that is not a document (the
    /// Mind's cognition carrier, a note) has no document card and no standard view; it is not a
    /// document item of the answer (`V1`). The collection read still runs first: it authorizes
    /// the caller and brings the projection to its heads.
    async fn standard_list(&self, scope: &Scope) -> SpokeResult<Vec<KnowledgeEntry>> {
        if let SpokeResult::Reject(reject) = self.port.list_scoped_knowledge_entries(scope).await {
            return SpokeResult::Reject(reject);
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
        for entry in &entries {
            let revision = entry.revision.expect("the revision preflight passed");
            if let SpokeResult::Reject(reject) = self
                .record_catalog(&layered, &collection, scope, &entry.entry_id, revision)
                .await
            {
                return SpokeResult::Reject(reject);
            }
        }
        SpokeResult::Ok(entries)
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

    async fn record_catalog(
        &self,
        layered: &ServedLayeredRead,
        collection: &str,
        scope: &Scope,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        let sections = match layered.view_sections(collection, entry_id, revision).await {
            SpokeResult::Ok(sections) => sections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let catalog = KnowledgeViewSectionCatalog {
            entry_id: entry_id.to_owned(),
            revision,
            sections: sections.iter().map(|view| view.section.clone()).collect(),
        };
        let handles = sections.into_iter().map(|view| view.handle).collect();
        self.issued.lock().expect("issued table lock").insert(
            (entry_id.to_owned(), revision),
            IssuedView {
                scope: scope.clone(),
                catalog: catalog.clone(),
                handles,
            },
        );
        SpokeResult::Ok(catalog)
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
    /// A request that declared `knowledge_view` is prepared here: the retired primary carriers
    /// and the mixed collection-qualified read are refused before the store, and a served
    /// document has its catalog issued before the responder projects it.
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
        }
        if view {
            let (entry, layered, collection) = match self.document_entry(scope, entry_id).await {
                SpokeResult::Ok(served) => served,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let revision = match pinned_revision(&entry) {
                SpokeResult::Ok(revision) => revision,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if let SpokeResult::Reject(reject) = self
                .record_catalog(&layered, &collection, scope, entry_id, revision)
                .await
            {
                return SpokeResult::Reject(reject);
            }
            return SpokeResult::Ok(entry);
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
            return self.standard_list(scope).await;
        }
        self.port.list_scoped_knowledge_entries(scope).await
    }
}
