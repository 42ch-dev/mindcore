//! Tenant-bound storage and retrieval for the future frame path.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use crate::knowledge::store::{GitDocumentStore, ReadOnlyStore};
use crate::spoke::carrier::{MemoryAnchorCarrier, SourceAnchorCarrier};
use crate::spoke::entry::TenantRepos;
use crate::spoke::frame_reader::{load_hard_rules, StoreRuleVersionFence};
use crate::spoke::{
    admitted_mind_at, authorize_knowledge_at, MindKnowledgePort, ProjectionReadBinding,
    SqliteReadAdmission,
};
use mindcore_base::ids::SpaceId;
use mindcore_spi::frame::{
    memory_provenance_kind, FrameAdmission, MemoryProvenanceKind, RuleReader, RuleSet, SectionKey,
};
use mindcore_spi::frame_binding::FrameItem;
use mindcore_spi::knowledge::{
    AdmittedReadBinding, DocumentVersion, KnowledgeError, ReadScope, ReadTarget,
};
use mindcore_spi::retrieval::{is_reserved_kind, HARD_RULE_KINDS};
use mindcore_spi::DocumentStore;
use mindcore_spi::{Suppression, VisibleSet};
use mindcore_sqlite::vectors as vector_store;
use mindcore_sqlite::{
    principal_tenant, read_entry, retrieval::SqliteRetrieval, TenantDb, TransactionGuard,
};
use spoke_operations::{
    filter_knowledge_entries_by_scope, knowledge_entry_visible_to_viewpoint, SpokeReject,
    SpokeRejectCode, SpokeResult,
};
use spoke_schemas::{KnowledgeEntry, Principal};
use sqlx::Row;

enum FrameStore {
    Writable(Arc<GitDocumentStore>),
    ReadOnly(Option<Arc<ReadOnlyStore>>),
}

impl FrameStore {
    fn as_document_store(&self, services: &mindcore_spi::HostServices) -> Arc<dyn DocumentStore> {
        match self {
            FrameStore::Writable(store) => Arc::clone(store) as Arc<dyn DocumentStore>,
            FrameStore::ReadOnly(view) => Arc::new(
                crate::spoke::entry::authority::ReadOnlyDocumentAdapter::new(
                    view.clone(),
                    services.clone(),
                ),
            ),
        }
    }
}

/// Returns `true` when `authority` is not writable or its host has not yet marked writer
/// promotion complete (`writer_ready == false`), keeping reads on the read-only fallback.
fn use_read_only(authority: &TenantDb, repos: &TenantRepos) -> bool {
    authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite || !repos.is_writer_ready()
}

/// Resolves the tenant's live `DocumentStore` dynamically from `TenantRepos` based on the
/// authority's current [`mindcore_sqlite::AccessMode`] and [`TenantRepos::is_writer_ready`], so
/// an already-open `FrameComposition` stays on the read-only fallback for half-promoted
/// authorities and immediately observes both post-promotion writable stores and `knowledge.git`
/// repositories created after secondary open.
struct DynamicDocumentStore {
    authority: Arc<TenantDb>,
    repos: Arc<TenantRepos>,
}

impl DynamicDocumentStore {
    async fn resolve(&self) -> Result<Arc<dyn DocumentStore>, KnowledgeError> {
        let tenant = self.authority.tenant.as_str();
        if use_read_only(&self.authority, &self.repos) {
            match self.repos.for_tenant_read_only(tenant).await {
                SpokeResult::Ok(view) => Ok(Arc::new(
                    crate::spoke::entry::authority::ReadOnlyDocumentAdapter::new(
                        view,
                        self.repos.services().clone(),
                    ),
                )),
                SpokeResult::Reject(reject) => Err(KnowledgeError::HostBlockingFailed {
                    message: reject.message,
                    details: reject.details.unwrap_or_default(),
                }),
            }
        } else {
            match self.repos.for_tenant(tenant).await {
                SpokeResult::Ok(store) => Ok(store as Arc<dyn DocumentStore>),
                SpokeResult::Reject(reject) => Err(KnowledgeError::HostBlockingFailed {
                    message: reject.message,
                    details: reject.details.unwrap_or_default(),
                }),
            }
        }
    }
}

#[async_trait::async_trait]
impl DocumentStore for DynamicDocumentStore {
    fn capabilities(&self) -> mindcore_spi::knowledge::StoreCapabilities {
        if use_read_only(&self.authority, &self.repos) {
            mindcore_spi::knowledge::StoreCapabilities {
                atomic_multi_publish: false,
            }
        } else if let Some(store) = self.repos.cached_writable(self.authority.tenant.as_str()) {
            store.capabilities()
        } else {
            mindcore_spi::knowledge::StoreCapabilities {
                atomic_multi_publish: false,
            }
        }
    }

    async fn begin_attempt(
        &self,
    ) -> Result<mindcore_spi::knowledge::AttemptCredential, KnowledgeError> {
        self.resolve().await?.begin_attempt().await
    }

    async fn head(
        &self,
        document: &mindcore_spi::knowledge::DocumentRef,
    ) -> Result<Option<mindcore_spi::knowledge::DocumentHead>, KnowledgeError> {
        self.resolve().await?.head(document).await
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        self.resolve().await?.blob(version).await
    }

    async fn stage(
        &self,
        request: mindcore_spi::knowledge::StageRequest<'_>,
    ) -> Result<mindcore_spi::knowledge::StagedCandidate, KnowledgeError> {
        self.resolve().await?.stage(request).await
    }

    async fn publish(
        &self,
        attempt: &mindcore_spi::knowledge::AttemptCredential,
        candidate: &mindcore_spi::knowledge::StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        self.resolve().await?.publish(attempt, candidate).await
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &mindcore_spi::knowledge::AttemptCredential,
        candidates: &[mindcore_spi::knowledge::StagedCandidate],
        lineage: Option<&mindcore_spi::knowledge::LineageRecord>,
        require_atomic: bool,
    ) -> Result<mindcore_spi::knowledge::BatchOutcome, KnowledgeError> {
        self.resolve()
            .await?
            .publish_batch(operation_id, attempt, candidates, lineage, require_atomic)
            .await
    }

    async fn discard(
        &self,
        attempt: &mindcore_spi::knowledge::AttemptCredential,
    ) -> Result<(), KnowledgeError> {
        self.resolve().await?.discard(attempt).await
    }

    async fn lineage(
        &self,
        operation_id: &str,
    ) -> Result<Option<mindcore_spi::knowledge::LineageRecord>, KnowledgeError> {
        self.resolve().await?.lineage(operation_id).await
    }

    async fn write_lineage(
        &self,
        record: &mindcore_spi::knowledge::LineageRecord,
    ) -> Result<(), KnowledgeError> {
        self.resolve().await?.write_lineage(record).await
    }

    async fn changes(
        &self,
        document: &mindcore_spi::knowledge::DocumentRef,
    ) -> Result<Vec<mindcore_spi::knowledge::ChangeEntry>, KnowledgeError> {
        self.resolve().await?.changes(document).await
    }

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<mindcore_spi::knowledge::ChangeEntry>, KnowledgeError> {
        self.resolve().await?.log(from, to).await
    }

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<mindcore_spi::knowledge::DocumentDiff, KnowledgeError> {
        self.resolve().await?.diff(from, to).await
    }
}

pub(crate) struct FrameComposition {
    principal: Principal,
    authority: Arc<TenantDb>,
    repos: Option<Arc<TenantRepos>>,
    /// Fixed writable store injected only by unit tests exercising custom host workers.
    fixed_writable: Option<Arc<GitDocumentStore>>,
    documents: Arc<dyn DocumentStore>,
    services: mindcore_spi::HostServices,
    retrieval: SqliteRetrieval,
    clock: Arc<dyn mindcore_spi::frame::FrameClock>,
}

pub(crate) struct FrameAdmissionDecision {
    pub(crate) collection: String,
    pub(crate) admission: FrameAdmission,
    pub(crate) visible: VisibleSet,
    pub(crate) suppressed: Vec<SectionKey>,
    pub(crate) suppressed_facts: Vec<String>,
    pub(crate) suppressed_fact_reasons: BTreeMap<String, mindcore_spi::frame::SuppressionReason>,
    pub(crate) unanchored_facts: Vec<String>,
    pub(crate) fact_conflicts: Vec<String>,
    /// Admitted non-carrier, non-spec Knowledge entries, ordered by entry id.
    pub(crate) fact_knowledge: Vec<FrameItem>,
    /// The admitted knowledge payloads paired with their frame items, same order as
    /// `fact_knowledge`, so query ranking derives from the admission decision rather than a
    /// second SQL filter.
    pub(crate) fact_knowledge_entries: Vec<(KnowledgeEntry, FrameItem)>,
}

impl FrameComposition {
    #[cfg(test)]
    pub(crate) async fn for_authenticated_principal(
        principal: Principal,
        repos: &Arc<TenantRepos>,
    ) -> SpokeResult<Self> {
        Self::for_authenticated_principal_with_clock(
            principal,
            repos,
            Arc::new(mindcore_spi::frame::SystemFrameClock),
        )
        .await
    }

    pub(crate) async fn for_authenticated_principal_with_clock(
        principal: Principal,
        repos: &Arc<TenantRepos>,
        clock: Arc<dyn mindcore_spi::frame::FrameClock>,
    ) -> SpokeResult<Self> {
        let Some(tenant) = principal_tenant(&principal) else {
            return SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                message: "knowledge scope not authorized".to_string(),
                details: None,
            });
        };
        let db = match repos.authorities().for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let services = repos.services().clone();
        // Preserve open-time error semantics (e.g. symlink/corrupt repository refusal) without
        // permanently pinning the resulting store handle.
        if use_read_only(&db, repos) {
            if let SpokeResult::Reject(reject) = repos.for_tenant_read_only(tenant).await {
                return SpokeResult::Reject(reject);
            }
        } else if let SpokeResult::Reject(reject) = repos.for_tenant(tenant).await {
            return SpokeResult::Reject(reject);
        }
        let documents: Arc<dyn DocumentStore> = Arc::new(DynamicDocumentStore {
            authority: Arc::clone(&db),
            repos: Arc::clone(repos),
        });
        SpokeResult::Ok(Self {
            retrieval: SqliteRetrieval::new(db.connection.clone()),
            principal,
            authority: db,
            repos: Some(Arc::clone(repos)),
            fixed_writable: None,
            documents,
            services,
            clock,
        })
    }

    /// Resolves the tenant's current document store snapshot dynamically from `repos` so an
    /// already-open composition stays read-only while `writer_ready` is false on a half-promoted
    /// authority and observes promotions and repositories created after open.
    async fn current_store(&self) -> SpokeResult<FrameStore> {
        if let Some(store) = self.fixed_writable.as_ref() {
            return SpokeResult::Ok(FrameStore::Writable(Arc::clone(store)));
        }
        let Some(repos) = self.repos.as_ref() else {
            return frame_storage_error();
        };
        let tenant = self.authority.tenant.as_str();
        if use_read_only(&self.authority, repos) {
            match repos.for_tenant_read_only(tenant).await {
                SpokeResult::Ok(view) => SpokeResult::Ok(FrameStore::ReadOnly(view)),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            }
        } else {
            match repos.for_tenant(tenant).await {
                SpokeResult::Ok(store) => SpokeResult::Ok(FrameStore::Writable(store)),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            }
        }
    }

    pub(crate) fn principal(&self) -> &Principal {
        &self.principal
    }

    pub(crate) fn authority(&self) -> &Arc<TenantDb> {
        &self.authority
    }

    pub(crate) fn documents(&self) -> &dyn DocumentStore {
        self.documents.as_ref()
    }

    pub(crate) fn retrieval(&self) -> &SqliteRetrieval {
        &self.retrieval
    }

    pub(crate) fn rule_version_fence(&self) -> StoreRuleVersionFence<'_> {
        StoreRuleVersionFence {
            documents: self.documents(),
        }
    }

    #[cfg(test)]
    pub(crate) async fn admit_frame_content(
        &self,
        mind_id: &str,
    ) -> SpokeResult<FrameAdmissionDecision> {
        self.admit_frame_content_at(mind_id, self.clock.now()).await
    }

    #[cfg(test)]
    async fn admit_frame_content_at(
        &self,
        mind_id: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> SpokeResult<FrameAdmissionDecision> {
        let store = match self.current_store().await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        self.admit_frame_content_with_store(mind_id, now, &store)
            .await
    }

    async fn admit_frame_content_with_store(
        &self,
        mind_id: &str,
        now: chrono::DateTime<chrono::Utc>,
        store: &FrameStore,
    ) -> SpokeResult<FrameAdmissionDecision> {
        let mind = match admitted_mind_at(
            &self.authority.connection,
            self.principal.principal_id.as_str(),
            mind_id,
            now,
        )
        .await
        {
            Ok(mind) => mind,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match self.authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return frame_storage_error(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return frame_storage_error(),
        };
        if let SpokeResult::Reject(reject) = authorize_knowledge_at(
            &mut tx,
            self.principal.principal_id.as_str(),
            &SpaceId::new(mind_id),
            &["knowledge_read"],
            now,
        )
        .await
        {
            let _ = tx.rollback().await;
            return SpokeResult::Reject(reject);
        }
        if tx.commit().await.is_err() {
            return frame_storage_error();
        }
        // The freshness check opens its own lease of the same handle: this one has to go back
        // first. Every frame store is checked: a stale projection refuses instead of writing.
        drop(lease);
        let freshness = match store {
            FrameStore::Writable(store) => {
                MindKnowledgePort::ensure_collection(
                    &self.authority.connection,
                    store.as_ref(),
                    &mind.collection,
                )
                .await
            }
            FrameStore::ReadOnly(view) => {
                MindKnowledgePort::verify_collection_freshness_read_only(
                    &self.authority.connection,
                    view.as_deref(),
                    &mind.collection,
                )
                .await
            }
        };
        if let SpokeResult::Reject(reject) = freshness {
            return SpokeResult::Reject(reject);
        }
        let mut lease = match self.authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return frame_storage_error(),
        };
        let rows = match sqlx::query(
            "SELECT s.entry_id, s.section_id, s.kind, s.span_digest, d.path \
             FROM sections s JOIN documents d ON d.collection = s.collection AND d.entry_id = s.entry_id \
             WHERE s.collection = ? ORDER BY s.entry_id, s.section_id",
        ).bind(&mind.collection).fetch_all(&mut *lease).await {
            Ok(rows) => rows,
            Err(_) => return frame_storage_error(),
        };
        let mut sections = BTreeMap::new();
        for row in rows {
            let key = (
                mind.collection.clone(),
                row.get::<String, _>("entry_id"),
                row.get::<String, _>("section_id"),
            );
            sections.insert(
                key,
                (
                    row.get::<String, _>("kind"),
                    row.get::<String, _>("path"),
                    row.get::<String, _>("span_digest"),
                ),
            );
        }
        let rows = match sqlx::query(
            "SELECT source_collection, source_entry_id, source_section_id, target_collection, target_entry_id, target_section_id \
             FROM supersedes_index WHERE source_collection = ? ORDER BY source_entry_id, source_section_id",
        ).bind(&mind.collection).fetch_all(&mut *lease).await {
            Ok(rows) => rows,
            Err(_) => return frame_storage_error(),
        };
        let mut edges: BTreeMap<SectionKey, BTreeSet<SectionKey>> = BTreeMap::new();
        for row in rows {
            let source = (
                row.get("source_collection"),
                row.get("source_entry_id"),
                row.get("source_section_id"),
            );
            let target = (
                row.get("target_collection"),
                row.get("target_entry_id"),
                row.get("target_section_id"),
            );
            if sections.contains_key(&source) && sections.contains_key(&target) {
                edges.entry(source).or_default().insert(target);
            }
        }
        let mut conflicts = BTreeSet::new();
        let mut visited = BTreeSet::new();
        for (source, targets) in &edges {
            if targets.len() > 1 {
                conflicts.insert(source.clone());
                conflicts.extend(targets.iter().cloned());
            }
            if visited.contains(source) {
                continue;
            }
            let mut path = Vec::new();
            let mut positions = BTreeMap::new();
            let mut current = source;
            while let Some(next) = edges
                .get(current)
                .filter(|targets| targets.len() == 1)
                .and_then(|targets| targets.first())
            {
                if let Some(&start) = positions.get(current) {
                    conflicts.extend(path[start..].iter().map(|key: &&SectionKey| (*key).clone()));
                    break;
                }
                if visited.contains(current) {
                    break;
                }
                positions.insert(current, path.len());
                path.push(current);
                current = next;
            }
            visited.extend(path);
        }
        type DeclaredRules<'a> =
            BTreeMap<(&'a str, &'a str, &'a str), Vec<(&'a SectionKey, &'a str)>>;
        let mut declared = DeclaredRules::new();
        for (key, (kind, path, digest)) in &sections {
            if HARD_RULE_KINDS.contains(&kind.as_str())
                && !edges.contains_key(key)
                && !conflicts.contains(key)
            {
                declared
                    .entry((path, kind, &key.2))
                    .or_default()
                    .push((key, digest));
            }
        }
        for group in declared.values() {
            if group.iter().any(|(_, digest)| *digest != group[0].1) {
                conflicts.extend(group.iter().map(|(key, _)| (*key).clone()));
            }
        }
        let mut admission = FrameAdmission::default();
        let mut visible = VisibleSet::new();
        let mut suppressed = Vec::new();
        for (key, (kind, _, _)) in sections {
            let decision = if conflicts.contains(&key) {
                Suppression::Conflict
            } else if edges.contains_key(&key) {
                suppressed.push(key.clone());
                Suppression::Suppressed
            } else {
                if !is_reserved_kind(&kind) {
                    visible.admit(&key.1, &key.2);
                }
                Suppression::Applicable
            };
            admission.sections.insert(key, decision);
        }
        let facts = match sqlx::query(
            "SELECT entry_id, revision, payload, superseded_by, revoked_at FROM knowledge_entries WHERE collection = ? \
             ORDER BY entry_id",
        )
        .bind(&mind.collection)
        .fetch_all(&mut *lease)
        .await
        {
            Ok(rows) => rows,
            Err(_) => return frame_storage_error(),
        };
        let scope = crate::base_scope(mind_id.to_owned());
        let mut admitted_facts = BTreeMap::new();
        for row in facts {
            let payload: String = row.get("payload");
            let fact: KnowledgeEntry = match serde_json::from_str(&payload) {
                Ok(fact) => fact,
                Err(_) => return frame_storage_error(),
            };
            match filter_knowledge_entries_by_scope(std::slice::from_ref(&fact), &scope) {
                SpokeResult::Ok(visible) if !visible.is_empty() => {
                    admitted_facts.insert(row.get::<String, _>("entry_id"), (row, fact, payload));
                }
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        let mut fact_conflicts = BTreeSet::new();
        let successors: BTreeSet<_> = admitted_facts
            .values()
            .filter_map(|(row, _, _)| row.get::<Option<String>, _>("superseded_by"))
            .collect();
        let mut outcomes = BTreeMap::new();
        for id in admitted_facts.keys() {
            if outcomes.contains_key(id) {
                continue;
            }
            let mut path = Vec::new();
            let mut active = BTreeSet::new();
            let mut current = id;
            let conflict = loop {
                if let Some(&conflict) = outcomes.get(current) {
                    break conflict;
                }
                if !active.insert(current) {
                    break true;
                }
                path.push(current);
                let (row, _, _) = &admitted_facts[current];
                if row.get::<Option<String>, _>("revoked_at").is_some() {
                    break true;
                }
                match row.get::<Option<String>, _>("superseded_by") {
                    Some(next) => match admitted_facts.get_key_value(&next) {
                        Some((key, _)) => current = key,
                        None => break false,
                    },
                    None => break false,
                }
            };
            for key in path {
                outcomes.insert(key, conflict);
                if conflict
                    && (successors.contains(key)
                        || admitted_facts[key]
                            .0
                            .get::<Option<String>, _>("superseded_by")
                            .is_some())
                {
                    fact_conflicts.insert(key.clone());
                }
            }
        }
        let mut suppressed_facts = Vec::new();
        let mut suppressed_fact_reasons = BTreeMap::new();
        let mut unanchored_facts = Vec::new();
        let mut fact_knowledge = Vec::new();
        let mut fact_knowledge_entries = Vec::new();
        for (id, (row, fact, payload)) in &admitted_facts {
            let has_visible_successor = row
                .get::<Option<String>, _>("superseded_by")
                .is_some_and(|next| admitted_facts.contains_key(&next));
            let is_revoked = row.get::<Option<String>, _>("revoked_at").is_some();
            let reason = match (has_visible_successor, is_revoked) {
                (true, true) => Some(mindcore_spi::frame::SuppressionReason::SupersededAndRevoked),
                (true, false) => Some(mindcore_spi::frame::SuppressionReason::Superseded),
                (false, true) => Some(mindcore_spi::frame::SuppressionReason::Revoked),
                (false, false) => None,
            };
            if let Some(reason) = reason {
                suppressed_facts.push(id.clone());
                suppressed_fact_reasons.insert(id.clone(), reason);
            }
            if has_visible_successor || is_revoked || fact_conflicts.contains(id) {
                continue;
            }
            if fact.source_anchor.is_none() {
                unanchored_facts.push(id.clone());
            }
            if id != &mind.carrier_entry_id
                && fact.entry_type != "spec"
                && !fact.entry_id.starts_with("spec.")
            {
                let item = fact_knowledge_item(&mind.collection, id, fact);
                fact_knowledge.push(item.clone());
                fact_knowledge_entries.push((fact.clone(), item));
            }
            if fact.entry_type == "rule" {
                admission.facts.insert(
                    (mind.collection.clone(), id.clone()),
                    (
                        row.get("revision"),
                        *blake3::hash(payload.as_bytes()).as_bytes(),
                    ),
                );
            }
        }
        SpokeResult::Ok(FrameAdmissionDecision {
            collection: mind.collection,
            admission,
            visible,
            suppressed,
            suppressed_facts,
            suppressed_fact_reasons,
            unanchored_facts,
            fact_conflicts: fact_conflicts.into_iter().collect(),
            fact_knowledge,
            fact_knowledge_entries,
        })
    }
}

/// One admitted non-carrier, non-spec Knowledge entry as the unified frame surfaces it.
fn fact_knowledge_item(collection: &str, entry_id: &str, entry: &KnowledgeEntry) -> FrameItem {
    let anchor = SourceAnchorCarrier::from_entry(entry);
    let source_id = entry
        .source_anchor
        .as_ref()
        .map(|anchor| anchor.source_id.as_str().to_owned())
        .filter(|source| !source.is_empty());
    FrameItem::Knowledge {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
        section_id: anchor
            .as_ref()
            .map(|anchor| anchor.section_id.clone())
            .unwrap_or_default(),
        source_id,
        quote_span: anchor.as_ref().map(|anchor| {
            serde_json::json!({
                "byte_start": anchor.byte_start,
                "byte_end": anchor.byte_end,
                "span_digest": anchor.span_digest,
            })
        }),
        version: entry.revision,
    }
}

fn frame_storage_error<T>() -> SpokeResult<T> {
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "knowledge storage is unavailable".into(),
        details: None,
    })
}

#[async_trait::async_trait]
impl RuleReader for FrameComposition {
    async fn read_rules(
        &self,
        documents: &dyn DocumentStore,
        collection: &str,
        admission: &FrameAdmission,
        freshness: &dyn mindcore_spi::RuleVersionFence,
    ) -> SpokeResult<RuleSet> {
        load_hard_rules(
            &self.authority.connection,
            documents,
            collection,
            admission,
            freshness,
        )
        .await
    }
}

struct AdmittedFrame<'a> {
    session: &'a FrameComposition,
    store: FrameStore,
    decision: FrameAdmissionDecision,
    content: mindcore_spi::frame::FrameContent,
    mind: String,
    carrier_entry_id: String,
    facts: AdmittedFactVerifier,
    memory: AdmittedMemoryVerifier,
}

/// The per-admission Fact verification results the synchronous verifier reads. The cache is
/// filled by this admission's own [`AdmittedFrame::read_rules`], never by the shared
/// `FrameComposition`; a Fact this admission did not resolve is a cache miss and refuses.
struct AdmittedFactVerifier {
    collection: String,
    resolved: std::sync::Mutex<BTreeMap<String, bool>>,
}

impl AdmittedFactVerifier {
    fn new(collection: String) -> Self {
        Self {
            collection,
            resolved: std::sync::Mutex::new(BTreeMap::new()),
        }
    }

    fn record(&self, entry_id: &str, verified: bool) {
        let mut resolved = self
            .resolved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        resolved.insert(entry_id.to_owned(), verified);
    }
}

impl mindcore_spi::frame::FactAnchorVerifier for AdmittedFactVerifier {
    fn verify(&self, fact: &mindcore_spi::frame::RuleFact) -> Result<bool, mindcore_spi::SpiError> {
        if fact.collection != self.collection {
            return Ok(false);
        }
        let resolved = self
            .resolved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        Ok(resolved.get(&fact.entry_id).copied().unwrap_or(false))
    }
}

/// One Memory verification cache key: the anchor's source id and typed quote span, the record
/// body's digest and the record revision. The SPI verifier rebuilds it from its own arguments, so
/// a key this admission did not resolve is a cache miss.
#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct MemoryAnchorKey {
    source_id: String,
    quote_span: String,
    body_digest: String,
    revision: u64,
}

impl MemoryAnchorKey {
    fn new(source_id: &str, quote_span: &serde_json::Value, body: &str, revision: u64) -> Self {
        Self {
            source_id: source_id.to_owned(),
            quote_span: quote_span.to_string(),
            body_digest: blake3::hash(body.as_bytes()).to_hex().to_string(),
            revision,
        }
    }
}

/// What one Memory anchor resolved to: the verification answer, or the storage fault that kept one
/// from being answered.
#[derive(Clone)]
enum MemoryAnchorOutcome {
    Verified(bool),
    /// A storage fault; the host's own refusal rides along when the seam named one.
    StorageFault(Option<SpokeReject>),
}

/// The per-admission Memory verification results the synchronous verifier reads. Filled by this
/// admission's own [`AdmittedFrame::recall`]; a key this admission did not resolve is a miss.
///
/// A storage fault is recorded per key rather than raised at hydration: soft Memory is not in a
/// halted frame's payload, so a fault must not replace the hard-rule overflow result. The fault is
/// answered when the verifier is asked, which only a frame that would release the Memory does.
struct AdmittedMemoryVerifier {
    resolved: std::sync::Mutex<BTreeMap<MemoryAnchorKey, MemoryAnchorOutcome>>,
}

impl AdmittedMemoryVerifier {
    fn new() -> Self {
        Self {
            resolved: std::sync::Mutex::new(BTreeMap::new()),
        }
    }

    fn record(&self, key: MemoryAnchorKey, verified: bool) {
        self.insert(key, MemoryAnchorOutcome::Verified(verified));
    }

    fn record_fault(&self, key: MemoryAnchorKey, refusal: Option<SpokeReject>) {
        self.insert(key, MemoryAnchorOutcome::StorageFault(refusal));
    }

    fn insert(&self, key: MemoryAnchorKey, outcome: MemoryAnchorOutcome) {
        let mut resolved = self
            .resolved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        resolved.insert(key, outcome);
    }
}

impl mindcore_spi::frame::MemoryAnchorVerifier for AdmittedMemoryVerifier {
    fn verify(
        &self,
        source_id: &str,
        quote_span: &serde_json::Value,
        body: &str,
        revision: u64,
    ) -> Result<bool, mindcore_spi::SpiError> {
        let key = MemoryAnchorKey::new(source_id, quote_span, body, revision);
        let resolved = self
            .resolved
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        match resolved.get(&key) {
            Some(MemoryAnchorOutcome::Verified(verified)) => Ok(*verified),
            Some(MemoryAnchorOutcome::StorageFault(refusal)) => match refusal {
                Some(refusal) => Err(mindcore_spi::SpiError::Settlement(refusal.clone())),
                None => Err(frame_spi_error()),
            },
            // A key this admission never resolved is a miss: refuse, never default-allow.
            None => Ok(false),
        }
    }
}

#[async_trait::async_trait]
impl mindcore_spi::frame::FrameSession for FrameComposition {
    fn principal(&self) -> &Principal {
        &self.principal
    }

    async fn admit(
        &self,
        mind_id: &str,
    ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, mindcore_spi::SpiError> {
        let authorization_time = self.clock.now();
        // The admitted layered read set, before the decision and again after it: a disclosure
        // retired in between moves it, and the frame refuses instead of admitting content the
        // caller may no longer see. The scope's collection is the Mind's registered one.
        let admitted_mind = match admitted_mind_at(
            &self.authority.connection,
            self.principal.principal_id.as_str(),
            mind_id,
            authorization_time,
        )
        .await
        {
            Ok(mind) => mind,
            Err(reject) => return Err(mindcore_spi::SpiError::Settlement(reject)),
        };
        let collection = admitted_mind.collection.clone();
        let carrier_entry_id = admitted_mind.carrier_entry_id;
        // The caller's `knowledge_read` grant is verified before the catch-up attempt: a catch-up
        // is a write. The check and the write are separate transactions, so a revocation in
        // between can still race; the release checkpoint catches it. The decision re-runs the check.
        let mut lease = match self.authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return Err(frame_spi_error()),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return Err(frame_spi_error()),
        };
        if let SpokeResult::Reject(reject) = authorize_knowledge_at(
            &mut tx,
            self.principal.principal_id.as_str(),
            &SpaceId::new(mind_id),
            &["knowledge_read"],
            authorization_time,
        )
        .await
        {
            let _ = tx.rollback().await;
            return Err(mindcore_spi::SpiError::Settlement(reject));
        }
        if tx.commit().await.is_err() {
            return Err(frame_spi_error());
        }
        // The freshness check opens its own lease of the same handle: this one goes back first.
        drop(lease);
        let store = match self.current_store().await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return Err(mindcore_spi::SpiError::Settlement(reject)),
        };
        // The collection's projection must exist before the first snapshot: the decision checks
        // it too, and a projection moved between the two derivations would read as a moved set.
        let freshness = match &store {
            FrameStore::Writable(store) => {
                MindKnowledgePort::ensure_collection(
                    &self.authority.connection,
                    store.as_ref(),
                    &collection,
                )
                .await
            }
            FrameStore::ReadOnly(view) => {
                MindKnowledgePort::verify_collection_freshness_read_only(
                    &self.authority.connection,
                    view.as_deref(),
                    &collection,
                )
                .await
            }
        };
        if let SpokeResult::Reject(reject) = freshness {
            return Err(mindcore_spi::SpiError::Settlement(reject));
        }
        let scope = mindcore_spi::knowledge::ReadScope {
            mind: mind_id.to_owned(),
            collection: collection.clone(),
        };
        let admission = crate::spoke::SqliteReadAdmission::new(
            self.authority.connection.clone(),
            self.principal.principal_id.as_str().to_owned(),
        );
        let before = admitted_read_set(&admission, &scope, authorization_time).await?;
        let decision = match self
            .admit_frame_content_with_store(mind_id, authorization_time, &store)
            .await
        {
            SpokeResult::Ok(decision) => decision,
            SpokeResult::Reject(reject) => return Err(mindcore_spi::SpiError::Settlement(reject)),
        };
        let mut lease = match self.authority.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return Err(frame_spi_error()),
        };
        let grants = sqlx::query(
            "SELECT grant_id, subject_id, capabilities_json, context_ids_json, shared_access, expires_at, revoked_at, revision \
             FROM memory_grants WHERE space_id = ? AND principal_id = ? ORDER BY grant_id",
        )
        .bind(mind_id)
        .bind(self.principal.principal_id.as_str())
        .fetch_all(&mut *lease)
        .await
        .map_err(|_| frame_spi_error())?;
        let grants: Vec<_> = grants
            .into_iter()
            .map(|row| {
                serde_json::json!([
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
        let grant_snapshot =
            blake3::hash(&serde_json::to_vec(&grants).map_err(|_| frame_spi_error())?)
                .to_hex()
                .to_string();
        let rev: i64 = sqlx::query_scalar("SELECT rev FROM knowledge_rev WHERE id = 1")
            .fetch_one(&mut *lease)
            .await
            .map_err(|_| frame_spi_error())?;
        let rows = sqlx::query("SELECT collection, entry_id, projected_version, projected_commit, compiler_version FROM projection_cursors WHERE collection = ? ORDER BY entry_id")
            .bind(&decision.collection).fetch_all(&mut *lease).await.map_err(|_| frame_spi_error())?;
        // The admitted read set below takes its own lease through the admission port.
        drop(lease);
        let projection = rows
            .into_iter()
            .map(|row| mindcore_spi::frame::ProjectionWatermark {
                collection: row.get("collection"),
                entry_id: row.get("entry_id"),
                projected_version: row.get::<i64, _>("projected_version") as u64,
                projected_commit: row.get("projected_commit"),
                compiler_version: row.get("compiler_version"),
            })
            .collect();
        let mut suppressed: Vec<String> = decision
            .suppressed
            .iter()
            .map(|(collection, entry, section)| {
                serde_json::json!([collection, entry, section]).to_string()
            })
            .collect();
        suppressed.extend(decision.suppressed_facts.iter().cloned());
        let mut conflicts: Vec<String> = decision
            .admission
            .sections
            .iter()
            .filter(|(_, decision)| **decision == Suppression::Conflict)
            .map(|((collection, entry, section), _)| {
                serde_json::json!([collection, entry, section]).to_string()
            })
            .collect();
        conflicts.extend(decision.fact_conflicts.iter().cloned());
        // Test-only: a unit test retires a disclosure here, between the decision and the snapshot.
        #[cfg(test)]
        if let Some((arrived, release)) = admission_probe() {
            let _ = arrived.send(());
            release.notified().await;
        }
        let read_set = admitted_read_set(&admission, &scope, self.clock.now()).await?;
        if read_set != before {
            // A disclosure moved between the decision and the snapshot: the frame would carry
            // content the caller may no longer see.
            return Err(moved_frame());
        }
        let content = mindcore_spi::frame::FrameContent {
            collection: decision.collection.clone(),
            grant_snapshot,
            knowledge_rev: rev as u64,
            projection,
            suppressed,
            suppressed_reasons: decision.suppressed_fact_reasons.clone(),
            conflicts,
            unanchored: decision.unanchored_facts.clone(),
            read_set,
        };
        let facts = AdmittedFactVerifier::new(content.collection.clone());
        Ok(Box::new(AdmittedFrame {
            session: self,
            store,
            decision,
            content,
            mind: mind_id.to_owned(),
            carrier_entry_id,
            facts,
            memory: AdmittedMemoryVerifier::new(),
        }))
    }
}

#[async_trait::async_trait]
impl mindcore_spi::frame::FrameSnapshot for AdmittedFrame<'_> {
    fn content(&self) -> &mindcore_spi::frame::FrameContent {
        &self.content
    }

    fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
        Some(&self.facts)
    }

    fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
        Some(&self.memory)
    }

    async fn document_heads(&self) -> Result<Vec<(String, String)>, mindcore_spi::SpiError> {
        // The head inventory and the attribution walk are one owned Git snapshot: they are finite
        // work on the host's worker, so the task that awaits a frame never runs them itself. A
        // worker that did not finish keeps its typed refusal instead of a storage sentence.
        let services = self.session.services.clone();
        let collection = self.decision.collection.clone();
        match &self.store {
            FrameStore::Writable(documents) => {
                let documents = Arc::clone(documents);
                let heads = mindcore_spi::off_caller(&services, move || {
                    let mut heads = Vec::new();
                    for head in documents.heads(&collection)? {
                        let current =
                            documents.head_attribution(&head.document)?.ok_or_else(|| {
                                KnowledgeError::ProviderFailed(format!(
                                    "{}/{} names no head commit",
                                    head.document.collection, head.document.entry_id
                                ))
                            })?;
                        heads.push((head.document.entry_id, current.commit));
                    }
                    heads.sort();
                    Ok::<_, KnowledgeError>(heads)
                })
                .await?;
                heads.map_err(knowledge_refusal)
            }
            FrameStore::ReadOnly(Some(view)) => {
                let view = Arc::clone(view);
                let heads =
                    mindcore_spi::off_caller(&services, move || view.head_commits(&collection))
                        .await?;
                heads.map_err(knowledge_refusal)
            }
            FrameStore::ReadOnly(None) => Ok(Vec::new()),
        }
    }

    async fn read_rules(&self) -> Result<RuleSet, mindcore_spi::SpiError> {
        let documents = self.store.as_document_store(&self.session.services);
        let fence = StoreRuleVersionFence {
            documents: documents.as_ref(),
        };
        let rules = match RuleReader::read_rules(
            self.session,
            documents.as_ref(),
            &self.decision.collection,
            &self.decision.admission,
            &fence,
        )
        .await
        {
            SpokeResult::Ok(rules) => rules,
            SpokeResult::Reject(reject) => return Err(mindcore_spi::SpiError::Settlement(reject)),
        };
        self.resolve_fact_anchors(&rules.facts).await?;
        Ok(rules)
    }

    async fn search(
        &self,
        input: &mindcore_spi::RetrievalInput,
    ) -> Result<mindcore_spi::RetrievalResponse, mindcore_spi::SpiError> {
        let mut input = input.clone();
        input.visible = self.decision.visible.clone();
        match mindcore_spi::RetrievalChannel::search(
            &self.session.retrieval,
            &self.decision.collection,
            &input,
        )
        .await
        {
            SpokeResult::Ok(response) => Ok(response),
            SpokeResult::Reject(reject) => Err(mindcore_spi::SpiError::Settlement(reject)),
        }
    }

    async fn recall(
        &self,
        request: &spoke_schemas::MemoryRecallRequest,
        query: Option<&mindcore_spi::VectorQuery>,
    ) -> Result<mindcore_spi::PageVectors, mindcore_spi::SpiError> {
        let binding = crate::spoke::MemoryWorkflowBinding::new(
            self.session.authority.connection.clone(),
            false,
        )
        .with_frame_authorization_time(self.session.clock.now());
        let records = binding
            .frame_memory_page(&self.session.principal, request)
            .await?;
        self.resolve_memory_anchors(&records).await?;
        if let Some(query) = query {
            let expected = mindcore_spi::page_fact(&records);
            let binding = crate::spoke::MemoryWorkflowBinding::new(
                self.session.authority.connection.clone(),
                false,
            )
            .with_frame_authorization_time(self.session.clock.now());
            mindcore_spi::WorkflowBinding::recall_vectors(
                &binding,
                &self.session.principal,
                request,
                &query.identity,
                &expected,
            )
            .await
        } else {
            Ok(records
                .into_iter()
                .map(|record| mindcore_spi::PageVector {
                    record,
                    vector: None,
                })
                .collect())
        }
    }

    /// The registered carrier's derived `MindState`, read under a live `knowledge_read` grant on
    /// the trusted host clock: a fresh carrier or one without current-view records answers `None`.
    async fn cognition(&self) -> Result<Option<serde_json::Value>, mindcore_spi::SpiError> {
        let now = self.session.clock.now();
        let mut lease = self
            .session
            .authority
            .connection
            .acquire()
            .await
            .map_err(|_| frame_spi_error())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN DEFERRED")
            .await
            .map_err(|_| frame_spi_error())?;
        let result: Result<Option<serde_json::Value>, mindcore_spi::SpiError> = async {
            let space = SpaceId::new(self.mind.clone());
            if let SpokeResult::Reject(reject) = authorize_knowledge_at(
                &mut tx,
                self.session.principal.principal_id.as_str(),
                &space,
                &["knowledge_read"],
                now,
            )
            .await
            {
                return Err(mindcore_spi::SpiError::Settlement(reject));
            }
            let carrier =
                match read_entry(&mut tx, &self.content.collection, &self.carrier_entry_id).await {
                    SpokeResult::Ok(carrier) => carrier,
                    SpokeResult::Reject(reject)
                        if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                    {
                        return Ok(None)
                    }
                    SpokeResult::Reject(reject) => {
                        return Err(mindcore_spi::SpiError::Settlement(reject))
                    }
                };
            if !knowledge_entry_visible_to_viewpoint(&carrier, None) {
                return Ok(None);
            }
            let view = match mindcore_base::cognition::derive_mind_state(&carrier) {
                Ok(view) => view,
                Err(mindcore_base::cognition::MindError::NoRecords) => return Ok(None),
                Err(_) => return Err(frame_spi_error()),
            };
            match mindcore_base::cognition::mind_state_value(&view, self.mind.as_str()) {
                Ok(value) => Ok(Some(value)),
                Err(_) => Err(frame_spi_error()),
            }
        }
        .await;
        let _ = tx.rollback().await;
        result
    }

    /// The admitted non-carrier, non-spec Knowledge entries of this collection, returned only
    /// while a live `knowledge_read` grant still covers the Mind at the trusted host clock.
    async fn fact_knowledge(&self) -> Result<Vec<FrameItem>, mindcore_spi::SpiError> {
        let now = self.session.clock.now();
        let mut lease = self
            .session
            .authority
            .connection
            .acquire()
            .await
            .map_err(|_| frame_spi_error())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| frame_spi_error())?;
        let space = SpaceId::new(self.mind.clone());
        let checked = authorize_knowledge_at(
            &mut tx,
            self.session.principal.principal_id.as_str(),
            &space,
            &["knowledge_read"],
            now,
        )
        .await;
        let _ = tx.rollback().await;
        if let SpokeResult::Reject(reject) = checked {
            return Err(mindcore_spi::SpiError::Settlement(reject));
        }
        Ok(self.decision.fact_knowledge.clone())
    }

    /// The admitted fact entries with their ranking text and query-identity vectors.
    async fn fact_knowledge_candidates(
        &self,
        input: &mindcore_spi::RetrievalInput,
    ) -> Result<Vec<mindcore_spi::frame::FactKnowledgeCandidate>, mindcore_spi::SpiError> {
        let now = self.session.clock.now();
        let principal_id = self.session.principal.principal_id.as_str();
        let space = SpaceId::new(self.mind.clone());
        let mut lease = self
            .session
            .authority
            .connection
            .acquire()
            .await
            .map_err(|_| frame_spi_error())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| frame_spi_error())?;
        let checked =
            authorize_knowledge_at(&mut tx, principal_id, &space, &["knowledge_read"], now).await;
        if let SpokeResult::Reject(reject) = checked {
            let _ = tx.rollback().await;
            return Err(mindcore_spi::SpiError::Settlement(reject));
        }
        let admitted = &self.decision.fact_knowledge_entries;
        if admitted.is_empty() {
            let _ = tx.rollback().await;
            return Ok(Vec::new());
        }
        let ids: Vec<&str> = admitted
            .iter()
            .map(|(entry, _)| entry.entry_id.as_str())
            .collect();
        let ids = match serde_json::to_string(&ids) {
            Ok(ids) => ids,
            Err(_) => {
                let _ = tx.rollback().await;
                return Err(frame_spi_error());
            }
        };
        let revisions: Vec<(String, i64)> = match sqlx::query(
            "SELECT entry_id, revision FROM knowledge_entries \
             WHERE collection = ?1 \
               AND entry_id IN (SELECT value FROM json_each(?2))",
        )
        .bind(&self.content.collection)
        .bind(&ids)
        .fetch_all(&mut **tx)
        .await
        {
            Ok(rows) => rows
                .into_iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect(),
            Err(_) => {
                let _ = tx.rollback().await;
                return Err(frame_spi_error());
            }
        };
        let revisions: BTreeMap<String, u64> = revisions
            .into_iter()
            .map(|(entry_id, revision)| (entry_id, u64::try_from(revision).unwrap_or(1).max(1)))
            .collect();
        let page: Vec<(&str, u64)> = admitted
            .iter()
            .map(|(entry, _)| {
                let revision = revisions
                    .get(&entry.entry_id)
                    .copied()
                    .or(entry.revision)
                    .unwrap_or(1)
                    .max(1);
                (entry.entry_id.as_str(), revision)
            })
            .collect();
        let mut vectors: Vec<Option<Vec<f32>>> = vec![None; admitted.len()];
        if let Some(query) = &input.query {
            let hash = match vector_store::identity_hash(
                &query.identity.provider_id,
                &query.identity.model_id,
                &query.identity.model_version,
                query.identity.dim,
            ) {
                SpokeResult::Ok(hash) => hash,
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return Err(mindcore_spi::SpiError::Settlement(reject));
                }
            };
            match vector_store::read_knowledge_vectors(
                &mut **tx,
                &self.content.collection,
                &hash,
                &page,
                query.identity.dim,
            )
            .await
            {
                SpokeResult::Ok(found) => vectors = found,
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return Err(mindcore_spi::SpiError::Settlement(reject));
                }
            }
        }
        let _ = tx.rollback().await;
        Ok(admitted
            .iter()
            .cloned()
            .zip(vectors)
            .map(
                |((entry, item), vector)| mindcore_spi::frame::FactKnowledgeCandidate {
                    item,
                    text: crate::mind::knowledge_entry_text(&entry),
                    vector,
                },
            )
            .collect())
    }

    /// The release checkpoint over the served read's live authority: the admission port re-derives
    /// the Mind's read set for this frame's collection, so a `knowledge_read` grant revoked,
    /// expired or narrowed between admission and release refuses here, before any rule, procedure
    /// or item body is released. The clock is the host clock, never the caller's assembly time.
    async fn revalidate_release(&self) -> Result<(), mindcore_spi::SpiError> {
        let admission = crate::spoke::SqliteReadAdmission::new(
            self.session.authority.connection.clone(),
            self.session.principal.principal_id.as_str().to_owned(),
        );
        admission
            .release(
                &self.mind,
                &self.content.collection,
                self.session.clock.now(),
            )
            .await
            .map_err(knowledge_refusal)?;
        // Re-derive the admitted versioned read set: a document that left disclosure after the
        // release window's admission moves it, and the frame is refused rather than released.
        let live = admitted_read_set(
            &admission,
            &mindcore_spi::knowledge::ReadScope {
                mind: self.mind.clone(),
                collection: self.content.collection.clone(),
            },
            self.session.clock.now(),
        )
        .await?;
        if live != self.content.read_set {
            return Err(moved_frame());
        }
        Ok(())
    }

    /// Revalidate every host-named selection after routing: each record must still be live,
    /// still authorized for this session's principal at the host clock, and still at
    /// `selection.revision`. Empty `selections` returns immediately without acquiring a lease.
    async fn revalidate_host_selections(
        &self,
        selections: &[mindcore_spi::routing::HostSelection],
    ) -> Result<(), mindcore_spi::SpiError> {
        use sqlx::Connection as _;

        if selections.is_empty() {
            return Ok(());
        }
        let now = self.session.clock.now();
        let principal_id = self.session.principal.principal_id.as_str();
        let space = SpaceId::new(self.mind.clone());
        let scope = crate::base_scope(self.mind.clone());
        let repo = mindcore_sqlite::SqliteMemoryRepository;

        let mut lease = self
            .session
            .authority
            .connection
            .acquire()
            .await
            .map_err(|_| frame_spi_error())?;
        let mut tx = lease
            .begin_with("BEGIN")
            .await
            .map_err(|_| frame_spi_error())?;

        let mut wire_grants: Option<Vec<spoke_schemas::MemoryGrant>> = None;
        let mut admitted_collections: Option<Vec<String>> = None;
        let result: Result<(), mindcore_spi::SpiError> = async {
            for selection in selections {
                let target = classify_host_selection(
                    &selection.anchor,
                    &selection.record_id,
                    space.as_str(),
                )
                .ok_or_else(moved_frame)?;
                match target {
                    HostTarget::Memory => {
                        let Some(head) = crate::spoke::admission::record_head(
                            &repo,
                            &mut tx,
                            &space,
                            &selection.record_id,
                        )
                        .await
                        .map_err(|reject| {
                            mindcore_spi::SpiError::Settlement(reject.into_spoke())
                        })?
                        else {
                            return Err(moved_frame());
                        };
                        let grants = match &wire_grants {
                            Some(grants) => grants,
                            None => {
                                let loaded =
                                    load_live_grants(&mut tx, principal_id, &space, now).await?;
                                wire_grants.insert(loaded)
                            }
                        };
                        let subject_id = head.subject_id.as_str();
                        let record_scope = crate::spoke::admission::Scope::from(&head.scope);
                        let reads = crate::spoke::admission::covered(
                            grants,
                            principal_id,
                            space.as_str(),
                            now,
                            &record_scope.requirement("records_read", subject_id),
                        ) || crate::spoke::admission::covered(
                            grants,
                            principal_id,
                            space.as_str(),
                            now,
                            &record_scope.requirement("recall", subject_id),
                        );
                        if !reads || head.tombstoned {
                            return Err(moved_frame());
                        }
                        let Some(record) = crate::spoke::admission::record(
                            &repo,
                            &mut tx,
                            &space,
                            &selection.record_id,
                        )
                        .await
                        .map_err(|reject| {
                            mindcore_spi::SpiError::Settlement(reject.into_spoke())
                        })?
                        else {
                            return Err(moved_frame());
                        };
                        if record.revision.as_u64() != Some(selection.revision) {
                            return Err(moved_frame());
                        }
                    }
                    HostTarget::Knowledge {
                        collection,
                        entry_id,
                    } => {
                        let grants =
                            match &wire_grants {
                                Some(grants) => grants,
                                None => {
                                    let loaded =
                                        match load_live_grants(&mut tx, principal_id, &space, now)
                                            .await
                                        {
                                            Ok(grants) => grants,
                                            Err(mindcore_spi::SpiError::Settlement(reject))
                                                if reject.code
                                                    == SpokeRejectCode::NotAuthorized =>
                                            {
                                                return Err(moved_frame());
                                            }
                                            Err(err) => return Err(err),
                                        };
                                    wire_grants.insert(loaded)
                                }
                            };
                        if !crate::spoke::admission::one_grant_covers(
                            grants,
                            principal_id,
                            space.as_str(),
                            now,
                            &[crate::spoke::admission::space_requirement("knowledge_read")],
                        ) {
                            return Err(moved_frame());
                        }
                        if collection != self.content.collection {
                            let collections = match &admitted_collections {
                                Some(collections) => collections,
                                None => {
                                    let loaded = match mindcore_sqlite::admitted_collections_in(
                                        &mut tx, &self.mind,
                                    )
                                    .await
                                    {
                                        SpokeResult::Ok(collections) => collections,
                                        SpokeResult::Reject(reject) => {
                                            return Err(mindcore_spi::SpiError::Settlement(reject));
                                        }
                                    };
                                    admitted_collections.insert(loaded)
                                }
                            };
                            if !collections.iter().any(|admitted| admitted == collection) {
                                return Err(moved_frame());
                            }
                        }
                        let row = sqlx::query(
                            "SELECT revision, payload, superseded_by, revoked_at \
                             FROM knowledge_entries \
                             WHERE collection = ? AND entry_id = ?",
                        )
                        .bind(collection)
                        .bind(entry_id.as_ref())
                        .fetch_optional(&mut *tx)
                        .await
                        .map_err(|_| frame_spi_error())?;
                        let Some(row) = row else {
                            return Err(moved_frame());
                        };
                        if row.get::<Option<String>, _>("superseded_by").is_some()
                            || row.get::<Option<String>, _>("revoked_at").is_some()
                        {
                            return Err(moved_frame());
                        }
                        let revision = row.get::<i64, _>("revision");
                        if u64::try_from(revision).ok() != Some(selection.revision) {
                            return Err(moved_frame());
                        }
                        let payload: String = row.get("payload");
                        let entry: KnowledgeEntry =
                            serde_json::from_str(&payload).map_err(|_| frame_spi_error())?;
                        match filter_knowledge_entries_by_scope(
                            std::slice::from_ref(&entry),
                            &scope,
                        ) {
                            SpokeResult::Ok(visible) if !visible.is_empty() => {}
                            SpokeResult::Ok(_) => return Err(moved_frame()),
                            SpokeResult::Reject(reject) => {
                                return Err(mindcore_spi::SpiError::Settlement(reject));
                            }
                        }
                    }
                }
            }
            Ok(())
        }
        .await;
        let _ = tx.rollback().await;
        result
    }
}

enum HostTarget<'a> {
    Memory,
    Knowledge {
        collection: &'a str,
        entry_id: std::borrow::Cow<'a, str>,
    },
}

fn non_blank_str(value: &serde_json::Value) -> Option<&str> {
    value.as_str().filter(|s| !s.trim().is_empty())
}

fn matches_knowledge_triple(
    record_id: &str,
    collection: &str,
    entry_id: &str,
    section_id: &str,
) -> bool {
    serde_json::to_string(&[collection, entry_id, section_id])
        .is_ok_and(|triple| triple == record_id)
}

/// Classify a [`mindcore_spi::routing::HostSelection`] anchor and `record_id` strictly by its
/// explicit target discriminant. Returns `None` for missing, malformed, conflicting, or
/// cross-space anchors and identities.
fn classify_host_selection<'a>(
    anchor: &'a serde_json::Value,
    record_id: &'a str,
    expected_space: &str,
) -> Option<HostTarget<'a>> {
    if record_id.trim().is_empty() {
        return None;
    }
    // Unanchored knowledge emitted by `mindcore_spi::routing::route::ranked_records`:
    // `[collection, entry_id, section_id]`.
    if let Some(items) = anchor.as_array() {
        let [col, entry, section] = items.as_slice() else {
            return None;
        };
        let collection = non_blank_str(col)?;
        let entry_id = non_blank_str(entry)?;
        let section_id = non_blank_str(section)?;
        if record_id != entry_id
            && !matches_knowledge_triple(record_id, collection, entry_id, section_id)
        {
            return None;
        }
        return Some(HostTarget::Knowledge {
            collection,
            entry_id: std::borrow::Cow::Borrowed(entry_id),
        });
    }
    let object = anchor.as_object()?;
    if let Some(space_id) = object.get("space_id") {
        if space_id.as_str() != Some(expected_space) {
            return None;
        }
    }
    if let Some(space_id) = anchor.pointer("/extensions/mindcore/document_ref/space_id") {
        if space_id.as_str() != Some(expected_space) {
            return None;
        }
    }
    let top_collection = match object.get("collection") {
        None => None,
        Some(value) => Some(non_blank_str(value)?),
    };
    let ext_collection = match anchor.pointer("/extensions/mindcore/document_ref/collection") {
        None => None,
        Some(value) => Some(non_blank_str(value)?),
    };
    let collection = match (top_collection, ext_collection) {
        (Some(top), Some(ext)) if top != ext => return None,
        (Some(col), _) | (_, Some(col)) => Some(col),
        (None, None) => None,
    };
    match object.get("kind") {
        Some(kind) => {
            if kind.as_str() == Some("memory_record") && collection.is_none() {
                Some(HostTarget::Memory)
            } else {
                None
            }
        }
        None => {
            let collection = collection?;
            let top_entry_id = match object.get("entry_id") {
                None => None,
                Some(value) => Some(non_blank_str(value)?),
            };
            let ext_entry_id = match anchor.pointer("/extensions/mindcore/document_ref/entry_id") {
                None => None,
                Some(value) => Some(non_blank_str(value)?),
            };
            let anchor_entry_id = match (top_entry_id, ext_entry_id) {
                (Some(top), Some(ext)) if top != ext => return None,
                (Some(id), _) | (_, Some(id)) => Some(id),
                (None, None) => None,
            };
            let section_id = match object.get("section_id") {
                None => None,
                Some(value) => Some(non_blank_str(value)?),
            };
            let entry_id = match anchor_entry_id {
                Some(entry_id) => {
                    let exact_id = record_id == entry_id;
                    let exact_triple = section_id.is_some_and(|section_id| {
                        matches_knowledge_triple(record_id, collection, entry_id, section_id)
                    });
                    if !exact_id && !exact_triple {
                        return None;
                    }
                    std::borrow::Cow::Borrowed(entry_id)
                }
                None => {
                    if record_id.trim_start().starts_with('[') {
                        let parsed: serde_json::Value = serde_json::from_str(record_id).ok()?;
                        let [col, entry, section] = parsed.as_array()?.as_slice() else {
                            return None;
                        };
                        let col = non_blank_str(col)?;
                        let entry = non_blank_str(entry)?;
                        let section = non_blank_str(section)?;
                        if col != collection
                            || section_id.is_some_and(|expected| expected != section)
                            || !matches_knowledge_triple(record_id, col, entry, section)
                        {
                            return None;
                        }
                        std::borrow::Cow::Owned(entry.to_owned())
                    } else {
                        std::borrow::Cow::Borrowed(record_id)
                    }
                }
            };
            Some(HostTarget::Knowledge {
                collection,
                entry_id,
            })
        }
    }
}

async fn load_live_grants(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    principal_id: &str,
    space: &SpaceId,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<spoke_schemas::MemoryGrant>, mindcore_spi::SpiError> {
    let rows = crate::spoke::admission::admit_mind_at(tx, principal_id, space, now)
        .await
        .map_err(|reject| mindcore_spi::SpiError::Settlement(reject.into_spoke()))?;
    crate::spoke::admission::live_wire_grants(&rows, now)
        .map_err(|reject| mindcore_spi::SpiError::Settlement(reject.into_spoke()))
}

/// The refusal a frame whose snapshot moved gives: retry assembly.
fn moved_frame() -> mindcore_spi::SpiError {
    mindcore_spi::SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: "frame snapshot moved; retry assembly".into(),
        details: None,
    })
}

impl AdmittedFrame<'_> {
    /// Resolve every shape-valid Fact anchor of this admission against its source bytes, recording
    /// each result on the per-admission cache the synchronous verifier reads. A source outside the
    /// admitted read set, a stale version, a missing section, a span outside the source or a digest
    /// mismatch records `false`, so assembly refuses with the named failure; a storage failure
    /// propagates as the fixed text and never carries a source or Fact byte.
    async fn resolve_fact_anchors(
        &self,
        facts: &[mindcore_spi::frame::RuleFact],
    ) -> Result<(), mindcore_spi::SpiError> {
        // The frame's own trusted clock authorizes these source reads, exactly as admission,
        // the read set and release do; the wall clock would refuse a grant live at host time.
        // The port samples the clock per authorization, so no anchor reuses another's instant.
        let admission = SqliteReadAdmission::new(
            self.session.authority.connection.clone(),
            self.session.principal.principal_id.as_str().to_owned(),
        )
        .with_clock(Arc::clone(&self.session.clock));
        let documents: Arc<dyn DocumentStore> =
            self.store.as_document_store(&self.session.services);
        let binding =
            ProjectionReadBinding::new(self.session.authority.connection.clone(), documents);
        let reader = AdmittedReadBinding {
            binding: &binding,
            admission: &admission,
        };
        let scope = ReadScope {
            mind: self.mind.clone(),
            collection: self.content.collection.clone(),
        };
        for fact in facts {
            // The SPI's complete shape gate runs before any source read: a Fact it will refuse by
            // name must never reach storage, or an unreadable source would replace the named
            // refusal with the fixed storage error. Nothing is cached for it.
            if !mindcore_spi::frame::valid_fact_anchor(fact.source_anchor.as_ref()) {
                continue;
            }
            let anchor = fact.source_anchor.as_ref().and_then(|anchor| {
                let namespace = anchor.pointer("/extensions/mindcore")?;
                // A capture stored under the legacy `quote_span` nesting names its document one
                // level down. Without one there it stays unresolved, and the verifier refuses the
                // Fact by name instead of this gate calling the stored shape malformed.
                match namespace.get("document_ref") {
                    Some(_) => SourceAnchorCarrier::from_value(namespace),
                    None => namespace
                        .get("quote_span")
                        .and_then(SourceAnchorCarrier::from_value),
                }
            });
            let Some(anchor) = anchor else {
                continue;
            };
            let admitted = self
                .content
                .read_set
                .iter()
                .any(|(collection, entry, version)| {
                    *collection == anchor.document.collection
                        && *entry == anchor.document.entry_id
                        && *version == anchor.version
                });
            if !admitted {
                self.facts.record(&fact.entry_id, false);
                continue;
            }
            let verified = if anchor.section_id.is_empty() {
                let version = DocumentVersion {
                    document: anchor.document.clone(),
                    version: anchor.version,
                };
                // The live admission check is a storage read: a provider failure is a storage
                // failure and propagates, while an absent or unauthorized source stays a failed
                // anchor (fail-closed, bodyless) rather than a storage error.
                if let Err(error) = reader
                    .admission
                    .admit(&scope, ReadTarget::Version(&version))
                    .await
                {
                    if storage_failure(&error) {
                        return Err(storage_refusal(&error));
                    }
                    self.facts.record(&fact.entry_id, false);
                    continue;
                }
                match self.session.documents.blob(&version).await {
                    Ok(bytes) => whole_document_span_verifies(&bytes, &anchor),
                    Err(error) if storage_failure(&error) => return Err(storage_refusal(&error)),
                    Err(_) => false,
                }
            } else {
                match reader.hydrate(Some(&scope), &anchor.handle()).await {
                    Ok(_) => true,
                    Err(error) if storage_failure(&error) => return Err(storage_refusal(&error)),
                    Err(_) => false,
                }
            };
            self.facts.record(&fact.entry_id, verified);
        }
        Ok(())
    }

    /// Resolve every full-document Memory anchor of this admission's recalled records against its
    /// source bytes, recording each result on the per-admission cache the synchronous verifier
    /// reads. A legacy `{start, end}` span parses to no anchor and stays unverified; a source
    /// outside the admitted read set, a stale version, a span outside the source or a digest
    /// mismatch records `false`, so assembly excludes and names the record. The hydrated bytes must
    /// equal the record body. A storage fault is recorded against the key and answered only when
    /// the verifier is asked (`frame_spi_error`): a halted frame carries no soft Memory, so the
    /// hard-rule overflow result must survive a soft-only source fault. The fault is still
    /// bodyless and never carries a source or Memory byte.
    async fn resolve_memory_anchors(
        &self,
        records: &[spoke_schemas::RetainedRecord],
    ) -> Result<(), mindcore_spi::SpiError> {
        let admission = SqliteReadAdmission::new(
            self.session.authority.connection.clone(),
            self.session.principal.principal_id.as_str().to_owned(),
        )
        .with_clock(Arc::clone(&self.session.clock));
        let documents: Arc<dyn DocumentStore> =
            self.store.as_document_store(&self.session.services);
        let binding =
            ProjectionReadBinding::new(self.session.authority.connection.clone(), documents);
        let reader = AdmittedReadBinding {
            binding: &binding,
            admission: &admission,
        };
        let scope = ReadScope {
            mind: self.mind.clone(),
            collection: self.content.collection.clone(),
        };
        for row in records {
            let spoke_schemas::RetainedRecord::LiveRecord(record) = row else {
                continue;
            };
            // A storage fault on this record poisons every anchor of it; a host refusal keeps its
            // own cause so the verifier answers what a caller can act on.
            let mut fault: Option<Option<SpokeReject>> = None;
            let body = record.content.text.as_str();
            let revision = record.revision.get();
            // Every anchor this record resolved to: `Some(answer)`, or `None` for a storage
            // fault. One unreadable source leaves the whole record unproven, so a fault poisons
            // every anchor of the record: SPI stops at the first verified anchor, so a fault
            // recorded only against a later anchor would never surface, and the release fence
            // compares metadata rather than re-asking the verifier.
            let mut outcomes: Vec<(MemoryAnchorKey, Option<bool>)> = Vec::new();
            for anchor in &record.provenance.anchors {
                let namespace = anchor
                    .extensions
                    .0
                    .iter()
                    .find(|(namespace, _)| namespace.as_str() == "mindcore")
                    .map(|(_, member)| member);
                // `conversation_ref` and `manual_note` name no file bytes: only a `document_span`
                // is a file anchor whose span is verified against its source document.
                if matches!(
                    namespace.and_then(|member| {
                        memory_provenance_kind(member, anchor.span.is_some())
                    }),
                    Some(MemoryProvenanceKind::ConversationRef | MemoryProvenanceKind::ManualNote)
                ) {
                    continue;
                }
                let Some(span) = namespace.and_then(|member| member.get("quote_span")) else {
                    continue;
                };
                let key = MemoryAnchorKey::new(&anchor.source_id, span, body, revision);
                let Some(carrier) = MemoryAnchorCarrier::from_quote_span(span) else {
                    // A legacy minimal span names no document, version or digest: it stays
                    // unverified rather than promoted to a trusted anchor.
                    outcomes.push((key, Some(false)));
                    continue;
                };
                let handle = carrier.handle();
                let admitted = self
                    .content
                    .read_set
                    .iter()
                    .any(|(collection, entry, version)| {
                        *collection == handle.document.collection
                            && *entry == handle.document.entry_id
                            && *version == handle.version
                    });
                if !admitted {
                    outcomes.push((key, Some(false)));
                    continue;
                }
                let outcome = if handle.section.is_empty() {
                    let version = DocumentVersion {
                        document: handle.document.clone(),
                        version: handle.version,
                    };
                    match reader
                        .admission
                        .admit(&scope, ReadTarget::Version(&version))
                        .await
                    {
                        Err(error) if storage_failure(&error) => {
                            fault = Some(error.host_blocking_refusal());
                            None
                        }
                        Err(_) => Some(false),
                        Ok(_) => match self.session.documents.blob(&version).await {
                            Ok(bytes) => Some(
                                whole_document_span_verifies(&bytes, &carrier.0)
                                    && std::str::from_utf8(&bytes[handle.span.clone()]) == Ok(body),
                            ),
                            Err(error) if storage_failure(&error) => {
                                fault = Some(error.host_blocking_refusal());
                                None
                            }
                            Err(_) => Some(false),
                        },
                    }
                } else {
                    match reader.hydrate(Some(&scope), &handle).await {
                        Ok(hydrated) => {
                            Some(String::from_utf8(hydrated.bytes).as_deref() == Ok(body))
                        }
                        Err(error) if storage_failure(&error) => {
                            fault = Some(error.host_blocking_refusal());
                            None
                        }
                        Err(_) => Some(false),
                    }
                };
                outcomes.push((key, outcome));
            }
            if outcomes.iter().any(|(_, outcome)| outcome.is_none()) {
                for (key, _) in outcomes {
                    self.memory.record_fault(key, fault.clone().flatten());
                }
            } else {
                for (key, outcome) in outcomes {
                    self.memory.record(key, outcome == Some(true));
                }
            }
        }
        Ok(())
    }
}

/// Whether a source-resolution error is a storage failure rather than a failed anchor: only a
fn storage_failure(error: &KnowledgeError) -> bool {
    matches!(
        error,
        KnowledgeError::ProviderFailed(_) | KnowledgeError::HostBlockingFailed { .. }
    )
}

/// The refusal a storage fault travels as: the host's own when the seam named it, the fixed storage
/// sentence otherwise. A host that did not finish a job is not evidence about a source.
fn storage_refusal(error: &KnowledgeError) -> mindcore_spi::SpiError {
    match error.host_blocking_refusal() {
        Some(reject) => mindcore_spi::SpiError::Settlement(reject),
        None => frame_spi_error(),
    }
}

/// A whole-document anchor names no section, so it proves the whole pinned artefact: the range
/// must be exactly `[0, len)` and the whole blob must hash to the first 32 lowercase hex
/// characters of the anchor's `span_digest`. A digest over a proper subrange proves only that
/// subrange, so it is not a whole-document proof and refuses.
fn whole_document_span_verifies(bytes: &[u8], anchor: &SourceAnchorCarrier) -> bool {
    if anchor.byte_start != 0 || usize::try_from(anchor.byte_end) != Ok(bytes.len()) {
        return false;
    }
    blake3::hash(bytes).to_hex()[..32] == anchor.span_digest
}

/// The admitted layered read set of one frame collection, from the served admission port: the
/// disclosed documents at their projected heads, ordered by `(collection, entry_id)`. Admission
/// derives it, and the release checkpoint derives it again.
async fn admitted_read_set(
    admission: &crate::spoke::SqliteReadAdmission,
    scope: &mindcore_spi::knowledge::ReadScope,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<(String, String, u64)>, mindcore_spi::SpiError> {
    let mut set: Vec<(String, String, u64)> = admission
        .candidates_at(scope, now)
        .await
        .map_err(knowledge_refusal)?
        .into_iter()
        .filter(|version| version.document.collection == scope.collection)
        .map(|version| {
            (
                version.document.collection,
                version.document.entry_id,
                version.version,
            )
        })
        .collect();
    set.sort();
    Ok(set)
}

/// A served-read refusal as the frame's answer: a capability or absence refusal is the plain
/// admission refusal; anything else is the fixed storage error.
fn knowledge_refusal(error: mindcore_spi::knowledge::KnowledgeError) -> mindcore_spi::SpiError {
    match error {
        mindcore_spi::knowledge::KnowledgeError::CapabilityUnavailable(_)
        | mindcore_spi::knowledge::KnowledgeError::NotFound(_) => {
            mindcore_spi::SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                message: "knowledge scope not authorized".into(),
                details: None,
            })
        }
        _ => frame_spi_error(),
    }
}

fn frame_spi_error() -> mindcore_spi::SpiError {
    mindcore_spi::SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message: "knowledge storage is unavailable".into(),
        details: None,
    })
}

/// Test-only: the pause between the admission decision and the read-set snapshot.
#[cfg(test)]
type AdmissionProbe = (
    tokio::sync::mpsc::UnboundedSender<()>,
    Arc<tokio::sync::Notify>,
);

#[cfg(test)]
tokio::task_local! {
    static ADMISSION_PAUSE: AdmissionProbe;
}

#[cfg(test)]
fn admission_probe() -> Option<AdmissionProbe> {
    ADMISSION_PAUSE.try_with(Clone::clone).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Utc;
    use mindcore_spi::frame::{FactAnchorVerifier, FrameDeps, FrameRequest};
    use mindcore_spi::knowledge::{DocumentRef, StageRequest};
    use mindcore_spi::{RetrievalChannel, RetrievalInput, SpiError, VisibleSet};
    use mindcore_sqlite::projection::{
        replace_document, DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow,
        SectionRow,
    };
    use mindcore_sqlite::TenantAuthorities;
    use serde_json::{json, Value};

    #[cfg(feature = "serving")]
    fn ok<T>(answer: SpokeResult<T>) -> T {
        match answer {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        }
    }

    fn principal(tenant: &str) -> Principal {
        serde_json::from_value(serde_json::json!({
            "principal_id": "test",
            "extensions": { "mindcore": { "tenant": tenant } }
        }))
        .unwrap()
    }

    /// Project and refresh one collection after an out-of-band publish: the explicit recovery a
    /// read now expects instead of performing it itself.
    async fn project_and_refresh(
        connection: &mindcore_sqlite::ConnectionHandle,
        store: &GitDocumentStore,
        collection: &str,
    ) {
        match crate::spoke::entry::catchup::catch_up_collection(connection, store, collection).await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the projection walk: {reject:?}"),
        }
        let owned = connection.clone();
        match crate::spoke::entry::evidence::refresh(connection, store, &[], |document, version| {
            let connection = owned.clone();
            let document = document.clone();
            async move {
                crate::spoke::entry::evidence::projected_shape(&connection, &document, version)
                    .await
            }
        })
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the derived refresh: {reject:?}"),
        }
    }

    /// Q01-AC46: the serve assembly validates one composition even when no override builder runs.
    #[cfg(feature = "serving")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_serve_assembly_refuses_two_host_compositions() {
        use mindcore_spi::{Blocking, BlockingJoin, BlockingOutcome, HostServices};

        struct Pending;
        impl mindcore_spi::Timer for Pending {
            fn sleep(&self, _duration: std::time::Duration) -> mindcore_spi::DeadlineTimer {
                mindcore_spi::DeadlineTimer::new(Box::pin(std::future::pending()))
            }
        }
        struct Inline;
        impl Blocking for Inline {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn std::any::Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn std::any::Any + Send>> {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                    .map_err(BlockingJoin::new);
                BlockingOutcome::new(Box::pin(std::future::ready(outcome)))
            }
        }

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(ok(TenantAuthorities::open(temp.path().join("root")).await));
        let store = mindcore_sqlite::MindStore::open(&temp.path().join("host.db"))
            .await
            .unwrap();
        let repos = Arc::new(
            crate::spoke::entry::TenantRepos::new(Arc::clone(&authorities))
                .with_host_services(HostServices::new(Arc::new(Pending), Arc::new(Inline))),
        );
        let refused = crate::MindcoreServe::new(store, authorities, repos, false, |_| Ok(()));
        match refused {
            SpokeResult::Reject(refusal) => {
                assert_eq!(refusal.code, SpokeRejectCode::InternalError);
                assert_eq!(
                    refusal.message,
                    "the assembly cannot serve two host compositions"
                );
            }
            SpokeResult::Ok(_) => panic!("a mixed serve assembly must never be built"),
        }
    }

    /// Q01-AC39: the frame's head inventory and attribution walk are one owned job, so they run on
    /// the host's worker and a worker that did not finish keeps its typed refusal.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn document_heads_runs_its_git_snapshot_on_the_host_worker() {
        use std::any::Any;
        use std::sync::Mutex;

        use crate::knowledge::store::GitDocumentStore;
        use mindcore_spi::knowledge::DocumentStore;
        use mindcore_spi::{Blocking, BlockingJoin, BlockingOutcome, HostServices};

        struct Pending;
        impl mindcore_spi::Timer for Pending {
            fn sleep(&self, _duration: std::time::Duration) -> mindcore_spi::DeadlineTimer {
                mindcore_spi::DeadlineTimer::new(Box::pin(std::future::pending()))
            }
        }
        struct Recorded {
            ran_on: Arc<Mutex<Vec<std::thread::ThreadId>>>,
        }
        impl Blocking for Recorded {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                let ran_on = Arc::clone(&self.ran_on);
                let (send, recv) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    ran_on.lock().unwrap().push(std::thread::current().id());
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .map_err(BlockingJoin::new);
                    let _ = send.send(outcome);
                });
                BlockingOutcome::new(Box::pin(async move {
                    match recv.await {
                        Ok(outcome) => outcome,
                        Err(_) => Err(BlockingJoin::new(Box::new(()))),
                    }
                }))
            }
        }
        struct Refusing;
        impl Blocking for Refusing {
            fn call(
                &self,
                _job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                BlockingOutcome::new(Box::pin(std::future::ready(Err(BlockingJoin::new(
                    Box::new(()),
                )))))
            }
        }

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let db = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let ran_on = Arc::new(Mutex::new(Vec::new()));
        let services = HostServices::new(
            Arc::new(Pending),
            Arc::new(Recorded {
                ran_on: Arc::clone(&ran_on),
            }),
        );
        let repos = Arc::new(
            crate::spoke::entry::TenantRepos::new(Arc::clone(&authorities))
                .with_host_services(services),
        );
        let store: Arc<GitDocumentStore> = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let document = DocumentRef {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
        };
        let attempt = store.begin_attempt().await.expect("an attempt");
        let staged = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.a.md",
                bytes: b"# spec.a\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged candidate");
        store
            .publish(&attempt, &staged)
            .await
            .expect("a published version");
        ran_on.lock().unwrap().clear();
        let awaiting = std::thread::current().id();

        let composition = FrameComposition {
            principal: principal("acme"),
            authority: Arc::clone(&db),
            repos: None,
            fixed_writable: Some(Arc::clone(&store)),
            documents: Arc::clone(&store) as Arc<dyn DocumentStore>,
            services: store.services().clone(),
            retrieval: mindcore_sqlite::retrieval::SqliteRetrieval::new(db.connection.clone()),
            clock: Arc::new(mindcore_spi::frame::SystemFrameClock),
        };
        let frame = admitted_for(&composition, "c1");
        let heads = mindcore_spi::frame::FrameSnapshot::document_heads(&frame)
            .await
            .expect("the head snapshot");
        assert_eq!(
            heads,
            vec![("spec.a".to_string(), staged.commit.0.clone())],
            "the snapshot names the published head"
        );
        {
            let ran = ran_on.lock().unwrap();
            assert!(!ran.is_empty(), "the head scan ran as a host job");
            assert!(
                ran.iter().all(|id| *id != awaiting),
                "the head scan ran off the awaiting task: {ran:?}"
            );
        }

        // The same open store, composed with a worker that refuses: the snapshot is the only job
        // here, so the refusal can only be the head scan's.
        let refusing_store = Arc::new(
            (*store)
                .clone()
                .with_host_services(HostServices::new(Arc::new(Pending), Arc::new(Refusing))),
        );
        let refusing_composition = FrameComposition {
            principal: principal("acme"),
            authority: Arc::clone(&db),
            repos: None,
            fixed_writable: Some(Arc::clone(&refusing_store)),
            documents: Arc::clone(&refusing_store) as Arc<dyn DocumentStore>,
            services: refusing_store.services().clone(),
            retrieval: mindcore_sqlite::retrieval::SqliteRetrieval::new(db.connection.clone()),
            clock: Arc::new(mindcore_spi::frame::SystemFrameClock),
        };
        let frame = admitted_for(&refusing_composition, "c1");
        let refused = mindcore_spi::frame::FrameSnapshot::document_heads(&frame).await;
        let mindcore_spi::SpiError::Settlement(reject) = refused.expect_err("the worker refuses")
        else {
            panic!("a failed head scan is a settlement refusal");
        };
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the fixed details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }

    /// An admitted frame over one composition, with only the fields the head snapshot reads.
    fn admitted_for<'a>(session: &'a FrameComposition, collection: &str) -> AdmittedFrame<'a> {
        let store = session
            .fixed_writable
            .as_ref()
            .map(|store| FrameStore::Writable(Arc::clone(store)))
            .unwrap_or(FrameStore::ReadOnly(None));
        AdmittedFrame {
            session,
            store,
            decision: FrameAdmissionDecision {
                collection: collection.to_string(),
                admission: FrameAdmission::default(),
                visible: VisibleSet::new(),
                suppressed: Vec::new(),
                suppressed_facts: Vec::new(),
                suppressed_fact_reasons: BTreeMap::new(),
                unanchored_facts: Vec::new(),
                fact_conflicts: Vec::new(),
                fact_knowledge: Vec::new(),
                fact_knowledge_entries: Vec::new(),
            },
            content: mindcore_spi::frame::FrameContent {
                collection: collection.to_string(),
                grant_snapshot: String::new(),
                knowledge_rev: 0,
                projection: Vec::new(),
                suppressed: Vec::new(),
                suppressed_reasons: BTreeMap::new(),
                conflicts: Vec::new(),
                unanchored: Vec::new(),
                read_set: Vec::new(),
            },
            mind: "m".to_string(),
            carrier_entry_id: "ke_carrier".to_string(),
            facts: AdmittedFactVerifier::new(collection.to_string()),
            memory: AdmittedMemoryVerifier::new(),
        }
    }

    #[cfg(feature = "serving")]
    #[tokio::test]
    async fn serve_factory_uses_its_tenant_repositories() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = mindcore_sqlite::MindStore::open(&temp.path().join("host.db"))
            .await
            .unwrap();
        let serve = ok(crate::MindcoreServe::new(
            store,
            authorities,
            repos,
            false,
            |_| Ok(()),
        ));
        let composition = match serve
            .frame_composition_for_authenticated_principal(principal("acme"))
            .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(composition.authority().tenant, "acme");
        assert_eq!(composition.principal().principal_id.as_str(), "test");
    }

    /// A caller whose grant lacks `knowledge_read` is refused before the catch-up attempt. This
    /// covers the no-grant path only; a revocation between the check and the write is the release
    /// checkpoint's race, documented above.
    #[tokio::test]
    async fn an_unauthorized_caller_causes_no_projection_write() {
        use mindcore_base::boundary::CallerId;
        use mindcore_base::ids::MindId;
        use mindcore_spi::frame::FrameSession;

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let mut lease = authority.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: Some(MindId::new("mind")),
                display_name: None,
                owner: CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        }
        tx.commit().await.unwrap();
        drop(lease);
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&MindId::new("mind"));
        // A document the collection's catch-up would project, if it were ever allowed to run.
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let documents = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        };
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: "spec.doc".into(),
        };
        let attempt = documents.begin_attempt().await.unwrap();
        let staged = documents
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.doc.md",
                bytes: b"---\ncanonical_path: docs/spec.doc.md\nsummary: Spec\n---\n\n# Spec\n\n## Rule {#rule kind=rule}\n\nKeep this.\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .unwrap();
        documents.publish(&attempt, &staged).await.unwrap();
        // The caller keeps a live grant, but not `knowledge_read`.
        sqlx::query(
            "UPDATE memory_grants SET capabilities_json = '[\"recall\"]' \
             WHERE space_id = 'mind' AND principal_id = 'test'",
        )
        .execute(&mut *authority.connection.acquire().await.unwrap())
        .await
        .expect("the narrowed grant");

        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        match composition.admit("mind").await {
            Err(mindcore_spi::SpiError::Settlement(refusal)) => {
                assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized)
            }
            Ok(_) => panic!("a caller without knowledge_read must be refused"),
            Err(other) => panic!("{other:?}"),
        }
        let projected: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM documents WHERE collection = ?")
                .bind(&collection)
                .fetch_one(&mut *authority.connection.acquire().await.unwrap())
                .await
                .expect("the projection count");
        assert_eq!(
            projected, 0,
            "an unauthorized caller must not cause a projection write"
        );
    }

    /// SEC-01: a disclosure retired between the admission decision and the read-set snapshot
    /// refuses the frame, instead of admitting content the caller may no longer see.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_retirement_between_the_decision_and_the_snapshot_refuses() {
        use mindcore_base::boundary::CallerId;
        use mindcore_base::ids::MindId;
        use mindcore_spi::frame::FrameSession;

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let mut lease = authority.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: Some(MindId::new("mind")),
                display_name: None,
                owner: CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        }
        tx.commit().await.unwrap();
        drop(lease);
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&MindId::new("mind"));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let documents = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        };
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: "spec.doc".into(),
        };
        let attempt = documents.begin_attempt().await.unwrap();
        let staged = documents
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.doc.md",
                bytes: b"---\ncanonical_path: docs/spec.doc.md\nsummary: Spec\n---\n\n# Spec\n\n## Rule {#rule kind=rule}\n\nKeep this.\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .unwrap();
        documents.publish(&attempt, &staged).await.unwrap();
        project_and_refresh(&authority.connection, documents.as_ref(), &collection).await;
        let mut lease = authority.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        match mindcore_sqlite::write_entry(
            &mut tx,
            &collection,
            spoke_schemas::KnowledgeEntry {
                adoption_anchor: None,
                body: spoke_schemas::knowledge_entry::KnowledgeEntryBody::default(),
                canonical_name:
                    spoke_schemas::knowledge_entry::KnowledgeEntryCanonicalName::try_from(
                        "spec.doc".to_owned(),
                    )
                    .expect("a canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: "spec.doc".to_owned(),
                entry_type: "spec".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
                source_anchor: None,
                status: "confirmed".to_owned(),
                updated_at: None,
            },
            None,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        }
        tx.commit().await.unwrap();
        drop(lease);

        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let (arrived, mut reached) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let (answer, ()) = ADMISSION_PAUSE
            .scope((arrived, release.clone()), async {
                let admit = composition.admit("mind");
                let retire = async {
                    let _ = reached.recv().await;
                    sqlx::query(
                        "UPDATE knowledge_entries SET revoked_at = '2020-01-01T00:00:00Z' \
                         WHERE collection = ? AND entry_id = ?",
                    )
                    .bind(&collection)
                    .bind("spec.doc")
                    .execute(&mut *authority.connection.acquire().await.unwrap())
                    .await
                    .unwrap();
                    release.notify_one();
                };
                tokio::join!(admit, retire)
            })
            .await;
        match answer {
            Err(mindcore_spi::SpiError::Settlement(refusal)) => {
                assert_eq!(refusal.code, SpokeRejectCode::RevisionConflict)
            }
            Ok(_) => panic!("a retirement between the decision and the snapshot must refuse"),
            Err(other) => panic!("{other:?}"),
        }
    }

    #[tokio::test]
    async fn missing_tenant_refuses_composition() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = match TenantAuthorities::open(temp.path().join("root")).await {
            SpokeResult::Ok(value) => Arc::new(value),
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let repos = Arc::new(TenantRepos::new(authorities));
        let principal = serde_json::from_value(serde_json::json!({
            "principal_id": "test",
            "extensions": {}
        }))
        .unwrap();
        assert!(matches!(
            FrameComposition::for_authenticated_principal(principal, &repos).await,
            SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                details: None,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn tenant_composition_isolates_documents_and_retrieval() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let acme =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let other =
            match FrameComposition::for_authenticated_principal(principal("other"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let document = DocumentRef {
            collection: "mind".into(),
            entry_id: "entry".into(),
        };
        let attempt = acme.documents.begin_attempt().await.unwrap();
        let staged = acme
            .documents
            .stage(StageRequest {
                document: &document,
                path: "docs/entry.md",
                bytes: b"alpha",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .unwrap();
        acme.documents.publish(&attempt, &staged).await.unwrap();
        assert!(acme.documents.head(&document).await.unwrap().is_some());
        assert!(other.documents.head(&document).await.unwrap().is_none());

        let db = match repos.authorities().for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let digest = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let rows = ProjectionRows {
            document: DocumentRow {
                collection: "mind".into(),
                entry_id: "entry".into(),
                path: "docs/entry.md".into(),
                version: staged.version,
                commit: staged.commit.0,
                compiler: "test".into(),
                span_digest: digest.into(),
            },
            sections: vec![SectionRow {
                section_id: "section".into(),
                kind: "note".into(),
                byte_start: 0,
                byte_end: 5,
                title: "section".into(),
                span_digest: digest.into(),
                fingerprint: digest.into(),
            }],
            document_index: Some(DocumentIndexRow {
                title: "entry".into(),
                summary: String::new(),
                tokens: "{}".into(),
                kind: None,
                tags: Vec::new(),
                byte_size: 0,
            }),
            section_index: vec![SectionIndexRow {
                section_id: "section".into(),
                text: "alpha".into(),
                tokens: r#"{"alpha":[0]}"#.into(),
            }],
            vectors: vec![],
        };
        assert!(matches!(
            replace_document(&db.connection, None, &rows).await,
            SpokeResult::Ok(true)
        ));
        let mut visible = VisibleSet::new();
        visible.admit("entry", "section");
        let input = RetrievalInput {
            text: "alpha".into(),
            query: None,
            k: 5,
            per_document_cap: 5,
            visible,
        };
        assert!(
            matches!(acme.retrieval.search("mind", &input).await, SpokeResult::Ok(response) if response.candidates.len() == 1)
        );
        assert!(
            matches!(other.retrieval.search("mind", &input).await, SpokeResult::Ok(response) if response.candidates.is_empty())
        );
    }

    #[tokio::test]
    async fn production_admission_uses_live_grants_and_ensured_projection() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let connection = &composition.authority.connection;
        let mut lease = connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        let mind = match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: None,
                display_name: None,
                owner: mindcore_base::boundary::CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        tx.commit().await.unwrap();
        drop(lease);
        let other_tenant =
            match FrameComposition::for_authenticated_principal(principal("other"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        assert!(matches!(
            other_tenant.admit_frame_content(mind.id.as_str()).await,
            SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                ..
            })
        ));
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&mind.id);
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: "spec.rules".into(),
        };
        let attempt = composition.documents.begin_attempt().await.unwrap();
        let staged = composition.documents.stage(StageRequest {
            document: &document,
            path: "docs/spec.rules",
            bytes: b"---\ncanonical_path: docs/spec.rules\nsummary: Rules\n---\n\n# Rules\n\n## Keep {#keep kind=rule}\n\nKeep this.\n\n## Note {#note kind=note}\n\nVisible.\n",
            expected_base: None,
            attempt: &attempt,
        }).await.unwrap();
        composition
            .documents
            .publish(&attempt, &staged)
            .await
            .unwrap();
        let store = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        project_and_refresh(connection, store.as_ref(), &collection).await;
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(&mind.carrier_entry_id)
        .fetch_one(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        let mut fact: serde_json::Value = serde_json::from_str(&template).unwrap();
        fact["entry_id"] = serde_json::json!("spec.rules");
        fact["entry_type"] = serde_json::json!("rule");
        let mut hidden = fact.clone();
        hidden["entry_id"] = serde_json::json!("private");
        hidden["disclosure"] = serde_json::json!("owner-private");
        hidden["owner"] = serde_json::json!("other");
        for (id, payload) in [("spec.rules", fact), ("private", hidden)] {
            sqlx::query("INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) VALUES (?, ?, 1, ?, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')")
                .bind(&collection).bind(id).bind(payload.to_string()).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        }
        for (id, successor, revoked) in [
            ("old", Some("spec.rules"), None),
            ("revoked", None, Some("2020-01-01T00:00:00Z")),
            ("cycle-a", None, None),
            ("cycle-b", None, None),
        ] {
            sqlx::query("INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at, superseded_by, revoked_at) VALUES (?, ?, 1, json_set(?, '$.entry_id', ?, '$.entry_type', 'rule'), '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', ?, ?)")
                .bind(&collection).bind(id).bind(&template).bind(id).bind(successor).bind(revoked).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        }
        sqlx::query("UPDATE knowledge_entries SET superseded_by = CASE entry_id WHEN 'cycle-a' THEN 'cycle-b' ELSE 'cycle-a' END WHERE collection = ? AND entry_id IN ('cycle-a', 'cycle-b')")
            .bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        sqlx::query("UPDATE knowledge_entries SET superseded_by = 'private' WHERE collection = ? AND entry_id = 'spec.rules'")
            .bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        sqlx::query("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 513) \
            INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
            SELECT ?, 'soft-' || i, 1, json_set(?, '$.entry_id', 'soft-' || i, '$.entry_type', 'note'), '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z' FROM n")
            .bind(&collection).bind(&template).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert!(decision.visible.contains("spec.rules", "note"));
        assert!(!decision.visible.contains("spec.rules", "keep"));
        assert!(decision.admission.fact_admitted(&collection, "spec.rules"));
        assert!(!decision.admission.fact_admitted(&collection, "private"));
        assert!(!decision.admission.fact_admitted(&collection, "old"));
        assert!(!decision.admission.fact_admitted(&collection, "revoked"));
        assert!(decision
            .unanchored_facts
            .contains(&"spec.rules".to_string()));
        assert_eq!(decision.fact_conflicts, ["cycle-a", "cycle-b"]);
        assert!(decision.suppressed_facts.contains(&"cycle-a".to_string()));
        assert!(decision.suppressed_facts.contains(&"cycle-b".to_string()));
        assert!(
            decision.suppressed_facts.contains(&"revoked".to_string()),
            "revoked-only fact must appear in suppressed_facts"
        );
        assert_eq!(
            decision.suppressed_fact_reasons.get("revoked"),
            Some(&mindcore_spi::frame::SuppressionReason::Revoked),
            "revoked-only fact must report SuppressionReason::Revoked"
        );
        assert_eq!(
            decision.suppressed_fact_reasons.get("old"),
            Some(&mindcore_spi::frame::SuppressionReason::Superseded),
            "superseded fact must report SuppressionReason::Superseded"
        );
        assert!(
            !decision.fact_conflicts.contains(&"revoked".to_string()),
            "standalone revoked fact must not be treated as a conflict"
        );
        assert!(!decision
            .suppressed_facts
            .contains(&"spec.rules".to_string()));
        let admitted = mindcore_spi::frame::FrameSession::admit(&composition, mind.id.as_str())
            .await
            .expect("admit frame with revoked-only fact");
        assert!(
            admitted
                .content()
                .suppressed
                .contains(&"revoked".to_string()),
            "revoked-only fact must surface in FrameContent.suppressed"
        );
        assert_eq!(
            admitted.content().suppressed_reasons.get("revoked"),
            Some(&mindcore_spi::frame::SuppressionReason::Revoked),
            "revoked-only fact must surface Revoked in FrameContent.suppressed_reasons"
        );
        assert_eq!(
            admitted.content().suppressed_reasons.get("old"),
            Some(&mindcore_spi::frame::SuppressionReason::Superseded),
            "superseded fact must surface Superseded in FrameContent.suppressed_reasons"
        );
        let fence = composition.rule_version_fence();
        let loaded = composition
            .read_rules(
                composition.documents(),
                &collection,
                &decision.admission,
                &fence,
            )
            .await;
        assert!(
            matches!(loaded, SpokeResult::Ok(rules) if rules.rules.iter().any(|rule| rule.section_id == "keep") && rules.facts.iter().any(|fact| fact.entry_id == "spec.rules"))
        );
        let original: String = sqlx::query_scalar("SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.rules'")
            .bind(&collection).fetch_one(&mut *connection.acquire().await.unwrap()).await.unwrap();
        sqlx::query("UPDATE knowledge_entries SET revision = revision + 1, payload = json_set(payload, '$.disclosure', 'owner-private', '$.owner', 'other') WHERE collection = ? AND entry_id = 'spec.rules'")
            .bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        assert!(matches!(
            composition
                .read_rules(
                    composition.documents(),
                    &collection,
                    &decision.admission,
                    &fence
                )
                .await,
            SpokeResult::Reject(_)
        ));
        sqlx::query("UPDATE knowledge_entries SET revision = revision + 1, payload = ? WHERE collection = ? AND entry_id = 'spec.rules'")
            .bind(original).bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'keep', 'outside', 'other', 'hidden', 'section')")
            .bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.rules".into(), "keep".into())],
            Suppression::Applicable
        );
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'keep', 'outside-same', ?, 'missing', 'section')")
            .bind(&collection).bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.rules".into(), "keep".into())],
            Suppression::Applicable
        );
        sqlx::query("DELETE FROM supersedes_index WHERE binding_id = 'outside-same'")
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        sqlx::query("DELETE FROM supersedes_index WHERE binding_id = 'outside'")
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'keep', 'binding-a', ?, 'spec.rules', 'note')")
            .bind(&collection).bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.suppressed,
            [(collection.clone(), "spec.rules".into(), "keep".into())]
        );
        let loaded = composition
            .read_rules(
                composition.documents(),
                &collection,
                &decision.admission,
                &fence,
            )
            .await;
        assert!(
            matches!(loaded, SpokeResult::Ok(rules) if rules.rules.is_empty() && rules.facts.len() == 1)
        );
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'keep', 'binding-c', ?, 'spec.rules', 'keep')")
            .bind(&collection).bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.rules".into(), "keep".into())],
            Suppression::Conflict
        );
        assert!(!decision.visible.contains("spec.rules", "note"));
        sqlx::query("DELETE FROM supersedes_index WHERE binding_id = 'binding-c'")
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'note', 'binding-b', ?, 'spec.rules', 'keep')")
            .bind(&collection).bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let loaded = composition
            .read_rules(
                composition.documents(),
                &collection,
                &decision.admission,
                &fence,
            )
            .await;
        assert!(
            matches!(loaded, SpokeResult::Ok(rules) if rules.conflicts.len() == 1 && rules.facts.len() == 1)
        );
        sqlx::query("DELETE FROM supersedes_index WHERE source_collection = ?")
            .bind(&collection)
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        let mut decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let attempt = composition.documents.begin_attempt().await.unwrap();
        let updated = composition.documents.stage(StageRequest {
            document: &document,
            path: "docs/spec.rules",
            bytes: b"---\ncanonical_path: docs/spec.rules\nsummary: Rules\n---\n\n# Rules\n\n## Keep {#keep kind=rule}\n\nChanged.\n\n## Note {#note kind=note}\n\nNote.\n",
            expected_base: Some(staged.version),
            attempt: &attempt,
        }).await.unwrap();
        composition
            .documents
            .publish(&attempt, &updated)
            .await
            .unwrap();
        // The head moved without re-projection: read_rules must refuse the stale rows.
        assert!(matches!(
            composition
                .read_rules(
                    composition.documents(),
                    &collection,
                    &decision.admission,
                    &fence
                )
                .await,
            SpokeResult::Reject(_)
        ));
        decision
            .admission
            .sections
            .values_mut()
            .for_each(|decision| *decision = Suppression::Suppressed);
        assert!(
            matches!(composition.read_rules(composition.documents(), &collection, &decision.admission, &fence).await, SpokeResult::Ok(rules) if rules.rules.is_empty() && rules.facts.len() == 1)
        );
        let other_document = DocumentRef {
            collection: collection.clone(),
            entry_id: "spec.other".into(),
        };
        let attempt = composition.documents.begin_attempt().await.unwrap();
        let other = composition.documents.stage(StageRequest {
            document: &other_document,
            path: "docs/spec.rules",
            bytes: b"---\ncanonical_path: docs/spec.rules\nsummary: Rules\n---\n\n# Rules\n\n## Keep {#keep kind=rule}\n\nDifferent.\n",
            expected_base: None,
            attempt: &attempt,
        }).await.unwrap();
        composition
            .documents
            .publish(&attempt, &other)
            .await
            .unwrap();
        project_and_refresh(connection, store.as_ref(), &collection).await;
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.rules".into(), "keep".into())],
            Suppression::Conflict
        );
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.other".into(), "keep".into())],
            Suppression::Conflict
        );
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'keep', 'same-key', ?, 'spec.other', 'keep')")
            .bind(&collection).bind(&collection).execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let replacement = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            replacement.admission.sections
                [&(collection.clone(), "spec.rules".into(), "keep".into())],
            Suppression::Suppressed
        );
        assert_eq!(
            replacement.admission.sections
                [&(collection.clone(), "spec.other".into(), "keep".into())],
            Suppression::Applicable
        );
        sqlx::query("DELETE FROM supersedes_index WHERE binding_id = 'same-key'")
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        sqlx::query("INSERT INTO supersedes_index VALUES (?, 'spec.rules', 'keep', 'cycle-a', ?, 'spec.rules', 'note'), (?, 'spec.rules', 'note', 'cycle-b', ?, 'spec.rules', 'keep')")
            .bind(&collection).bind(&collection).bind(&collection).bind(&collection)
            .execute(&mut *connection.acquire().await.unwrap()).await.unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.rules".into(), "keep".into())],
            Suppression::Conflict
        );
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.rules".into(), "note".into())],
            Suppression::Conflict
        );
        assert_eq!(
            decision.admission.sections[&(collection.clone(), "spec.other".into(), "keep".into())],
            Suppression::Applicable
        );
        sqlx::query("DELETE FROM supersedes_index WHERE binding_id IN ('cycle-a', 'cycle-b')")
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        let lineage_document = DocumentRef {
            collection: collection.clone(),
            entry_id: "lineage.rules".into(),
        };
        let attempt = composition.documents.begin_attempt().await.unwrap();
        let candidate = composition.documents.stage(StageRequest {
            document: &lineage_document,
            path: "docs/lineage.rules",
            bytes: b"---\ncanonical_path: docs/lineage.rules\nsummary: Lineage\n---\n\n# Rules\n\n## Old {#old kind=rule}\n\nOld.\n\n## New {#new kind=note}\n\nNew.\n",
            expected_base: None,
            attempt: &attempt,
        }).await.unwrap();
        let record = mindcore_spi::knowledge::LineageRecord {
            operation_id: "frame-lineage".into(),
            bindings: vec![mindcore_spi::knowledge::LineageBinding {
                document: lineage_document,
                from_section: "old".into(),
                to_section: "new".into(),
                kind: mindcore_spi::knowledge::LineageKind::Supersedes,
                target: None,
            }],
        };
        composition
            .documents
            .publish_batch(
                "frame-lineage",
                &attempt,
                &[candidate],
                Some(&record),
                false,
            )
            .await
            .unwrap();
        let writable = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        writable.settle_pending().unwrap();
        project_and_refresh(connection, writable.as_ref(), &collection).await;
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.admission.sections
                [&(collection.clone(), "lineage.rules".into(), "old".into())],
            Suppression::Suppressed
        );
        sqlx::query(
            "UPDATE memory_grants SET capabilities_json = '[\"recall\"]' WHERE space_id = ?",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        assert!(matches!(
            composition.admit_frame_content(mind.id.as_str()).await,
            SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                ..
            })
        ));
        sqlx::query(
            "UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' WHERE space_id = ?",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        assert!(matches!(
            composition.admit_frame_content(mind.id.as_str()).await,
            SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                ..
            })
        ));
    }

    /// A source-resolution error is a storage failure when the provider failed or the host's worker
    /// did not finish: an absent or undisclosed source, an uncovered caller and a stale view all
    /// stay the fail-closed anchor refusal, which is the same distinction the live admission check
    /// makes. A failed worker is never evidence about a source.
    #[test]
    fn only_a_provider_or_host_failure_is_a_storage_failure() {
        assert!(storage_failure(&KnowledgeError::ProviderFailed(
            "knowledge storage is unavailable".into()
        )));
        assert!(storage_failure(&KnowledgeError::HostBlockingFailed {
            message: "the host blocking service failed to finish a job".into(),
            details: serde_json::Map::new(),
        }));
        assert!(!storage_failure(&KnowledgeError::NotFound(
            "spec.doc".into()
        )));
        assert!(!storage_failure(&KnowledgeError::CapabilityUnavailable(
            "knowledge_read"
        )));
        assert!(!storage_failure(&KnowledgeError::ViewStale));
    }

    /// A Fact the admission never resolved is a cache miss, not a default allow: the synchronous
    /// verifier refuses it, and a Fact from another collection refuses even when cached.
    #[test]
    fn a_fact_outside_the_resolved_cache_refuses() {
        let verifier = AdmittedFactVerifier::new("mind:spc_wren".into());
        let fact = mindcore_spi::frame::RuleFact {
            collection: "mind:spc_wren".into(),
            entry_id: "spec.fact".into(),
            source_anchor: None,
            payload: serde_json::json!({ "entry_type": "rule" }),
        };
        assert!(
            !verifier.verify(&fact).unwrap(),
            "an unresolved Fact refuses"
        );
        verifier.record("spec.fact", true);
        assert!(verifier.verify(&fact).unwrap());
        let mut foreign = fact.clone();
        foreign.collection = "mind:spc_ash".into();
        assert!(
            !verifier.verify(&foreign).unwrap(),
            "another collection's Fact never answers true"
        );
    }

    #[tokio::test]
    async fn host_selection_revalidation_enforces_liveness_revision_and_grant() {
        use mindcore_spi::frame::FrameSession;
        use mindcore_spi::routing::HostSelection;

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let connection = &composition.authority.connection;
        let mut lease = connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        let mind = match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: None,
                display_name: None,
                owner: mindcore_base::boundary::CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        tx.commit().await.unwrap();
        drop(lease);

        let collection = mindcore_sqlite::minds::knowledge_collection_of(&mind.id);
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(&mind.carrier_entry_id)
        .fetch_one(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, 'host.fact', 2, json_set(?, '$.entry_id', 'host.fact', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        let snapshot = FrameSession::admit(&composition, mind.id.as_str())
            .await
            .expect("admit snapshot");
        assert!(snapshot.revalidate_host_selections(&[]).await.is_ok());

        let fact_sel = HostSelection {
            prefix: "H".into(),
            record_id: "host.fact".into(),
            revision: 2,
            anchor: serde_json::json!({ "collection": collection }),
            summary: "live fact".into(),
            subitems: Vec::new(),
        };
        assert!(snapshot
            .revalidate_host_selections(std::slice::from_ref(&fact_sel))
            .await
            .is_ok());

        // Bumping revision refuses release.
        let mut stale = fact_sel.clone();
        stale.revision = 1;
        assert!(matches!(
            snapshot.revalidate_host_selections(&[stale]).await,
            Err(mindcore_spi::SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::RevisionConflict,
                ..
            }))
        ));

        // Revoking the knowledge entry refuses release.
        sqlx::query(
            "UPDATE knowledge_entries SET revoked_at = '2026-01-01T00:00:00Z' \
             WHERE collection = ? AND entry_id = 'host.fact'",
        )
        .bind(&collection)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        assert!(matches!(
            snapshot
                .revalidate_host_selections(std::slice::from_ref(&fact_sel))
                .await,
            Err(mindcore_spi::SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::RevisionConflict,
                ..
            }))
        ));

        // Memory record: live -> ok, revision mismatch -> refused, tombstoned -> refused.
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, scope_context_id, \
              provenance_json, revision, created_at, updated_at) \
             VALUES ('mem_host', ?, 'subj', 'note', '{\"text\":\"hi\"}', 'shared', NULL, \
                     '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"test\",\"captured_at\":\"2026-01-01T00:00:00Z\"}', \
                     3, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        let mem_sel = HostSelection {
            prefix: "H".into(),
            record_id: "mem_host".into(),
            revision: 3,
            anchor: serde_json::json!({ "kind": "memory_record", "id": "mem_host" }),
            summary: "live memory".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(std::slice::from_ref(&mem_sel))
            .await
            .expect("live memory record must pass revalidation");

        let mut mem_stale = mem_sel.clone();
        mem_stale.revision = 2;
        assert!(matches!(
            snapshot.revalidate_host_selections(&[mem_stale]).await,
            Err(mindcore_spi::SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::RevisionConflict,
                ..
            }))
        ));

        sqlx::query(
            "UPDATE memory_records SET tombstone_json = '{\"reason\":\"retired\",\"tombstoned_at\":\"2026-01-02T00:00:00Z\"}' \
             WHERE space_id = ? AND record_id = 'mem_host'",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        assert!(matches!(
            snapshot.revalidate_host_selections(&[mem_sel]).await,
            Err(mindcore_spi::SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::RevisionConflict,
                ..
            }))
        ));
    }

    #[tokio::test]
    async fn host_selection_revalidation_routes_strictly_and_checks_knowledge_grant() {
        use mindcore_spi::frame::FrameSession;
        use mindcore_spi::routing::HostSelection;

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let connection = &composition.authority.connection;
        let mut lease = connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        let mind = match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: None,
                display_name: None,
                owner: mindcore_base::boundary::CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        tx.commit().await.unwrap();
        drop(lease);

        let collection = mindcore_sqlite::minds::knowledge_collection_of(&mind.id);
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(&mind.carrier_entry_id)
        .fetch_one(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        // Collision A: live memory_record and revoked knowledge_entry share id/revision.
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, scope_context_id, \
              provenance_json, revision, created_at, updated_at) \
             VALUES ('collide_a', ?, 'subj', 'note', '{\"text\":\"mem\"}', 'shared', NULL, \
                     '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"test\",\"captured_at\":\"2026-01-01T00:00:00Z\"}', \
                     5, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at, revoked_at) \
             VALUES (?, 'collide_a', 5, json_set(?, '$.entry_id', 'collide_a', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        // Collision B (reverse): tombstoned memory_record and live knowledge_entry share id/revision.
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, scope_context_id, \
              provenance_json, tombstone_json, revision, created_at, updated_at) \
             VALUES ('collide_b', ?, 'subj', 'note', '{\"text\":\"old\"}', 'shared', NULL, \
                     '{\"source_context_ids\":[],\"anchors\":[],\"captured_by\":\"test\",\"captured_at\":\"2026-01-01T00:00:00Z\"}', \
                     '{\"reason\":\"retired\",\"tombstoned_at\":\"2026-01-02T00:00:00Z\"}', \
                     4, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, 'collide_b', 4, json_set(?, '$.entry_id', 'collide_b', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        // Shared collection entry for live shared_collection_access verification.
        let shared_col = "shared:l1-qc";
        sqlx::query("INSERT INTO shared_collection_access (collection, space_id) VALUES (?, ?)")
            .bind(shared_col)
            .bind(mind.id.as_str())
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, 'shared.fact', 1, json_set(?, '$.entry_id', 'shared.fact', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(shared_col)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        let snapshot = FrameSession::admit(&composition, mind.id.as_str())
            .await
            .expect("admit snapshot");

        let assert_refused = |res: Result<(), mindcore_spi::SpiError>, label: &str| {
            assert!(
                matches!(
                    res,
                    Err(mindcore_spi::SpiError::Settlement(SpokeReject {
                        code: SpokeRejectCode::RevisionConflict,
                        ..
                    }))
                ),
                "{label} must be refused with RevisionConflict, got {res:?}"
            );
        };

        // Collision A: knowledge selection sees revoked knowledge_entry (not live memory_record).
        let collide_a_knowledge = HostSelection {
            prefix: "H".into(),
            record_id: "collide_a".into(),
            revision: 5,
            anchor: serde_json::json!({ "collection": collection }),
            summary: "revoked knowledge".into(),
            subitems: Vec::new(),
        };
        assert_refused(
            snapshot
                .revalidate_host_selections(std::slice::from_ref(&collide_a_knowledge))
                .await,
            "collision A knowledge selection",
        );
        let collide_a_memory = HostSelection {
            prefix: "H".into(),
            record_id: "collide_a".into(),
            revision: 5,
            anchor: serde_json::json!({ "kind": "memory_record", "id": "collide_a" }),
            summary: "live memory".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(&[collide_a_memory])
            .await
            .expect("collision A memory selection must pass");

        // Collision B: knowledge selection passes; memory selection sees tombstoned memory_record.
        let collide_b_knowledge = HostSelection {
            prefix: "H".into(),
            record_id: "collide_b".into(),
            revision: 4,
            anchor: serde_json::json!({ "collection": collection }),
            summary: "live knowledge".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(std::slice::from_ref(&collide_b_knowledge))
            .await
            .expect("collision B knowledge selection must pass");
        let collide_b_memory = HostSelection {
            prefix: "H".into(),
            record_id: "collide_b".into(),
            revision: 4,
            anchor: serde_json::json!({ "kind": "memory_record", "id": "collide_b" }),
            summary: "tombstoned memory".into(),
            subitems: Vec::new(),
        };
        assert_refused(
            snapshot
                .revalidate_host_selections(&[collide_b_memory])
                .await,
            "collision B memory selection",
        );

        // Malformed, missing, ambiguous, and cross-space anchors must fail closed.
        for (label, anchor) in [
            (
                "non-string collection",
                serde_json::json!({ "collection": 42 }),
            ),
            ("empty collection", serde_json::json!({ "collection": "" })),
            (
                "non-string document_ref collection",
                serde_json::json!({ "extensions": { "mindcore": { "document_ref": { "collection": 7 } } } }),
            ),
            (
                "mismatched space_id on knowledge",
                serde_json::json!({ "collection": collection, "space_id": "spc_other" }),
            ),
            (
                "mismatched space_id on memory",
                serde_json::json!({ "kind": "memory_record", "space_id": "spc_other" }),
            ),
            (
                "conflicting kind and collection",
                serde_json::json!({ "kind": "memory_record", "collection": collection }),
            ),
            (
                "mismatched top and extension collection",
                serde_json::json!({
                    "collection": collection,
                    "extensions": { "mindcore": { "document_ref": { "collection": shared_col } } }
                }),
            ),
            ("empty object anchor", serde_json::json!({})),
            (
                "short array anchor",
                serde_json::json!([collection, "collide_b"]),
            ),
            (
                "long array anchor",
                serde_json::json!([collection, "collide_b", "s", "extra"]),
            ),
            (
                "array anchor with blank element",
                serde_json::json!([collection, "collide_b", "   "]),
            ),
            (
                "array anchor with non-string element",
                serde_json::json!([collection, "collide_b", 7]),
            ),
            (
                "mismatched array anchor",
                serde_json::json!([collection, "other_entry", "s"]),
            ),
            (
                "non-string entry_id",
                serde_json::json!({ "collection": collection, "entry_id": 42 }),
            ),
            (
                "blank entry_id",
                serde_json::json!({ "collection": collection, "entry_id": " " }),
            ),
            (
                "blank section_id",
                serde_json::json!({ "collection": collection, "entry_id": "collide_b", "section_id": "" }),
            ),
            (
                "conflicting top and extension entry_id",
                serde_json::json!({
                    "collection": collection,
                    "entry_id": "collide_b",
                    "extensions": { "mindcore": { "document_ref": { "entry_id": "other_entry" } } }
                }),
            ),
        ] {
            let bad = HostSelection {
                prefix: "H".into(),
                record_id: "collide_b".into(),
                revision: 4,
                anchor,
                summary: label.into(),
                subitems: Vec::new(),
            };
            assert_refused(snapshot.revalidate_host_selections(&[bad]).await, label);
        }

        // Shared collection selection passes while admitted, fails once revoked.
        let shared_sel = HostSelection {
            prefix: "H".into(),
            record_id: "shared.fact".into(),
            revision: 1,
            anchor: serde_json::json!({
                "extensions": { "mindcore": { "document_ref": { "collection": shared_col } } }
            }),
            summary: "shared fact".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(std::slice::from_ref(&shared_sel))
            .await
            .expect("admitted shared collection selection must pass");
        sqlx::query("DELETE FROM shared_collection_access WHERE collection = ? AND space_id = ?")
            .bind(shared_col)
            .bind(mind.id.as_str())
            .execute(&mut *connection.acquire().await.unwrap())
            .await
            .unwrap();
        assert_refused(
            snapshot.revalidate_host_selections(&[shared_sel]).await,
            "revoked shared collection access",
        );

        // Revoking knowledge_read (while keeping records_read/recall live) refuses knowledge selection.
        sqlx::query(
            "UPDATE memory_grants SET capabilities_json = '[\"records_read\",\"recall\"]' WHERE space_id = ?",
        )
        .bind(mind.id.as_str())
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        assert_refused(
            snapshot
                .revalidate_host_selections(&[collide_b_knowledge])
                .await,
            "revoked knowledge_read grant",
        );
    }

    #[tokio::test]
    async fn host_selection_revalidation_accepts_route_knowledge_identities_and_rejects_conflicts()
    {
        use mindcore_spi::frame::FrameSession;
        use mindcore_spi::routing::HostSelection;

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let connection = &composition.authority.connection;
        let mut lease = connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        let mind = match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: None,
                display_name: None,
                owner: mindcore_base::boundary::CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        tx.commit().await.unwrap();
        drop(lease);

        let collection = mindcore_sqlite::minds::knowledge_collection_of(&mind.id);
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(&mind.carrier_entry_id)
        .fetch_one(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, 'doc.route', 2, json_set(?, '$.entry_id', 'doc.route', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        let snapshot = FrameSession::admit(&composition, mind.id.as_str())
            .await
            .expect("admit snapshot");

        let triple_id = serde_json::json!([collection, "doc.route", "sec_1"]).to_string();

        // Exact shapes emitted by `mindcore_spi::routing::route::ranked_records`:
        // 1. Anchored object form with `collection`, `entry_id`, `section_id`, `source_id`, `quote_span`, `version`.
        let anchored_obj = HostSelection {
            prefix: "R".into(),
            record_id: triple_id.clone(),
            revision: 2,
            anchor: serde_json::json!({
                "collection": collection,
                "entry_id": "doc.route",
                "section_id": "sec_1",
                "source_id": "src_1",
                "quote_span": { "start": 0, "end": 5 },
                "version": 2,
            }),
            summary: "an admitted knowledge section".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(std::slice::from_ref(&anchored_obj))
            .await
            .expect("anchored object knowledge selection from ranked_records must pass");

        // Anchored object form with plain `record_id = entry_id`.
        let mut anchored_plain = anchored_obj.clone();
        anchored_plain.record_id = "doc.route".into();
        snapshot
            .revalidate_host_selections(&[anchored_plain])
            .await
            .expect("anchored object with plain entry_id record_id must pass");

        // Object anchor without `entry_id` with canonical triple matching `collection`.
        let col_only_triple = HostSelection {
            prefix: "H".into(),
            record_id: triple_id.clone(),
            revision: 2,
            anchor: serde_json::json!({ "collection": collection }),
            summary: "col-only triple".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(&[col_only_triple])
            .await
            .expect("collection-only object anchor with matching canonical triple must pass");

        // 2. Unanchored 3-element array form `[collection, entry_id, section_id]`.
        let unanchored_arr = HostSelection {
            prefix: "R".into(),
            record_id: triple_id.clone(),
            revision: 2,
            anchor: serde_json::json!([collection, "doc.route", "sec_1"]),
            summary: "an admitted knowledge section".into(),
            subitems: Vec::new(),
        };
        snapshot
            .revalidate_host_selections(std::slice::from_ref(&unanchored_arr))
            .await
            .expect("unanchored array knowledge selection from ranked_records must pass");

        // Unanchored array form with plain `record_id = entry_id`.
        let mut unanchored_plain = unanchored_arr.clone();
        unanchored_plain.record_id = "doc.route".into();
        snapshot
            .revalidate_host_selections(&[unanchored_plain])
            .await
            .expect("unanchored array with plain entry_id record_id must pass");

        // Fail-closed conflicts between `record_id` and `anchor`.
        let assert_refused = |res: Result<(), mindcore_spi::SpiError>, label: &str| {
            assert!(
                matches!(
                    res,
                    Err(mindcore_spi::SpiError::Settlement(SpokeReject {
                        code: SpokeRejectCode::RevisionConflict,
                        ..
                    }))
                ),
                "{label} must be refused with RevisionConflict, got {res:?}"
            );
        };
        for (label, record_id, anchor) in [
            (
                "object entry_id vs conflicting plain record_id",
                "other.entry".to_string(),
                anchored_obj.anchor.clone(),
            ),
            (
                "object entry_id vs conflicting triple entry_id",
                serde_json::json!([collection, "other.entry", "sec_1"]).to_string(),
                anchored_obj.anchor.clone(),
            ),
            (
                "object entry_id vs conflicting triple section_id",
                serde_json::json!([collection, "doc.route", "sec_other"]).to_string(),
                anchored_obj.anchor.clone(),
            ),
            (
                "object entry_id vs conflicting triple collection",
                serde_json::json!(["other_col", "doc.route", "sec_1"]).to_string(),
                anchored_obj.anchor.clone(),
            ),
            (
                "object entry_id without section_id vs triple record_id",
                triple_id.clone(),
                serde_json::json!({ "collection": collection, "entry_id": "doc.route" }),
            ),
            (
                "object without entry_id vs triple with wrong collection",
                serde_json::json!(["other_col", "doc.route", "sec_1"]).to_string(),
                serde_json::json!({ "collection": collection }),
            ),
            (
                "object without entry_id vs triple with conflicting section_id",
                serde_json::json!([collection, "doc.route", "sec_2"]).to_string(),
                serde_json::json!({ "collection": collection, "section_id": "sec_1" }),
            ),
            (
                "object without entry_id vs malformed JSON array record_id",
                "[not-json".to_string(),
                serde_json::json!({ "collection": collection }),
            ),
            (
                "object without entry_id vs non-canonical padded triple",
                format!(r#"["{collection}", "doc.route", "sec_1"]"#),
                serde_json::json!({ "collection": collection }),
            ),
            (
                "array anchor vs conflicting triple section_id",
                serde_json::json!([collection, "doc.route", "sec_other"]).to_string(),
                serde_json::json!([collection, "doc.route", "sec_1"]),
            ),
            (
                "array anchor vs conflicting triple collection",
                serde_json::json!(["other_col", "doc.route", "sec_1"]).to_string(),
                serde_json::json!([collection, "doc.route", "sec_1"]),
            ),
            (
                "array anchor vs conflicting plain record_id",
                "other.entry".to_string(),
                serde_json::json!([collection, "doc.route", "sec_1"]),
            ),
            (
                "array anchor vs empty record_id",
                "   ".to_string(),
                serde_json::json!([collection, "doc.route", "sec_1"]),
            ),
        ] {
            let bad = HostSelection {
                prefix: "R".into(),
                record_id,
                revision: 2,
                anchor,
                summary: label.into(),
                subitems: Vec::new(),
            };
            assert_refused(snapshot.revalidate_host_selections(&[bad]).await, label);
        }

        // Revoking the row refuses both anchored object and unanchored array selections.
        sqlx::query(
            "UPDATE knowledge_entries SET revoked_at = '2026-01-01T00:00:00Z' \
             WHERE collection = ? AND entry_id = 'doc.route'",
        )
        .bind(&collection)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        assert_refused(
            snapshot.revalidate_host_selections(&[anchored_obj]).await,
            "revoked anchored object",
        );
        assert_refused(
            snapshot.revalidate_host_selections(&[unanchored_arr]).await,
            "revoked unanchored array",
        );
    }

    #[tokio::test]
    async fn revoked_fact_in_conflict_chain_is_suppressed_once() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let connection = &composition.authority.connection;
        let mut lease = connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        let mind = match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: None,
                display_name: None,
                owner: mindcore_base::boundary::CallerId::new("test"),
            },
        )
        .await
        {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        tx.commit().await.unwrap();
        drop(lease);

        let collection = mindcore_sqlite::minds::knowledge_collection_of(&mind.id);
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(&mind.carrier_entry_id)
        .fetch_one(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        // Insert a revoked successor (`revoked-head`) referenced by `pred`:
        // `revoked-head` has `has_visible_successor == false` and enters `fact_conflicts`
        // via `successors.contains("revoked-head")`, so F-04 ensures it still appears in
        // `suppressed_facts` exactly once.
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at, superseded_by, revoked_at) \
             VALUES (?, 'revoked-head', 1, json_set(?, '$.entry_id', 'revoked-head', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', NULL, '2026-01-01T00:00:00Z')",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at, superseded_by, revoked_at) \
             VALUES (?, 'pred', 1, json_set(?, '$.entry_id', 'pred', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', 'revoked-head', NULL)",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();

        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert!(
            decision
                .fact_conflicts
                .contains(&"revoked-head".to_string()),
            "revoked fact referenced as successor enters fact_conflicts"
        );
        assert_eq!(
            decision
                .suppressed_facts
                .iter()
                .filter(|id| id.as_str() == "revoked-head")
                .count(),
            1,
            "revoked conflicting fact must appear in suppressed_facts exactly once"
        );
        assert_eq!(
            decision.suppressed_fact_reasons.get("revoked-head"),
            Some(&mindcore_spi::frame::SuppressionReason::Revoked)
        );
        assert_eq!(
            decision.suppressed_fact_reasons.get("pred"),
            Some(&mindcore_spi::frame::SuppressionReason::Superseded)
        );

        // A fact with both a visible successor and `revoked_at` reports `SupersededAndRevoked`.
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at, superseded_by, revoked_at) \
             VALUES (?, 'live-successor', 1, json_set(?, '$.entry_id', 'live-successor', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', NULL, NULL)",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, updated_at, superseded_by, revoked_at) \
             VALUES (?, 'both', 1, json_set(?, '$.entry_id', 'both', '$.entry_type', 'rule'), \
             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', 'live-successor', '2026-01-01T00:00:00Z')",
        )
        .bind(&collection)
        .bind(&template)
        .execute(&mut *connection.acquire().await.unwrap())
        .await
        .unwrap();
        let decision = match composition.admit_frame_content(mind.id.as_str()).await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(
            decision.suppressed_fact_reasons.get("both"),
            Some(&mindcore_spi::frame::SuppressionReason::SupersededAndRevoked)
        );
    }

    #[tokio::test]
    async fn half_promoted_authority_uses_read_only_without_poisoning_cache() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let db = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert_eq!(db.access_mode(), mindcore_sqlite::AccessMode::ReadWrite);
        let repo_path = db
            .directory
            .join(crate::spoke::entry::authority::REPOSITORY);
        assert!(!repo_path.exists());

        let writer_ready = Arc::new(AtomicBool::new(false));
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities)).with_writer_ready(Arc::clone(&writer_ready)),
        );

        // Opening a frame composition on a half-promoted authority must not open or create the
        // writable Git repository.
        let composition =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        assert!(repos.cached_writable("acme").is_none());
        assert!(!repos.has_cached_read_only("acme"));
        assert!(!repo_path.exists());

        match composition.current_store().await {
            SpokeResult::Ok(FrameStore::ReadOnly(None)) => {}
            SpokeResult::Ok(FrameStore::ReadOnly(Some(_))) => {
                panic!("expected absent read-only view before knowledge.git exists")
            }
            SpokeResult::Ok(FrameStore::Writable(_)) => {
                panic!("expected read-only store while writer_ready is false")
            }
            SpokeResult::Reject(error) => panic!("{error:?}"),
        }
        assert_eq!(
            composition.documents().capabilities(),
            mindcore_spi::knowledge::StoreCapabilities {
                atomic_multi_publish: false,
            }
        );

        match composition.documents().begin_attempt().await {
            Err(KnowledgeError::HostBlockingFailed { details, .. }) => {
                assert_eq!(
                    details.get("reason").and_then(serde_json::Value::as_str),
                    Some(crate::spoke::reject::READ_ONLY_SECONDARY)
                );
            }
            other => panic!("expected READ_ONLY_SECONDARY refusal, got {other:?}"),
        }

        // Create `knowledge.git` directly via a separate `GitDocumentStore::init` so we can
        // prove `for_tenant_read_only` opens it without poisoning `read_only.views` on a
        // `ReadWrite && !writer_ready` authority.
        let _ = crate::knowledge::store::GitDocumentStore::init(&repo_path)
            .expect("init bare knowledge repo");
        assert!(repo_path.exists());
        match composition.current_store().await {
            SpokeResult::Ok(FrameStore::ReadOnly(Some(_))) => {}
            SpokeResult::Ok(FrameStore::ReadOnly(None)) => {
                panic!("expected existing knowledge.git to be visible read-only")
            }
            SpokeResult::Ok(FrameStore::Writable(_)) => {
                panic!("expected read-only store while writer_ready is false")
            }
            SpokeResult::Reject(error) => panic!("{error:?}"),
        }
        assert!(
            !repos.has_cached_read_only("acme"),
            "half-promoted ReadWrite authority must not cache read-only views"
        );
        assert!(repos.cached_writable("acme").is_none());

        // Flipping `writer_ready` to `true` immediately promotes `current_store()` and
        // `documents().capabilities()` to the writable store.
        writer_ready.store(true, Ordering::SeqCst);
        let writable = match composition.current_store().await {
            SpokeResult::Ok(FrameStore::Writable(store)) => store,
            SpokeResult::Ok(FrameStore::ReadOnly(_)) => {
                panic!("expected writable store after writer_ready becomes true")
            }
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        assert!(repos.cached_writable("acme").is_some());
        assert_eq!(
            composition.documents().capabilities(),
            writable.capabilities()
        );
    }

    struct FixedInstant(chrono::DateTime<Utc>);
    impl mindcore_spi::frame::FrameClock for FixedInstant {
        fn now(&self) -> chrono::DateTime<Utc> {
            self.0
        }
    }

    struct AcceptingMemory;
    impl mindcore_spi::frame::MemoryAnchorVerifier for AcceptingMemory {
        fn verify(
            &self,
            source_id: &str,
            span: &Value,
            body: &str,
            _revision: u64,
        ) -> Result<bool, SpiError> {
            Ok(
                source_id == "docs/frame-capture"
                    && span == &json!({"start": 0, "end": body.len()}),
            )
        }
    }

    struct AcceptingSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
    }

    #[async_trait::async_trait]
    impl mindcore_spi::frame::FrameSession for AcceptingSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }

        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            Ok(Box::new(AcceptingSnapshot {
                inner: self.inner.admit(mind_id).await?,
                verifier: AcceptingMemory,
            }))
        }
    }

    struct AcceptingSnapshot<'a> {
        inner: Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>,
        verifier: AcceptingMemory,
    }

    #[async_trait::async_trait]
    impl mindcore_spi::frame::FrameSnapshot for AcceptingSnapshot<'_> {
        fn content(&self) -> &mindcore_spi::frame::FrameContent {
            self.inner.content()
        }

        fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
            self.inner.fact_anchor_verifier()
        }

        fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
            Some(&self.verifier)
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            self.inner.read_rules().await
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            self.inner.document_heads().await
        }

        async fn search(
            &self,
            input: &mindcore_spi::RetrievalInput,
        ) -> Result<mindcore_spi::RetrievalResponse, SpiError> {
            self.inner.search(input).await
        }

        async fn recall(
            &self,
            request: &spoke_schemas::MemoryRecallRequest,
            query: Option<&mindcore_spi::VectorQuery>,
        ) -> Result<mindcore_spi::PageVectors, SpiError> {
            self.inner.recall(request, query).await
        }

        async fn cognition(&self) -> Result<Option<Value>, SpiError> {
            self.inner.cognition().await
        }

        async fn fact_knowledge(&self) -> Result<Vec<FrameItem>, SpiError> {
            self.inner.fact_knowledge().await
        }

        async fn fact_knowledge_candidates(
            &self,
            input: &mindcore_spi::RetrievalInput,
        ) -> Result<Vec<mindcore_spi::frame::FactKnowledgeCandidate>, SpiError> {
            self.inner.fact_knowledge_candidates(input).await
        }

        async fn revalidate_release(&self) -> Result<(), SpiError> {
            self.inner.revalidate_release().await
        }

        async fn revalidate_host_selections(
            &self,
            selections: &[mindcore_spi::routing::HostSelection],
        ) -> Result<(), SpiError> {
            self.inner.revalidate_host_selections(selections).await
        }
    }

    struct RevokingSession {
        inner: Arc<dyn mindcore_spi::frame::FrameSession>,
        connection: mindcore_sqlite::ConnectionHandle,
        admissions: std::sync::atomic::AtomicUsize,
    }

    #[async_trait::async_trait]
    impl mindcore_spi::frame::FrameSession for RevokingSession {
        fn principal(&self) -> &Principal {
            self.inner.principal()
        }

        async fn admit(
            &self,
            mind_id: &str,
        ) -> Result<Box<dyn mindcore_spi::frame::FrameSnapshot + '_>, SpiError> {
            let snapshot = self.inner.admit(mind_id).await?;
            if self
                .admissions
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
                == 1
            {
                return Ok(Box::new(RevokingSnapshot {
                    inner: snapshot,
                    connection: &self.connection,
                    mind: mind_id.to_owned(),
                }));
            }
            Ok(snapshot)
        }
    }

    struct RevokingSnapshot<'a> {
        inner: Box<dyn mindcore_spi::frame::FrameSnapshot + 'a>,
        connection: &'a mindcore_sqlite::ConnectionHandle,
        mind: String,
    }

    #[async_trait::async_trait]
    impl mindcore_spi::frame::FrameSnapshot for RevokingSnapshot<'_> {
        fn content(&self) -> &mindcore_spi::frame::FrameContent {
            self.inner.content()
        }

        fn fact_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::FactAnchorVerifier> {
            self.inner.fact_anchor_verifier()
        }

        fn memory_anchor_verifier(&self) -> Option<&dyn mindcore_spi::frame::MemoryAnchorVerifier> {
            self.inner.memory_anchor_verifier()
        }

        async fn read_rules(&self) -> Result<RuleSet, SpiError> {
            self.inner.read_rules().await
        }

        async fn document_heads(&self) -> Result<Vec<(String, String)>, SpiError> {
            self.inner.document_heads().await
        }

        async fn search(
            &self,
            input: &mindcore_spi::RetrievalInput,
        ) -> Result<mindcore_spi::RetrievalResponse, SpiError> {
            self.inner.search(input).await
        }

        async fn recall(
            &self,
            request: &spoke_schemas::MemoryRecallRequest,
            query: Option<&mindcore_spi::VectorQuery>,
        ) -> Result<mindcore_spi::PageVectors, SpiError> {
            self.inner.recall(request, query).await
        }

        async fn cognition(&self) -> Result<Option<Value>, SpiError> {
            self.inner.cognition().await
        }

        async fn fact_knowledge(&self) -> Result<Vec<FrameItem>, SpiError> {
            self.inner.fact_knowledge().await
        }

        async fn fact_knowledge_candidates(
            &self,
            input: &mindcore_spi::RetrievalInput,
        ) -> Result<Vec<mindcore_spi::frame::FactKnowledgeCandidate>, SpiError> {
            self.inner.fact_knowledge_candidates(input).await
        }

        async fn revalidate_release(&self) -> Result<(), SpiError> {
            sqlx::query(
                "UPDATE memory_grants SET revoked_at = '2020-01-01T00:00:00Z' \
                 WHERE space_id = ? AND principal_id = 'test' \
                   AND capabilities_json LIKE '%knowledge_read%'",
            )
            .bind(&self.mind)
            .execute(&mut *self.connection.acquire().await.expect("conn"))
            .await
            .unwrap();
            self.inner.revalidate_release().await
        }

        async fn revalidate_host_selections(
            &self,
            selections: &[mindcore_spi::routing::HostSelection],
        ) -> Result<(), SpiError> {
            self.inner.revalidate_host_selections(selections).await
        }
    }

    struct UnusedFrameDep;

    #[async_trait::async_trait]
    impl mindcore_spi::RetrievalChannel for UnusedFrameDep {
        async fn search(
            &self,
            _: &str,
            _: &mindcore_spi::RetrievalInput,
        ) -> SpokeResult<mindcore_spi::RetrievalResponse> {
            unreachable!("session-backed frame assembly uses FrameComposition")
        }
    }

    #[async_trait::async_trait]
    impl RuleReader for UnusedFrameDep {
        async fn read_rules(
            &self,
            _: &dyn DocumentStore,
            _: &str,
            _: &FrameAdmission,
            _: &dyn mindcore_spi::RuleVersionFence,
        ) -> SpokeResult<RuleSet> {
            unreachable!("session-backed frame assembly uses FrameComposition")
        }
    }

    #[async_trait::async_trait]
    impl mindcore_spi::RuleVersionFence for UnusedFrameDep {
        async fn head(&self, _: &str, _: &str) -> SpokeResult<Option<mindcore_spi::RuleHead>> {
            unreachable!("session-backed frame assembly uses FrameComposition")
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, what: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{what}: {reject:?}"),
        }
    }

    struct UnifiedFixture {
        _dir: tempfile::TempDir,
        repos: Arc<TenantRepos>,
        store: mindcore_sqlite::MindStore,
        connection: mindcore_sqlite::ConnectionHandle,
        owner: Principal,
        clock: Arc<FixedInstant>,
        now: chrono::DateTime<Utc>,
        mind_id: String,
        fresh_mind_id: String,
        carrier_entry_id: String,
        collection: String,
        cognition_read: Value,
    }

    async fn unified_fixture() -> UnifiedFixture {
        use mindcore_base::boundary::CallerId;
        use mindcore_base::ids::MindId;
        use mindcore_spi::{DocumentStore, HostServices};
        use spoke_schemas::data::knowledge_entry::{
            KnowledgeEntryBody, KnowledgeEntryCanonicalName,
        };
        use spoke_schemas::KnowledgeEntry;

        let dir = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "open tenant authorities",
        ));
        let authority = expect_ok(authorities.for_tenant("acme").await, "tenant db");
        let store =
            mindcore_sqlite::MindStore::from_tenant(&authority, HostServices::single_threaded());
        let created = expect_ok(
            crate::minds::create(
                &store,
                &crate::minds::CreateMind {
                    mind_id: Some(MindId::new("mind")),
                    display_name: None,
                    owner: CallerId::new("test"),
                },
            )
            .await,
            "create mind",
        );
        expect_ok(
            crate::minds::create(
                &store,
                &crate::minds::CreateMind {
                    mind_id: Some(MindId::new("mind_fresh")),
                    display_name: None,
                    owner: CallerId::new("test"),
                },
            )
            .await,
            "create fresh mind",
        );
        let mind_id = created.id.as_str().to_owned();
        let carrier_entry_id = created.carrier_entry_id.clone();
        let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let owner = principal("acme");
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-04T00:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let clock = Arc::new(FixedInstant(now));

        // Register the subject and promote one anchored Memory record.
        let adapter = crate::spoke::MemoryAdapter::new(false);
        let bare: Principal = serde_json::from_value(json!({
            "principal_id": "test",
            "extensions": {}
        }))
        .unwrap();
        let mut lease = store.connection().acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        assert!(adapter
            .ensure_subject(
                &mut tx,
                &bare,
                json!({ "space_id": &mind_id, "subject_id": "subj_frame" }),
            )
            .await
            .is_ok());
        tx.commit().await.unwrap();
        drop(lease);

        let handle = expect_ok(
            crate::mind::Mind::open_authenticated_with_clock(
                &store,
                owner.clone(),
                &mind_id,
                &repos,
                clock.clone(),
            )
            .await,
            "open mind",
        )
        .with_journal_publisher(crate::journal_dir(dir.path()));
        let text = "visible frame memory";
        let content = json!({ "text": text });
        let extensions = json!({
            "mindcore": {
                "source_id": "docs/frame-capture",
                "quote_span": { "start": 0, "end": text.len() }
            }
        });
        let capture = crate::mind::Capture {
            subject: "subj_frame",
            context: None,
            content: &content,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "frame-capture",
            extensions: Some(&extensions),
        };
        let captured = expect_ok(handle.capture(&capture).await, "capture memory");
        let captured = serde_json::to_value(&captured).unwrap();
        let candidate_id = captured["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate id")
            .to_owned();
        let decision: spoke_schemas::memory_candidates_review_request::Decision =
            serde_json::from_value(json!({ "action": "promote" })).unwrap();
        expect_ok(
            handle
                .review(&candidate_id, &decision, "frame-review")
                .await,
            "review memory",
        );

        // Publish one projected document with a hard rule and a visible note.
        let documents = expect_ok(repos.for_tenant("acme").await, "tenant documents");
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: "frame.doc".into(),
        };
        let attempt = documents.begin_attempt().await.unwrap();
        let staged = documents
            .stage(StageRequest {
                document: &document,
                path: "docs/frame.md",
                bytes: b"---\ncanonical_path: docs/frame.md\nsummary: Frame\n---\n\n# Frame\n\n## Rule {#rule kind=rule}\n\nKeep this.\n\n## Note {#note kind=note}\n\nvisible frame knowledge\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .unwrap();
        documents.publish(&attempt, &staged).await.unwrap();
        project_and_refresh(&authority.connection, documents.as_ref(), &collection).await;

        let disclosure = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from("frame.doc".to_owned())
                .expect("canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: "frame.doc".to_owned(),
            entry_type: "spec".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("schema baseline"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let fact = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from("fact.frame".to_owned())
                .expect("canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: "fact.frame".to_owned(),
            entry_type: "fact".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("schema baseline"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": "docs/frame.md",
                    "extensions": {
                        "mindcore": {
                            "document_ref": { "collection": &collection, "entry_id": "frame.doc" },
                            "version": 1,
                            "section_id": "note",
                            "byte_start": 0,
                            "byte_end": 4,
                            "span_digest": "0".repeat(32)
                        }
                    }
                }))
                .unwrap(),
            ),
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        // A revoked fact is admitted to suppression, never to `fact_knowledge`.
        let revoked = {
            let mut row = fact.clone();
            row.entry_id = "fact.revoked".to_owned();
            row
        };

        let mut lease = authority.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        expect_ok(
            mindcore_sqlite::write_entry(&mut tx, &collection, disclosure, None).await,
            "write disclosure",
        );
        expect_ok(
            mindcore_sqlite::write_entry(&mut tx, &collection, fact, None).await,
            "write fact",
        );
        expect_ok(
            mindcore_sqlite::write_entry(&mut tx, &collection, revoked, None).await,
            "write revoked fact",
        );
        sqlx::query(
            "UPDATE knowledge_entries SET revoked_at = '2020-01-01T00:00:00Z' \
             WHERE collection = ? AND entry_id = 'fact.revoked'",
        )
        .bind(&collection)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        drop(lease);

        // Append one current-view cognition record to the registered carrier.
        let mut lease = authority.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        let carrier = expect_ok(
            read_entry(&mut tx, &collection, &carrier_entry_id).await,
            "read carrier",
        );
        let revision = carrier.revision.expect("carrier revision");
        let record = json!({
            "kind": "belief",
            "order": 1,
            "record_id": "cog_frame",
            "holder": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": carrier_entry_id,
            },
            "target": {
                "carrier": {
                    "kind": "knowledge_entry",
                    "namespace": "mindcore",
                    "id": carrier_entry_id,
                },
                "target_id": "prop_frame",
                "kind": "proposition",
            },
            "assessor": {
                "kind": "principal",
                "namespace": "mindcore",
                "id": "test",
            },
            "assessor_role": "holder_self_report",
            "basis": {
                "kind": "evidence",
                "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_frame" }],
            },
            "assessment_context": { "context_id": mind_id },
            "assessed_at": "2026-11-20T09:00:00Z",
            "effective_at": "2026-11-20T09:00:00Z",
            "view": "current",
            "q": {
                "value": 0.8,
                "assertion": "belief_attribution",
                "method": "two_witness_reports",
                "calibration": "uncalibrated",
            },
            "extensions": {},
        });
        expect_ok(
            mindcore_sqlite::append_cognition(
                &mut tx,
                &collection,
                &carrier_entry_id,
                revision,
                &record,
            )
            .await,
            "append cognition",
        );
        tx.commit().await.unwrap();
        drop(lease);

        let cognition_read = expect_ok(handle.cognition_read().await, "read cognition")
            .expect("one judgment")
            .mind_state;

        UnifiedFixture {
            _dir: dir,
            repos,
            store,
            connection: authority.connection.clone(),
            owner,
            clock,
            now,
            mind_id,
            fresh_mind_id: "mind_fresh".to_owned(),
            carrier_entry_id,
            collection,
            cognition_read,
        }
    }

    fn frame_request<'a>(
        mind_id: &'a str,
        collection: &'a str,
        query: Option<mindcore_spi::VectorQuery>,
    ) -> FrameRequest<'a> {
        FrameRequest {
            mind_id,
            memory: serde_json::from_value(json!({
                "space_id": mind_id,
                "subject_id": "subj_frame",
                "selection": { "mode": "subject_all" },
                "budget": { "max_items": 10 }
            }))
            .unwrap(),
            counterparty_id: "other",
            scene_ctx: "scene",
            collection,
            retrieval: mindcore_spi::RetrievalInput {
                text: "visible frame".into(),
                query,
                k: 10,
                per_document_cap: 10,
                visible: mindcore_spi::VisibleSet::new(),
            },
            budget: 8192,
            min_reserve: 0,
            tokenizer: str::len,
            host_ext: Default::default(),
            watermark: None,
        }
    }

    /// AC-1.2: one frame carries hard rules, carrier cognition, admitted fact knowledge, memory
    /// and lexical-only retrieval readiness; a vector row flips the readiness to hybrid.
    #[tokio::test]
    async fn unified_frame_assembles_hard_rules_cognition_fact_knowledge_and_memory() {
        use mindcore_spi::{MindWorkflows, SpiMindWorkflows};

        let fixture = unified_fixture().await;
        let composition = Arc::new(expect_ok(
            FrameComposition::for_authenticated_principal_with_clock(
                fixture.owner.clone(),
                &fixture.repos,
                fixture.clock.clone(),
            )
            .await,
            "frame composition",
        ));
        let fresh =
            mindcore_spi::frame::FrameSession::admit(composition.as_ref(), &fixture.fresh_mind_id)
                .await
                .expect("admit fresh mind");
        assert_eq!(fresh.cognition().await.unwrap(), None);
        assert!(fresh.fact_knowledge().await.unwrap().is_empty());

        let workflows = SpiMindWorkflows::new(crate::spoke::MemoryWorkflowBinding::new(
            fixture.store.connection(),
            false,
        ))
        .with_frame_session(Arc::new(AcceptingSession {
            inner: Arc::clone(&composition) as Arc<dyn mindcore_spi::frame::FrameSession>,
        }));
        let admission = FrameAdmission::default();
        let documents = mindcore_spi::knowledge::memory::MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &UnusedFrameDep,
            rule_reader: &UnusedFrameDep,
            admission: &admission,
            freshness: &UnusedFrameDep,
            documents: &documents,
        };
        let request = frame_request(&fixture.mind_id, &fixture.collection, None);
        let frame = match MindWorkflows::assemble_mind_frame(
            &workflows,
            &fixture.owner,
            &request,
            &deps,
            fixture.now,
            None,
        )
        .await
        {
            Ok(frame) => frame,
            Err(error) => panic!("unified frame: {error:?}"),
        };

        assert!(frame
            .m1
            .iter()
            .any(|rule| rule.section_id.as_deref() == Some("rule")));
        assert_eq!(frame.cognition.as_ref(), Some(&fixture.cognition_read));
        assert_eq!(
            frame.cognition.as_ref().unwrap()["holder_entry_id"],
            json!(fixture.carrier_entry_id)
        );
        assert_eq!(
            frame.cognition.as_ref().unwrap()["mind_state_id"],
            json!(fixture.mind_id)
        );
        let fact_ids: Vec<&str> = frame
            .fact_knowledge
            .iter()
            .map(|item| match item {
                FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
                FrameItem::Memory { .. } => panic!("fact_knowledge holds knowledge items only"),
            })
            .collect();
        assert_eq!(fact_ids, ["fact.frame"]);
        let FrameItem::Knowledge {
            collection,
            section_id,
            source_id,
            quote_span,
            version,
            ..
        } = &frame.fact_knowledge[0]
        else {
            unreachable!()
        };
        assert_eq!(collection, &fixture.collection);
        assert_eq!(section_id, "note");
        assert_eq!(source_id.as_deref(), Some("docs/frame.md"));
        assert_eq!(
            quote_span,
            &Some(json!({
                "byte_start": 0,
                "byte_end": 4,
                "span_digest": "0".repeat(32)
            }))
        );
        assert_eq!(*version, Some(1));
        assert!(frame.m2.iter().any(|item| matches!(
            item,
            FrameItem::Knowledge { section_id, .. } if section_id == "note"
        )));
        assert!(frame.m2.iter().any(|item| matches!(
            item,
            FrameItem::Memory { body, anchor, .. }
                if body["text"] == "visible frame memory"
                    && anchor["source_id"] == "docs/frame-capture"
        )));
        assert_eq!(
            frame.completeness_flags.retrieval_readiness,
            Some(mindcore_spi::RetrievalReadiness {
                lexical: mindcore_spi::ChannelReadiness::Served,
                vector: mindcore_spi::ChannelReadiness::Unavailable,
                truncated: 0,
            })
        );

        // A stored vector under the query's identity flips retrieval readiness to hybrid.
        let embedding = [1.0f32, 0.0f32]
            .into_iter()
            .flat_map(f32::to_le_bytes)
            .collect::<Vec<_>>();
        let hash = expect_ok(
            vector_store::identity_hash("local", "axes", "1", 2),
            "frame fixture identity hash",
        );
        sqlx::query(
            "INSERT OR REPLACE INTO vectors \
             (collection, entry_id, section_id, section_fingerprint, identity_hash, provider, \
              model, model_version, dimensions, embedding) \
             SELECT collection, entry_id, section_id, fingerprint, ?, 'local', 'axes', '1', 2, ? \
             FROM sections WHERE collection = ? AND entry_id = 'frame.doc' \
               AND section_id = 'note'",
        )
        .bind(hash)
        .bind(embedding)
        .bind(&fixture.collection)
        .execute(&mut *fixture.connection.acquire().await.unwrap())
        .await
        .unwrap();
        let query = mindcore_spi::VectorQuery {
            vector: vec![1.0, 0.0],
            identity: mindcore_spi::EmbeddingIdentity {
                provider_id: "local".into(),
                model_id: "axes".into(),
                model_version: "1".into(),
                dim: 2,
            },
        };
        let hybrid_request = frame_request(&fixture.mind_id, &fixture.collection, Some(query));
        let hybrid = match MindWorkflows::assemble_mind_frame(
            &workflows,
            &fixture.owner,
            &hybrid_request,
            &deps,
            fixture.now,
            None,
        )
        .await
        {
            Ok(frame) => frame,
            Err(error) => panic!("hybrid frame: {error:?}"),
        };
        assert_eq!(
            hybrid.completeness_flags.retrieval_readiness,
            Some(mindcore_spi::RetrievalReadiness {
                lexical: mindcore_spi::ChannelReadiness::Served,
                vector: mindcore_spi::ChannelReadiness::Served,
                truncated: 0,
            })
        );
        assert!(hybrid
            .completeness_flags
            .truncated
            .iter()
            .all(|entry| { entry != "cognition" && !entry.contains("fact.frame") }));
    }

    /// A visible fact whose successor is filtered out by scope stays admitted by the frame's
    /// decision and must therefore still appear in ranked `fact_knowledge` candidates.
    #[tokio::test]
    async fn fact_knowledge_candidates_keep_visible_fact_with_scoped_out_successor() {
        use mindcore_spi::{MindWorkflows, SpiMindWorkflows};

        let fixture = unified_fixture().await;
        let template: String = sqlx::query_scalar(
            "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = 'fact.frame'",
        )
        .bind(&fixture.collection)
        .fetch_one(&mut *fixture.connection.acquire().await.unwrap())
        .await
        .unwrap();
        let mut visible: Value = serde_json::from_str(&template).unwrap();
        visible["entry_id"] = json!("fact.old");
        let mut hidden = visible.clone();
        hidden["entry_id"] = json!("fact.hidden");
        hidden["disclosure"] = json!("owner-private");
        hidden["owner"] = json!("other");
        let mut lease = fixture.connection.acquire().await.unwrap();
        let mut tx = lease.transaction().await.unwrap();
        for (id, payload, superseded_by) in [
            ("fact.hidden", hidden, None),
            ("fact.old", visible, Some("fact.hidden")),
        ] {
            sqlx::query(
                "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, \
                 created_at, updated_at, superseded_by) \
                 VALUES (?, ?, 1, ?, '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z', ?)",
            )
            .bind(&fixture.collection)
            .bind(id)
            .bind(payload.to_string())
            .bind(superseded_by)
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.commit().await.unwrap();
        drop(lease);

        let composition = Arc::new(expect_ok(
            FrameComposition::for_authenticated_principal_with_clock(
                fixture.owner.clone(),
                &fixture.repos,
                fixture.clock.clone(),
            )
            .await,
            "frame composition",
        ));
        let snapshot =
            mindcore_spi::frame::FrameSession::admit(composition.as_ref(), &fixture.mind_id)
                .await
                .expect("admit mind");
        let request = frame_request(&fixture.mind_id, &fixture.collection, None);
        let candidates = snapshot
            .fact_knowledge_candidates(&request.retrieval)
            .await
            .expect("fact candidates");
        let candidate_ids: Vec<&str> = candidates
            .iter()
            .map(|candidate| match &candidate.item {
                FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
                FrameItem::Memory { .. } => panic!("knowledge candidates only"),
            })
            .collect();
        assert!(
            candidate_ids.contains(&"fact.old"),
            "the visible fact with a scoped-out successor remains a candidate: {candidate_ids:?}"
        );
        assert!(!candidate_ids.contains(&"fact.hidden"));

        let workflows = SpiMindWorkflows::new(crate::spoke::MemoryWorkflowBinding::new(
            fixture.store.connection(),
            false,
        ))
        .with_frame_session(Arc::new(AcceptingSession {
            inner: Arc::clone(&composition) as Arc<dyn mindcore_spi::frame::FrameSession>,
        }));
        let admission = FrameAdmission::default();
        let documents = mindcore_spi::knowledge::memory::MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &UnusedFrameDep,
            rule_reader: &UnusedFrameDep,
            admission: &admission,
            freshness: &UnusedFrameDep,
            documents: &documents,
        };
        let frame = match MindWorkflows::assemble_mind_frame(
            &workflows,
            &fixture.owner,
            &request,
            &deps,
            fixture.now,
            None,
        )
        .await
        {
            Ok(frame) => frame,
            Err(error) => panic!("frame with scoped-out successor: {error:?}"),
        };
        let ids: Vec<&str> = frame
            .fact_knowledge
            .iter()
            .map(|item| match item {
                FrameItem::Knowledge { entry_id, .. } => entry_id.as_str(),
                FrameItem::Memory { .. } => panic!("fact_knowledge holds knowledge items only"),
            })
            .collect();
        assert!(ids.contains(&"fact.old"), "{ids:?}");
        assert!(!ids.contains(&"fact.hidden"), "{ids:?}");
    }

    /// AC-1.5: `conversation_ref` and `manual_note` captures pack their typed attribution anchors
    /// without a file byte span or a file-anchor verifier call, while the document-span capture
    /// still verifies through the host verifier.
    #[tokio::test]
    async fn typed_attribution_anchors_pack_without_file_anchor_verification() {
        use mindcore_spi::{MindWorkflows, SpiMindWorkflows};

        let fixture = unified_fixture().await;
        let composition = Arc::new(expect_ok(
            FrameComposition::for_authenticated_principal_with_clock(
                fixture.owner.clone(),
                &fixture.repos,
                fixture.clock.clone(),
            )
            .await,
            "frame composition",
        ));
        let workflows = SpiMindWorkflows::new(crate::spoke::MemoryWorkflowBinding::new(
            fixture.store.connection(),
            false,
        ))
        .with_frame_session(Arc::new(AcceptingSession {
            inner: Arc::clone(&composition) as Arc<dyn mindcore_spi::frame::FrameSession>,
        }));
        let admission = FrameAdmission::default();
        let documents = mindcore_spi::knowledge::memory::MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &UnusedFrameDep,
            rule_reader: &UnusedFrameDep,
            admission: &admission,
            freshness: &UnusedFrameDep,
            documents: &documents,
        };

        let handle = expect_ok(
            crate::mind::Mind::open_authenticated_with_clock(
                &fixture.store,
                fixture.owner.clone(),
                &fixture.mind_id,
                &fixture.repos,
                fixture.clock.clone(),
            )
            .await,
            "open mind",
        )
        .with_journal_publisher(crate::journal_dir(fixture._dir.path()));
        for (key, extensions) in [
            (
                "frame-capture-conversation",
                json!({
                    "mindcore": {
                        "provenance_kind": "conversation_ref",
                        "conversation_id": "conv_42",
                        "turn_id": "turn_7",
                        "message_id": "msg_3"
                    }
                }),
            ),
            (
                "frame-capture-manual",
                json!({
                    "mindcore": {
                        "provenance_kind": "manual_note",
                        "author_id": "operator_7",
                        "note": "recorded during review"
                    }
                }),
            ),
        ] {
            let text = format!("typed memory {key}");
            let content = json!({ "text": text });
            let capture = crate::mind::Capture {
                subject: "subj_frame",
                context: None,
                content: &content,
                occurred_at: None,
                kind_hint: None,
                idempotency_key: key,
                extensions: Some(&extensions),
            };
            let captured = serde_json::to_value(expect_ok(
                handle.capture(&capture).await,
                "capture typed memory",
            ))
            .expect("capture json");
            let candidate_id = captured["result"]["candidate_ids"][0]
                .as_str()
                .expect("candidate id")
                .to_owned();
            let decision: spoke_schemas::memory_candidates_review_request::Decision =
                serde_json::from_value(json!({ "action": "promote" })).unwrap();
            expect_ok(
                handle
                    .review(&candidate_id, &decision, &format!("review-{key}"))
                    .await,
                "review typed memory",
            );
        }

        let request = frame_request(&fixture.mind_id, &fixture.collection, None);
        let frame = match MindWorkflows::assemble_mind_frame(
            &workflows,
            &fixture.owner,
            &request,
            &deps,
            fixture.now,
            None,
        )
        .await
        {
            Ok(frame) => frame,
            Err(error) => panic!("typed provenance frame: {error:?}"),
        };
        for kind in ["conversation_ref", "manual_note"] {
            let anchor = frame
                .m2
                .iter()
                .find_map(|item| match item {
                    FrameItem::Memory { anchor, .. }
                        if anchor["extensions"]["mindcore"]["provenance_kind"] == json!(kind) =>
                    {
                        Some(anchor)
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{kind} memory must enter the frame"));
            assert!(anchor.get("span").is_none(), "{anchor}");
            assert!(anchor.pointer("/extensions/mindcore/quote_span").is_none());
            assert!(anchor.pointer("/extensions/mindcore/byte_start").is_none());
            assert!(anchor.pointer("/extensions/mindcore/byte_end").is_none());
        }
        assert!(frame.m2.iter().any(|item| matches!(
            item,
            FrameItem::Memory { anchor, .. } if anchor["source_id"] == "docs/frame-capture"
        )));
        let memory_items: Vec<(&str, &Value)> = frame
            .m2
            .iter()
            .filter_map(|item| match item {
                FrameItem::Memory {
                    record_id, anchor, ..
                } => Some((record_id.as_str(), anchor)),
                _ => None,
            })
            .collect();
        assert_eq!(
            memory_items.len(),
            3,
            "document and both attribution records pack"
        );
        for (record_id, _) in &memory_items {
            assert!(
                !frame
                    .completeness_flags
                    .unanchored
                    .contains(&record_id.to_string()),
                "{record_id} must not be listed unanchored"
            );
        }
    }

    /// AC-1.2: revoking `knowledge_read` before release revalidation refuses the frame even
    /// though carrier cognition and fact knowledge were admitted for assembly.
    #[tokio::test]
    async fn revoked_knowledge_read_grant_refuses_release_with_unified_content() {
        use mindcore_spi::{MindWorkflows, SpiMindWorkflows};

        let fixture = unified_fixture().await;
        let composition = Arc::new(expect_ok(
            FrameComposition::for_authenticated_principal_with_clock(
                fixture.owner.clone(),
                &fixture.repos,
                fixture.clock.clone(),
            )
            .await,
            "frame composition",
        ));
        let revoking = RevokingSession {
            inner: Arc::new(AcceptingSession {
                inner: Arc::clone(&composition) as Arc<dyn mindcore_spi::frame::FrameSession>,
            }),
            connection: fixture.connection.clone(),
            admissions: std::sync::atomic::AtomicUsize::new(0),
        };
        let workflows = SpiMindWorkflows::new(crate::spoke::MemoryWorkflowBinding::new(
            fixture.store.connection(),
            false,
        ))
        .with_frame_session(Arc::new(revoking));
        let admission = FrameAdmission::default();
        let documents = mindcore_spi::knowledge::memory::MemoryDocumentStore::default();
        let deps = FrameDeps {
            retrieval: &UnusedFrameDep,
            rule_reader: &UnusedFrameDep,
            admission: &admission,
            freshness: &UnusedFrameDep,
            documents: &documents,
        };
        let request = frame_request(&fixture.mind_id, &fixture.collection, None);
        match MindWorkflows::assemble_mind_frame(
            &workflows,
            &fixture.owner,
            &request,
            &deps,
            fixture.now,
            None,
        )
        .await
        {
            Err(SpiError::Settlement(refusal)) => {
                assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized);
            }
            other => panic!("a revoked knowledge_read grant must refuse release: {other:?}"),
        }
    }
}
