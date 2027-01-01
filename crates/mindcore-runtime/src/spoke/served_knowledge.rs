//! The one served knowledge port a face installs, and the grant check it and the later served
//! faces share.
//!
//! SPOKE's [`ScopedKnowledgePort`] carries no principal, so the store cannot know whose grant to
//! read. The admission callback that does know the peer binds the caller into the scope it
//! returns (`mindcore_sqlite::bind_caller`); this port reads that binding back and authorizes
//! every operation on the caller's own live grant in the Mind's space, through the adapter's own
//! evaluation ([`crate::spoke::admission`]), never a second copy of it. Grant evaluation belongs to the
//! protocol adapter, not to the storage crate (`2026-11-20-storage-ir-layering.md`), which is why
//! the guard lives here rather than inside `RoutedKnowledgeStore`.
//!
//! A scope with no binding, a caller with no live grant in the Mind's space and a caller whose
//! grant does not cover the operation answer one fixed `NOT_AUTHORIZED` with no `details`, in
//! Connect's own admission-deny words. No answer names the caller, the capability or the space.

use async_trait::async_trait;
use chrono::{Duration, SecondsFormat, Utc};
use sha2::{Digest, Sha256};
#[cfg(test)]
use sqlx::Connection as _;
use sqlx::{Sqlite, Transaction};
use std::collections::HashMap;
use std::future::Future;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::knowledge::store::{open_contained, Attribution};
use crate::knowledge::CanonicalCompiler;
use mindcore_base::ids::SpaceId;
use mindcore_base::knowledge::KnowledgeRevocation;
use mindcore_spi::knowledge::{
    AdmittedReadBinding, AnchoredEntry, CurrentView, DocumentRef, DocumentStore, DocumentVersion,
    Finding, HydratedSpan, KnowledgeError, MemoryReadBinding, ReadAdmission, ReadBinding,
    ReadCapabilities, ReadScope, ReadTarget, SearchHit, SectionHandle,
};
use mindcore_spi::{off_caller, HostServices, SpiError};
use mindcore_spi::{RetrievalChannel, RetrievalInput, RetrievalResponse, VectorQuery, VisibleSet};
use mindcore_sqlite::entry::{read_claim, read_intent_in, Claim, ClaimTarget};
use mindcore_sqlite::retrieval::SqliteRetrieval;
use mindcore_sqlite::{
    admitted_collections_in, bound_caller, bound_tenant, candidate_versions_in,
    candidate_versions_in_container, disclosed_head_in, validate_admission_scope,
    ScopedKnowledgePortInTx, ScopedPutGuard, TenantAuthorities, TenantDb, TransactionGuard,
};
use spoke_operations::{
    filter_knowledge_entries_by_scope, spoke_reject, GrantRequirement, KnowledgeHydrationPort,
    KnowledgeViewPort, KnowledgeViewSection, KnowledgeViewSectionByteRange,
    KnowledgeViewSectionCatalog, KnowledgeViewSectionDigest, ScopedKnowledgePort, SpokeReject,
    SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{
    ExtensionKey, HydrationHandle, KnowledgeEntry, KnowledgeHydrateSpan, Principal, Scope,
};

use crate::spoke::admission;
use crate::spoke::carrier::{self, EntryPayload, Span, ViewLayer};
use crate::spoke::entry::catchup::{self, CatchUpOutcome};
use crate::spoke::entry::evidence::{self, Gap, Unclassifiable};
use crate::spoke::entry::receipt::Receipt;
use crate::spoke::entry::routing::{self, Reading};
use crate::spoke::entry::TenantRepos;
use crate::spoke::{KNOWLEDGE_READ, KNOWLEDGE_WRITE};

/// The scoped put's single guarded boundary, on the configured port.
///
/// The port checks the caller's live grant inside the boundary's transaction and hands the request to
/// the configured store, which owns the write, its rules and its receipt. The ordinary
/// `ScopedKnowledgePort::put_scoped_knowledge_entry` is this method with [`NoGuard`], so a store's
/// policy or audit is written once and both the ordinary write and a guarded one reach it. Object-safe:
/// the caller's part is one `&mut dyn ScopedPutGuard`.
#[async_trait]
pub trait ScopedKnowledgeTx: Send + Sync {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry>;
}

#[async_trait]
impl ScopedKnowledgeTx for MindKnowledgePort {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut authorizing = Authorizing { scope, guard };
        // The boundary answers with the fixed storage refusal, never a raw detail: the same
        // sanitization the ordinary put always had, now on the one row-put path this port owns.
        mindcore_sqlite::served(
            self.store
                .put_scoped_knowledge_entry_guarded(
                    scope,
                    entry,
                    expected_base_revision,
                    &mut authorizing,
                )
                .await,
        )
    }
}

/// The port's grant check, carried as the innermost guard on the store's own transaction: it runs
/// before the caller's `before`, so nothing is written without the caller's live capability.
struct Authorizing<'a> {
    scope: &'a Scope,
    guard: &'a mut dyn ScopedPutGuard,
}

#[async_trait]
impl ScopedPutGuard for Authorizing<'_> {
    async fn before(
        &mut self,
        transaction: &mut Transaction<'_, Sqlite>,
        entry: &mut KnowledgeEntry,
    ) -> SpokeResult<()> {
        let Some(principal) = mindcore_sqlite::bound_caller(self.scope) else {
            return refuse();
        };
        let space = SpaceId::new(self.scope.scope_id.as_str());
        if let SpokeResult::Reject(reject) = authorize_knowledge(
            transaction,
            principal,
            &space,
            &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        self.guard.before(transaction, entry).await
    }

    async fn after(
        &mut self,
        transaction: &mut Transaction<'_, Sqlite>,
        stored: &KnowledgeEntry,
    ) -> SpokeResult<()> {
        self.guard.after(transaction, stored).await
    }
}

/// The served write boundary a face holds: the three-method scoped port and the transaction-carrying
/// write in one object.
///
/// A Rust trait object may name only one non-auto trait, so the two served capabilities are combined
/// once here and every configured store speaks through it; an implementation of both is a boundary.
pub trait ScopedKnowledgeBoundary:
    ScopedKnowledgePort + ScopedKnowledgePortInTx + Send + Sync
{
}

impl<T: ScopedKnowledgePort + ScopedKnowledgePortInTx + Send + Sync + ?Sized>
    ScopedKnowledgeBoundary for T
{
}

/// The one answer every authorization failure of the served faces gives: Connect's own
/// admission-deny message, so a refusal for want of a capability is the same bytes as a refusal
/// for want of admission. It names no caller, capability or space, and carries no `details`.
pub(crate) fn refuse<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotAuthorized,
        "knowledge scope not authorized",
        None,
    )
}

/// The served faces' fixed storage text: a driver message names local tables and columns and
/// never reaches a peer.
pub(crate) fn storage_unavailable<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        "knowledge storage is unavailable",
        None,
    )
}

/// Require ONE live grant of `principal` in `space` to cover every named `capability`.
///
/// The grant rows are read through the transaction the caller passes, so the decision sees one
/// committed state of that principal's grants — the one that transaction's snapshot holds. It is
/// not one atomic step with any later write: whoever calls this and then writes opens the write on
/// its own transaction, so a revocation or an expiry that commits between the two does not stop
/// the already-authorized write (the recorded window is store issue `I-000154`, and callers whose
/// grant must share the write's snapshot pass the write's own transaction). Requirements never
/// union: a caller holding `knowledge_write` on one grant and `knowledge_read` on another is
/// refused. A failed statement answers the fixed storage text; a missing grant, and a grant that
/// does not cover an operation, answer the one fixed refusal.
pub async fn authorize_knowledge(
    tx: &mut Transaction<'_, Sqlite>,
    principal: &str,
    space: &SpaceId,
    capabilities: &[&str],
) -> SpokeResult<()> {
    authorize_knowledge_at(tx, principal, space, capabilities, Utc::now()).await
}

/// Authorize using a trusted host-supplied instant.
pub async fn authorize_knowledge_at(
    tx: &mut Transaction<'_, Sqlite>,
    principal: &str,
    space: &SpaceId,
    capabilities: &[&str],
    now: chrono::DateTime<Utc>,
) -> SpokeResult<()> {
    let rows = match mindcore_sqlite::decodable_grants(tx, space, Some(principal)).await {
        Ok(rows) => rows,
        Err(_) => return storage_unavailable(),
    };
    let grants = match admission::live_wire_grants(&rows, now) {
        Ok(grants) => grants,
        Err(_) => return storage_unavailable(),
    };
    let requirements: Vec<GrantRequirement<'_>> = capabilities
        .iter()
        .map(|capability| admission::space_requirement(capability))
        .collect();
    if admission::one_grant_covers(&grants, principal, space.as_str(), now, &requirements) {
        SpokeResult::Ok(())
    } else {
        refuse()
    }
}

/// The served knowledge face's port: the scope's shape, the tenant its binding selected, then the
/// caller's live grant, then — for a by-id read — the claim, then the store it routes to.
///
/// The wrapped store is the storage port this face serves (`RoutedKnowledgeStore` today), and it
/// keeps no grant rule of its own; a face that installs it directly skips this guard, so no face
/// does. The grant read runs on the tenant's pool, so no statement of this port — the grant
/// read included — can run before the authority is selected.
///
/// **A document is not a row.** The routed store serves SQLite's dynamic rows, so a document its
/// claim routes to the file store never reaches it; this port answers those reads from the
/// tenant's bare repository, and a claim in state `reserved` is settled against that head before
/// either store is called (`tenant-authority.md` §4).
pub struct MindKnowledgePort {
    authorities: Arc<TenantAuthorities>,
    /// The tenant's warmed document store, for the read discipline's catch-up (compass D11). A
    /// projection names one tenant twice — its pool from `authorities`, its chain from here — so
    /// the pair is judged once, at construction, and a cache over another root leaves no store to
    /// project through rather than two roots to read across (`entry/split.rs`, QC1-R2-01).
    repos: Option<Arc<TenantRepos>>,
    /// The execution seams this face's blocking reads run under: the document cache's value, kept
    /// even when the cache itself was refused for a root mismatch, so a read that never touches the
    /// cache still runs where the host said work runs.
    services: HostServices,
    store: Arc<dyn ScopedKnowledgeBoundary>,
    /// The document write split this port's boundary is, when its composition retained it. The
    /// batch driver writes through it instead of constructing a second split over the same caches.
    split: Option<Arc<crate::spoke::entry::split::SplitKnowledgePort>>,
    /// The one-method revocation seam beside the three-method scoped port. Revocation is Fact-only,
    /// so it reaches the routed storage store directly rather than the document write split.
    revocation: Arc<dyn KnowledgeRevocation + Send + Sync>,
}

impl MindKnowledgePort {
    /// The port over a tenant cache, the tenant repository cache, the storage port it wraps and the
    /// revocation seam it reaches.
    ///
    /// A read the claim routes to the file store is answered through a read-only view of that
    /// tenant's repository (`tenant-authority.md` §5.1): no recovery, no sentinel write, nothing
    /// created, and no store lock taken beside a serving daemon. The same read then projects the
    /// document through the cached store (compass D11) — the view is a reader, not a projection
    /// handle.
    pub fn new(
        authorities: Arc<TenantAuthorities>,
        repos: Arc<TenantRepos>,
        store: Arc<dyn ScopedKnowledgeBoundary>,
        revocation: Arc<dyn KnowledgeRevocation + Send + Sync>,
    ) -> Self {
        let services = repos.services().clone();
        let repos = Arc::ptr_eq(&authorities, repos.authorities()).then_some(repos);
        Self {
            authorities,
            repos,
            services,
            store,
            split: None,
            revocation,
        }
    }

    /// Retain the document write split this port's boundary is, for the batch driver that must
    /// write documents through the same composition.
    #[must_use]
    pub fn with_split(self, split: Arc<crate::spoke::entry::split::SplitKnowledgePort>) -> Self {
        Self {
            split: Some(split),
            ..self
        }
    }

    /// The retained document write split; `None` when the port was composed without one.
    pub fn split(&self) -> Option<&Arc<crate::spoke::entry::split::SplitKnowledgePort>> {
        self.split.as_ref()
    }

    /// The authority root this port reads and writes: a review face proves it is paired with the
    /// port it writes through before it records anything against it.
    pub fn authorities(&self) -> &Arc<TenantAuthorities> {
        &self.authorities
    }

    /// The document-store cache this port shares with its authority root; `None` when the port was
    /// built with a cache from another root.
    pub fn repos(&self) -> Option<&Arc<TenantRepos>> {
        self.repos.as_ref()
    }

    /// The authenticated batch context: this port's own selected tenant authority and the
    /// admitted caller, after the live grant check.
    ///
    /// Every journal and read-back query of a batch runs on this authority, never on a
    /// caller-supplied handle, and the admission is read before any journal row so a revoked
    /// grant never answers an old receipt.
    pub async fn batch_context(&self, scope: &Scope) -> SpokeResult<(Arc<TenantDb>, String)> {
        match self
            .authorize(scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
            .await
        {
            SpokeResult::Ok(admitted) => SpokeResult::Ok((admitted.authority, admitted.principal)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The authenticated read context: this port's own selected tenant authority and the admitted
    /// caller after the caller's live `knowledge_read` grant check.
    ///
    /// A read projection takes this instead of [`Self::batch_context`], so a caller who may read
    /// the Mind is not required to hold its write capability, and a revoked caller refuses before
    /// any row is read.
    pub async fn read_context(&self, scope: &Scope) -> SpokeResult<(Arc<TenantDb>, String)> {
        match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(admitted) => SpokeResult::Ok((admitted.authority, admitted.principal)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Withdraw one live Fact in the admitted scope, authorized on `knowledge_write` and answered
    /// with its new revision.
    ///
    /// Revocation is a separate storage-owned marker, never a supersede: no successor is named, and
    /// the row, its history and its payload stay readable at their pinned versions. A document id
    /// owns no row here and answers the routed store's not-found.
    pub async fn revoke_entry(&self, scope: &Scope, entry_id: &str) -> SpokeResult<u64> {
        let admitted = match self.authorize(scope, &[KNOWLEDGE_WRITE]).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        self.revocation
            .revoke_scoped_knowledge_entry(scope, entry_id)
            .await
    }

    /// The tenant the binding selected, before any statement of any kind.
    ///
    /// The Mind id is the space id, so the scope's `scope_id` names the space whose grants decide
    /// the call. A scope that names no tenant is the one fixed refusal: it selects no authority,
    /// and inventing one would read another tenant's grants.
    async fn admit(&self, scope: &Scope) -> SpokeResult<Admitted> {
        match validate_admission_scope(scope) {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let (Some(principal), Some(tenant)) = (bound_caller(scope), bound_tenant(scope)) else {
            return refuse();
        };
        match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(authority) => SpokeResult::Ok(Admitted {
                principal: principal.to_string(),
                authority,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Selection, then the caller's own live grant: the whole guard the ops that the claim does
    /// not route need.
    async fn authorize(&self, scope: &Scope, capabilities: &[&str]) -> SpokeResult<Admitted> {
        let admitted = match self.admit(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match Self::granted(&admitted, scope, capabilities).await {
            SpokeResult::Ok(()) => SpokeResult::Ok(admitted),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The caller's own live grant covering every named capability, on the tenant's connection.
    async fn granted(admitted: &Admitted, scope: &Scope, capabilities: &[&str]) -> SpokeResult<()> {
        let selected = &admitted.authority;
        let space = SpaceId::new(scope.scope_id.as_str());
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let granted = authorize_knowledge(&mut tx, &admitted.principal, &space, capabilities).await;
        match granted {
            SpokeResult::Ok(()) => match tx.commit().await {
                Ok(()) => SpokeResult::Ok(()),
                Err(_) => storage_unavailable(),
            },
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }

    /// One by-id read: the claim is the first statement, and it decides which store is called.
    ///
    /// Selection is not a statement — it names the database — and the Mind route is the one lookup
    /// §3.3 puts beside it, because a claim is keyed by `(collection, entry_id)` and an unqualified
    /// read resolves only the primary Mind collection. The row is then read before the grant, and
    /// its failure is held rather than returned: a caller without the capability must not learn
    /// from an error whether the row exists.
    ///
    /// The recovery direction is head first, claim second: a head that exists under a `reserved`
    /// claim is served and, when that head names this request, the claim repaired to `published`.
    async fn read(&self, scope: &Scope, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        let admitted = match self.admit(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match registered_collection(&admitted.authority, &scope.scope_id).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let claim = read_claim(&admitted.authority.connection, &collection, entry_id).await;
        if let SpokeResult::Reject(reject) =
            Self::granted(&admitted, scope, &[KNOWLEDGE_READ]).await
        {
            return SpokeResult::Reject(reject);
        }
        // Past the grant, a claim that could not be read is this face's storage text: the driver's
        // message names local tables and never reaches a peer.
        let claim = match claim {
            SpokeResult::Ok(claim) => claim,
            SpokeResult::Reject(_) => return storage_unavailable(),
        };
        let route = routing::route(claim.as_ref());
        let head = match route {
            routing::Route::Reserved | routing::Route::File => {
                match self.served_head(&admitted, &collection, entry_id).await {
                    SpokeResult::Ok(head) => head,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            routing::Route::Sqlite => None,
        };
        match routing::resolve(route, head.is_some()) {
            Reading::File => {
                let head = match head {
                    Some(head) => head,
                    // A `published` claim with no head is a state no rule writes; the id owns
                    // nothing to serve, and answering that is better than a storage refusal.
                    None => return absent(entry_id),
                };
                let document = match served_document(&self.services, &head, entry_id).await {
                    SpokeResult::Ok(document) => document,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                // The grant admits the operation; the request's own scope still filters what the
                // operation returns (`tenant-authority.md` §4). The SQLite branch applies that
                // predicate to its row, so the file branch applies it to the projected entry
                // before either answering it or repairing the claim it came from: a scope that
                // excludes this entry type must not see the document, and must not leave a
                // mutation behind for a read it refused.
                match filter_knowledge_entries_by_scope(std::slice::from_ref(&document), scope) {
                    SpokeResult::Ok(visible) if visible.is_empty() => return absent(entry_id),
                    SpokeResult::Ok(_) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                // The read discipline (§5.1): the document this read names is projected to the head
                // it just served, through the tenant's warmed store (compass D11). It runs past the
                // scope filter, so a read that refuses to serve leaves no projection behind, and a
                // projection that cannot be ensured refuses the read (§2.2) instead of answering a
                // body the projection disagrees with.
                //
                // §5.2's second path: this read is a by-id read of a source, so every bound
                // target is ensured through the core catch-up, the source's rebuild classifies
                // first, and only then the union of everything this read advanced is refreshed.
                let advanced = match self.projected(&admitted, &collection, entry_id).await {
                    SpokeResult::Ok(advanced) => advanced,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if let SpokeResult::Reject(reject) = self
                    .findings(&admitted, &collection, entry_id, advanced)
                    .await
                {
                    return SpokeResult::Reject(reject);
                }
                // Routing is not ownership: only a head this reservation's own request published
                // is evidence for repairing the claim, so an external head is served and left
                // alone — the sweeper still owes that reservation its `NeedsDecision`.
                if let (routing::Route::Reserved, Some(claim)) = (route, claim.as_ref()) {
                    if head.by_this_request(claim) {
                        self.repair(&admitted, claim, &collection, entry_id).await;
                    }
                }
                SpokeResult::Ok(document)
            }
            Reading::Sqlite => self.store.get_scoped_knowledge_entry(scope, entry_id).await,
            Reading::Absent => absent(entry_id),
        }
    }

    /// One collection-qualified by-id read.
    ///
    /// `document_ref` names a collection in the caller's admitted read set, so a shared or other
    /// non-primary document is reachable without a second Mind-routing field. The primary
    /// collection keeps the claim route (`read`); any other collection is admitted through the same
    /// candidate derivation the layered read uses — grant, admitted set and disclosure, in one
    /// authority transaction — so a collection outside the set, a hidden head and an absent one all
    /// answer the same absence.
    async fn read_qualified(
        &self,
        scope: &Scope,
        reference: &DocumentRef,
    ) -> SpokeResult<KnowledgeEntry> {
        let admitted = match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let primary = match registered_collection(&admitted.authority, &scope.scope_id).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if reference.collection == primary {
            return self.read(scope, &reference.entry_id).await;
        }
        let admission = SqliteReadAdmission::new(
            admitted.authority.connection.clone(),
            admitted.principal.clone(),
        );
        let routing = ReadScope {
            mind: scope.scope_id.clone(),
            collection: reference.collection.clone(),
        };
        let candidates = match admission.candidates(&routing).await {
            Ok(candidates) => candidates,
            Err(error) => return entry_refusal(error, &reference.entry_id),
        };
        if !candidates
            .iter()
            .any(|candidate| &candidate.document == reference)
        {
            return absent(&reference.entry_id);
        }
        let head = match self
            .served_head(&admitted, &reference.collection, &reference.entry_id)
            .await
        {
            SpokeResult::Ok(Some(head)) => head,
            SpokeResult::Ok(None) => return absent(&reference.entry_id),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entry = match served_document(&self.services, &head, &reference.entry_id).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
            SpokeResult::Ok(visible) if visible.is_empty() => absent(&reference.entry_id),
            SpokeResult::Ok(_) => SpokeResult::Ok(entry),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The Mind's registered collection, the one an unqualified read resolves. Callers that have
    /// already authorized the operation use it to name the collection without a second grant read.
    async fn primary_collection(&self, scope: &Scope) -> SpokeResult<String> {
        let admitted = match self.admit(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        registered_collection(&admitted.authority, &scope.scope_id).await
    }

    /// The head a claimed id's read needs, without creating or recovering a repository.
    ///
    /// A reservation exists before its attempt and its repository do (§2.2, I1 → fence), so this
    /// probe must not initialize one: an id no head names answers absent, and paying for a store
    /// open — and worse, answering its failure instead — would turn a routing decision into a
    /// storage one. The repository leaf decides whether a repository exists; an absent one is no
    /// head, and a present one is read through the read-only view, which runs no recovery and
    /// writes nothing.
    ///
    /// The whole probe — the metadata and containment checks, the repository open and the one
    /// commit read — runs on the host's worker: it is synchronous filesystem and object work, and
    /// the responder pays it on every claimed get and every put pre-read. Only the leaf and the
    /// tenant directory cross the boundary, and the leaf is re-validated there, so a leaf swapped
    /// while the read is in flight is still refused.
    async fn served_head(
        &self,
        admitted: &Admitted,
        collection: &str,
        entry_id: &str,
    ) -> SpokeResult<Option<ServedHead>> {
        // The configured leaf, not `repo_path`'s resolved target: a repository leaf is never a
        // link, so every boundary — this read, the write cache and export — names one path, and a
        // link planted under a running server is refused by all three instead of followed by one.
        let directory = PathBuf::from(&admitted.authority.directory);
        let repository = directory.join(crate::spoke::entry::authority::REPOSITORY);
        let key = document(collection, entry_id);
        match off_caller(&self.services, move || {
            read_head(&repository, &directory, &key)
        })
        .await
        {
            Ok(answer) => answer,
            // A worker that did not finish answers the wrapper's frozen refusal — code, message and
            // details unchanged — so a consumer reads a retryable host failure, not an absent head.
            Err(SpiError::Settlement(reject)) => SpokeResult::Reject(reject),
            Err(error) => spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the document store could not answer the head: {error}"),
                None,
            ),
        }
    }

    /// The tenant's warmed document store, opened once per tenant (compass D11).
    ///
    /// The one refusal a mismatched composition gets, and the only one: a port whose two halves
    /// name different roots would project one tenant's chain into another's database.
    async fn tenant_store(
        &self,
        admitted: &Admitted,
    ) -> SpokeResult<Arc<crate::knowledge::store::GitDocumentStore>> {
        let Some(repos) = self.repos.as_ref() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the served face was built over a document-store cache of another authority root",
                None,
            );
        };
        repos.for_tenant(&admitted.authority.tenant).await
    }

    /// The read discipline of §5.1: project the document this read just served to the head it
    /// served, through the tenant's warmed store (compass D11).
    ///
    /// The head is already known here, so this is the one place a repository may be named for a
    /// read: an id no head names never reaches it, and an absent leaf is never opened. Nothing is
    /// swallowed: the served bytes are authoritative for the body, not for the projection, and a
    /// persistent refusal, a lost fence or a `desync` does not heal on retry. Lag alone is not a
    /// failure — the walk applies it here — so only what could not be ensured surfaces.
    ///
    /// The walk answers every `(document, version)` it advanced, and refreshes nothing itself:
    /// the advance is the derived refresh's trigger (compass D16, §5.2), but the refresh hangs
    /// off the whole read — after the source's own rebuild has classified it — so a binding that
    /// names the source as its own target never refreshes against shapes nobody stored yet.
    async fn projected(
        &self,
        admitted: &Admitted,
        collection: &str,
        entry_id: &str,
    ) -> SpokeResult<Vec<(DocumentRef, u64)>> {
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return SpokeResult::Ok(Vec::new());
        }
        let store = match self.tenant_store(admitted).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = document(collection, entry_id);
        match catchup::catch_up(
            &admitted.authority.connection,
            store.as_ref(),
            store.services(),
            &document,
        )
        .await
        {
            SpokeResult::Ok(CatchUpOutcome::Applied { advanced }) => SpokeResult::Ok(advanced),
            SpokeResult::Ok(CatchUpOutcome::Desync {
                cursor_commit,
                head_commit,
            }) => desync(collection, entry_id, &cursor_commit, head_commit.as_deref()),
            SpokeResult::Ok(_) => SpokeResult::Ok(Vec::new()),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// §5.2's second path: the served by-id read of a source recomputes its findings through the
    /// full rebuild, after ensuring every bound target through the core catch-up.
    ///
    /// `advanced` is the walk's own advance, and every version an ensure applies lands in the
    /// tally too: one list — the union this read owes a refresh for. The order is by dependency:
    /// the source's rebuild runs first (every legal anchor classifies, and the shapes it uses are
    /// stored), then one refresh patches every source bound to the advanced targets, self
    /// included. A target whose cursor is off its chain refuses the read — the same
    /// `projection_desync` the single walk answers — and an anchor that still cannot be
    /// classified refuses it with the anchor named (D25).
    ///
    /// Once an ensure has advanced anything, the refresh runs on **every** exit path: the
    /// target's advance is committed whether or not the rebuild succeeds, and the other sources
    /// bound to that target must be patched before this read gives up — otherwise the retry
    /// would find the target `Current` and never refresh them.
    ///
    /// **Nothing here drops a refresh's own failure.** A refresh that refuses after the advance is
    /// committed answers with its own refusal, because that is the failure an operator can repair
    /// (`evidence_unclassifiable` names the anchors; a source read or a rebuild restores them) and
    /// the ensure's is the refusal the retry must replay. Only then does the ensure's own refusal,
    /// if one ended the walk, become the answer.
    async fn findings(
        &self,
        admitted: &Admitted,
        collection: &str,
        entry_id: &str,
        advanced: Vec<(DocumentRef, u64)>,
    ) -> SpokeResult<()> {
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return SpokeResult::Ok(());
        }
        let store = match self.tenant_store(admitted).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let source = document(collection, entry_id);
        let connection = admitted.authority.connection.clone();
        let advanced_tally = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ensure = |target: &DocumentRef| {
            let store = Arc::clone(&store);
            let connection = connection.clone();
            let target = target.clone();
            let advanced = Arc::clone(&advanced_tally);
            async move {
                match catchup::catch_up(&connection, store.as_ref(), store.services(), &target)
                    .await
                {
                    SpokeResult::Ok(CatchUpOutcome::Applied { advanced: moved }) => {
                        advanced
                            .lock()
                            .expect("the ensured advance tally")
                            .extend(moved);
                        SpokeResult::Ok(())
                    }
                    SpokeResult::Ok(CatchUpOutcome::Desync {
                        cursor_commit,
                        head_commit,
                    }) => desync(
                        &target.collection,
                        &target.entry_id,
                        &cursor_commit,
                        head_commit.as_deref(),
                    ),
                    SpokeResult::Ok(_) => SpokeResult::Ok(()),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
        };
        let shape_of = |document: &DocumentRef, version: u64| {
            let connection = connection.clone();
            let document = document.clone();
            async move { evidence::projected_shape(&connection, &document, version).await }
        };
        let ensured =
            match evidence::ensure_targets(&connection, store.as_ref(), &source, ensure).await {
                SpokeResult::Ok(ensured) => ensured,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        // The tally is taken whatever happened to the walk: every advance in it is committed, and
        // the refresh below is the only thing that pays for them.
        let mut ensured_advances = advanced;
        ensured_advances.extend(std::mem::take(
            &mut *advanced_tally.lock().expect("the ensured advance tally"),
        ));
        // The rebuild first — its stored shapes are what the refresh reads — then the union
        // refresh, on every exit path past this point: an ensured advance is committed whatever
        // this read answers, and only the refresh can repair the sources bound to it.
        let rebuilt =
            evidence::rebuild(&connection, store.as_ref(), &source, &ensured.records).await;
        let rebuild_refusal = match rebuilt {
            SpokeResult::Ok(rebuild) => unclassifiable(rebuild.unclassifiable.iter()),
            SpokeResult::Reject(reject) => Some(reject),
        };
        match refresh_union(&connection, store.as_ref(), &ensured_advances, shape_of).await {
            // The refresh's own failure is reported, never masked by the refusal it was paying
            // for: its named anchors are the state an operator repairs, and the ensure's refusal
            // replays on the next read of this source.
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            SpokeResult::Ok(()) => {}
        }
        match rebuild_refusal.or(ensured.refused) {
            Some(reject) => SpokeResult::Reject(reject),
            None => SpokeResult::Ok(()),
        }
    }

    /// The search discipline of §5.2, pure-read: confirm the collection's projection is current
    /// with its published heads and refuse a stale one instead of writing. Publication and explicit
    /// recovery (`catch_up_and_refresh`, `rebuild`) own the catch-up and the derived refresh.
    ///
    /// A `Desync` is carried inside the seam's successful answer, one document at a time (§2.2), so
    /// the caller has to read it: a document whose projection is off its head chain must not leave
    /// the read succeeding, or its stale rows rank under the current identity. Refusing the read is
    /// the whole answer here — this face has no ranking surface yet to exclude one document from —
    /// and it names the document and both commits. A collection with no head is an empty
    /// inventory, not a failure.
    async fn ensured(&self, admitted: &Admitted, collection: &str) -> SpokeResult<()> {
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            let Some(repos) = self.repos.as_ref() else {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    "the served face was built over a document-store cache of another authority root",
                    None,
                );
            };
            let view = match repos.for_tenant_read_only(&admitted.authority.tenant).await {
                SpokeResult::Ok(view) => view,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            return Self::verify_collection_freshness_read_only(
                &admitted.authority.connection,
                view.as_deref(),
                collection,
            )
            .await;
        }
        let store = match self.tenant_store(admitted).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        Self::ensure_collection(&admitted.authority.connection, store.as_ref(), collection).await
    }

    /// Read-only freshness check for one collection under a non-`ReadWrite` access mode: no
    /// pending derived refresh for the collection, and every cursor row's head, compiler and
    /// projection classify `Current`. Brand-new heads are not enumerated: this mode reads the
    /// projection tables, so a head with no cursor is not visible to the read anyway.
    pub(crate) async fn verify_collection_freshness_read_only(
        connection: &mindcore_sqlite::ConnectionHandle,
        view: Option<&crate::knowledge::store::ReadOnlyStore>,
        collection: &str,
    ) -> SpokeResult<()> {
        if let SpokeResult::Reject(reject) = ensure_no_pending_refresh(connection, collection).await
        {
            return SpokeResult::Reject(reject);
        }
        let cursors = match read_collection_cursors(connection, collection).await {
            SpokeResult::Ok(cursors) => cursors,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for (entry_id, cursor) in &cursors {
            let key = document(collection, entry_id);
            let head = match view {
                Some(view) => match view.document_head(&key) {
                    Ok(head) => head,
                    Err(error) => return chain_refusal(error),
                },
                None => None,
            };
            let Some(head) = head else {
                return desync(collection, entry_id, &cursor.commit, None);
            };
            if cursor.compiler != crate::knowledge::VERSION {
                return lag(collection, entry_id, Some(cursor.version), head.version);
            }
            let chain = match view {
                Some(view) => match view.changes(&key) {
                    Ok(chain) => chain,
                    Err(KnowledgeError::NotFound(_)) => Vec::new(),
                    Err(error) => return chain_refusal(error),
                },
                None => Vec::new(),
            };
            match crate::knowledge::projection::classify(Some(&classified(cursor)), &chain) {
                crate::knowledge::projection::Classification::Current => {}
                crate::knowledge::projection::Classification::Desync {
                    cursor_commit,
                    head_commit,
                } => return desync(collection, entry_id, &cursor_commit, head_commit.as_deref()),
                crate::knowledge::projection::Classification::Lag
                | crate::knowledge::projection::Classification::Adoption
                | crate::knowledge::projection::Classification::Reindex
                | crate::knowledge::projection::Classification::Nothing => {
                    return lag(collection, entry_id, Some(cursor.version), head.version)
                }
            }
        }
        SpokeResult::Ok(())
    }

    /// Pure-read freshness check for a tenant collection: confirm every published head's
    /// projection is `Current` and no derived refresh is owed, writing nothing. Publication and
    /// explicit recovery own the catch-up ([`catch_up_and_refresh`], `rebuild`).
    pub async fn ensure_collection(
        connection: &mindcore_sqlite::ConnectionHandle,
        store: &crate::knowledge::store::GitDocumentStore,
        collection: &str,
    ) -> SpokeResult<()> {
        if let SpokeResult::Reject(reject) = ensure_no_pending_refresh(connection, collection).await
        {
            return SpokeResult::Reject(reject);
        }
        let name = collection.to_owned();
        let heads = match super::entry::git_job(store, move |store| store.heads(&name)).await {
            Ok(Ok(heads)) => heads,
            Ok(Err(error)) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("the head inventory of {collection} could not be listed: {error}"),
                    None,
                );
            }
            Err(reject) => return SpokeResult::Reject(reject),
        };
        for head in &heads {
            let stored = match mindcore_sqlite::projection::read_cursor(
                connection,
                collection,
                &head.document.entry_id,
            )
            .await
            {
                SpokeResult::Ok(stored) => stored,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let chain = match store.changes(&head.document).await {
                Ok(chain) => chain,
                Err(KnowledgeError::NotFound(_)) => Vec::new(),
                Err(error) => return chain_refusal(error),
            };
            if let Some(cursor) = stored.as_ref() {
                if cursor.compiler != crate::knowledge::VERSION {
                    return lag(
                        collection,
                        &head.document.entry_id,
                        Some(cursor.version),
                        head.version,
                    );
                }
            }
            match crate::knowledge::projection::classify(
                stored.as_ref().map(classified).as_ref(),
                &chain,
            ) {
                crate::knowledge::projection::Classification::Current => {}
                crate::knowledge::projection::Classification::Desync {
                    cursor_commit,
                    head_commit,
                } => {
                    return desync(
                        collection,
                        &head.document.entry_id,
                        &cursor_commit,
                        head_commit.as_deref(),
                    )
                }
                crate::knowledge::projection::Classification::Lag
                | crate::knowledge::projection::Classification::Adoption
                | crate::knowledge::projection::Classification::Reindex
                | crate::knowledge::projection::Classification::Nothing => {
                    return lag(
                        collection,
                        &head.document.entry_id,
                        stored.as_ref().map(|cursor| cursor.version),
                        head.version,
                    )
                }
            }
        }
        SpokeResult::Ok(())
    }

    /// The I2 repair that follows a served head: `reserved → published`, in its own transaction.
    /// The proof is the head this read just observed, which is the strongest evidence there is;
    /// [`publish_claim`](mindcore_sqlite::entry::publish_claim) re-checks that the claim is still
    /// this request's own reservation, so a concurrent release or publish leaves it untouched and
    /// answers no error. A repair that cannot be written is not allowed to fail the read: the
    /// document is already served, and the next read repairs again.
    async fn repair(&self, admitted: &Admitted, claim: &Claim, collection: &str, entry_id: &str) {
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return;
        }
        let (Some(principal), Some(request)) =
            (claim.principal_id.as_deref(), claim.request_id.as_deref())
        else {
            return;
        };
        let target = ClaimTarget {
            collection,
            entry_id,
        };
        let _ = mindcore_sqlite::entry::publish_claim(
            &admitted.authority.connection,
            principal,
            request,
            &target,
        )
        .await;
    }
}

/// The served layered read's host admission port (`shared-knowledge-read-authority.md`): the
/// caller's live `knowledge_read` grant in the named Mind's space, through the same evaluation
/// every served face and the frame release transaction run — never a second copy of it — plus the
/// disclosure each document version answers to. A version is disclosed when its document sits in
/// the Mind's admitted read set at or ahead of the pinned version; anything else — a foreign
/// collection, an unregistered document, a version ahead of the head, a tombstoned head — answers
/// `NotFound`, exactly like an absent document, so hidden existence does not leak. The port holds
/// the caller the face admitted; `ReadScope` itself is routing data, never proof of authority.
pub struct SqliteReadAdmission {
    connection: mindcore_sqlite::ConnectionHandle,
    principal: String,
    /// The trusted host clock a frame bound; `None` evaluates each grant at the wall clock.
    clock: Option<Arc<dyn mindcore_spi::frame::FrameClock>>,
}

impl SqliteReadAdmission {
    /// The admission port for one admitted caller, over the tenant's authority pool.
    pub fn new(
        connection: mindcore_sqlite::ConnectionHandle,
        principal: impl Into<String>,
    ) -> Self {
        Self {
            connection,
            principal: principal.into(),
            clock: None,
        }
    }

    /// The same port bound to a trusted host clock: every grant it reads is evaluated at a fresh
    /// instant from `clock`, sampled at each authorization, so one admission cannot carry a stale
    /// instant across the anchors it resolves. A frame binds the clock it authorizes with.
    #[must_use]
    pub fn with_clock(mut self, clock: Arc<dyn mindcore_spi::frame::FrameClock>) -> Self {
        self.clock = Some(clock);
        self
    }

    fn authorization_time(&self) -> chrono::DateTime<Utc> {
        self.clock
            .as_ref()
            .map_or_else(Utc::now, |clock| clock.now())
    }

    /// The live grant and every named version's disclosure, read in one transaction: the decision
    /// sees one committed authority state, and the release check runs the same evaluation the
    /// admission did rather than a second copy of it. A version is disclosed when its collection is
    /// in the Mind's admitted read set, its own entry row is not retired or private to another
    /// viewpoint, and the projected head is at or ahead of it; anything else — a foreign
    /// collection, an unregistered document, a retired row, a private document of another owner, a
    /// version ahead of the head, a tombstoned head — answers `NotFound`, exactly like an absent
    /// document.
    async fn verify(&self, mind: &str, versions: &[DocumentVersion]) -> Result<(), KnowledgeError> {
        let mut lease = self
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| read_unavailable())?;
        if let SpokeResult::Reject(reject) = authorize_knowledge_at(
            &mut tx,
            &self.principal,
            &SpaceId::new(mind),
            &[KNOWLEDGE_READ],
            self.authorization_time(),
        )
        .await
        {
            let _ = tx.rollback().await;
            return Err(read_refusal(reject));
        }
        let collections = match admitted_collections_in(&mut tx, mind).await {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return Err(read_refusal(reject));
            }
        };
        for version in versions {
            if !collections.contains(&version.document.collection) {
                let _ = tx.rollback().await;
                return Err(KnowledgeError::NotFound(document_label(&version.document)));
            }
            let head = match disclosed_head_in(
                &mut tx,
                &version.document.collection,
                &version.document.entry_id,
                &self.principal,
            )
            .await
            {
                SpokeResult::Ok(head) => head,
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return Err(read_refusal(reject));
                }
            };
            match head {
                Some(head) if head >= version.version => {}
                _ => {
                    let _ = tx.rollback().await;
                    return Err(KnowledgeError::NotFound(document_label(&version.document)));
                }
            }
        }
        tx.commit().await.map_err(|_| read_unavailable())
    }

    /// The frame release checkpoint: re-derive the Mind's admitted read set on live authority in
    /// one transaction — the caller's `knowledge_read` grant at `now` and every collection that
    /// grant names — and require the frame's own `collection` to still be in it. A grant
    /// revoked, expired or narrowed between admission and release refuses here, and a collection
    /// that left the re-derived set answers `NotFound`, exactly like an absent document. It is
    /// the evaluation [`Self::verify`] runs, without a version list to disclose.
    pub async fn release(
        &self,
        mind: &str,
        collection: &str,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<(), KnowledgeError> {
        let mut lease = self
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| read_unavailable())?;
        if let SpokeResult::Reject(reject) = authorize_knowledge_at(
            &mut tx,
            &self.principal,
            &SpaceId::new(mind),
            &[KNOWLEDGE_READ],
            now,
        )
        .await
        {
            let _ = tx.rollback().await;
            return Err(read_refusal(reject));
        }
        let collections = match admitted_collections_in(&mut tx, mind).await {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return Err(read_refusal(reject));
            }
        };
        if !collections.iter().any(|admitted| admitted == collection) {
            let _ = tx.rollback().await;
            return Err(KnowledgeError::NotFound(collection.to_owned()));
        }
        tx.commit().await.map_err(|_| read_unavailable())
    }
}

/// The diagnostic spelling of an address. Never a key and never an existence signal: a refusal
/// for a hidden item and one for an absent item print the same words.
fn document_label(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

/// The served face's fixed storage text: a driver message names local tables and columns and never
/// reaches a peer.
fn read_unavailable() -> KnowledgeError {
    KnowledgeError::ProviderFailed("knowledge storage is unavailable".to_owned())
}

/// The one answer an admission failure gives the layer: an uncovered caller is a capability
/// refusal (`knowledge_read`), and any other reject is the provider's fixed text. Nothing names the
/// caller, the space, the row it declined or the storage that failed.
fn read_refusal(reject: SpokeReject) -> KnowledgeError {
    if reject.code == SpokeRejectCode::NotAuthorized {
        KnowledgeError::CapabilityUnavailable(KNOWLEDGE_READ)
    } else {
        read_unavailable()
    }
}

impl SqliteReadAdmission {
    /// The admitted candidate set at an explicit trusted instant: the same one-transaction
    /// evaluation as [`ReadAdmission::candidates`], with the caller's grant read at `now`. A frame
    /// admission passes the host clock it authorized at, never the wall clock.
    pub async fn candidates_at(
        &self,
        scope: &ReadScope,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Vec<DocumentVersion>, KnowledgeError> {
        let mut lease = self
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| read_unavailable())?;
        if let SpokeResult::Reject(reject) = authorize_knowledge_at(
            &mut tx,
            &self.principal,
            &SpaceId::new(scope.mind.as_str()),
            &[KNOWLEDGE_READ],
            now,
        )
        .await
        {
            let _ = tx.rollback().await;
            return Err(read_refusal(reject));
        }
        let collections = match admitted_collections_in(&mut tx, &scope.mind).await {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return Err(read_refusal(reject));
            }
        };
        match candidate_versions_in(&mut tx, &collections, &self.principal).await {
            SpokeResult::Ok(candidates) => {
                tx.commit().await.map_err(|_| read_unavailable())?;
                Ok(candidates)
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                Err(read_refusal(reject))
            }
        }
    }
}

impl SqliteReadAdmission {
    /// The admitted direct children of one container, in one transaction with the projection reads
    /// that follow: the target-container boundary and page keyset are in the candidate query, so a
    /// page loads only rows under the requested container instead of the whole admitted set.
    pub async fn candidates_under_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        scope: &ReadScope,
        path: &str,
        after: Option<(&str, &str)>,
        limit: Option<i64>,
    ) -> Result<Vec<DocumentVersion>, KnowledgeError> {
        if let SpokeResult::Reject(reject) = authorize_knowledge_at(
            tx,
            &self.principal,
            &SpaceId::new(scope.mind.as_str()),
            &[KNOWLEDGE_READ],
            Utc::now(),
        )
        .await
        {
            return Err(read_refusal(reject));
        }
        let collections = match admitted_collections_in(tx, &scope.mind).await {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => return Err(read_refusal(reject)),
        };
        if !collections
            .iter()
            .any(|collection| collection == &scope.collection)
        {
            return Ok(Vec::new());
        }
        match candidate_versions_in_container(
            tx,
            &scope.collection,
            &self.principal,
            path,
            after,
            limit,
        )
        .await
        {
            SpokeResult::Ok(candidates) => Ok(candidates),
            SpokeResult::Reject(reject) => Err(read_refusal(reject)),
        }
    }
}

#[async_trait]
impl ReadAdmission for SqliteReadAdmission {
    async fn admit(&self, scope: &ReadScope, target: ReadTarget<'_>) -> Result<(), KnowledgeError> {
        match target {
            ReadTarget::Discovery => self.verify(&scope.mind, &[]).await,
            ReadTarget::Version(version) => {
                self.verify(&scope.mind, std::slice::from_ref(version))
                    .await
            }
        }
    }

    /// The admitted candidate set before any provider read: the Mind's own collection and only
    /// its explicitly granted shared containers, at their projected heads. Post-filtering of an
    /// already-ranked result is not a substitute for this set (`knowledge-layered-read-contract.md`).
    /// The grant, the collections and every disclosed head are read in one transaction, so the set
    /// is one committed authority state; the ranking boundary re-derives it and refuses a set that
    /// moved.
    async fn candidates(&self, scope: &ReadScope) -> Result<Vec<DocumentVersion>, KnowledgeError> {
        self.candidates_at(scope, self.authorization_time()).await
    }
}

/// Candidate sections one admitted set may rank: the rows whose cursor agrees with the document
/// row beside them and whose index rows are ready, retrieval's own visibility predicate. The
/// statement is bound to one collection and to the caller's pinned `(entry, version)` pairs, so a
/// hidden or unpinned document's rows are never read — not read and then filtered. A document
/// whose projection lags or whose cursor names another commit contributes no row at all.
const ADMITTED_SECTIONS: &str = "\
SELECT s.entry_id, s.section_id, s.kind, s.byte_start, s.byte_end, s.span_digest, d.version, \
       d.commit_sha, c.compiler_version, c.rebuild_seq, si.tokens \
FROM sections s \
JOIN section_index si \
  ON si.collection = s.collection AND si.entry_id = s.entry_id \
 AND si.section_id = s.section_id \
JOIN documents d ON d.collection = s.collection AND d.entry_id = s.entry_id \
JOIN projection_cursors c ON c.collection = s.collection AND c.entry_id = s.entry_id \
JOIN json_each(?2) AS pin \
  ON json_extract(pin.value, '$[0]') = s.entry_id \
 AND json_extract(pin.value, '$[1]') = d.version \
WHERE s.collection = ?1 \
  AND c.index_ready = 1 \
  AND c.projected_version = d.version \
  AND c.projected_commit = d.commit_sha \
  AND c.compiler_version = d.compiler \
ORDER BY s.entry_id, s.byte_start, s.section_id";

/// One section of one pinned candidate: the handle facts the ranking step needs after the
/// provider has ranked the set.
struct SectionFact {
    section_id: String,
    version: u64,
    byte_start: i64,
    byte_end: i64,
    span_digest: String,
}

/// The product read binding over the S5 projection rows and the Git store: view and hydration
/// semantics stay the memory binding's (one read path), and the projection adds the only thing
/// the in-crate seam lacked — a search that ranks **only** the admitted candidate set and applies
/// `limit` inside the provider, through the one product ranking channel.
///
/// The candidate set arrives from the admission port before this runs; a version the projection
/// does not hold at exactly the pinned head contributes no row and takes no rank slot, and a
/// ranking answer is refused unless it names admitted versions only. Deterministic throughout:
/// the same rows, the same query and the same limit give the same order in any process, on any
/// host.
pub struct ProjectionReadBinding {
    memory: MemoryReadBinding,
    connection: mindcore_sqlite::ConnectionHandle,
}

impl ProjectionReadBinding {
    /// The binding over one tenant's Git store and its authority pool.
    pub fn new(
        connection: mindcore_sqlite::ConnectionHandle,
        documents: Arc<dyn DocumentStore>,
    ) -> Self {
        Self {
            memory: MemoryReadBinding::new(documents, Arc::new(CanonicalCompiler)),
            connection,
        }
    }

    /// One collection's admitted sections for the pinned versions: the sections the provider may
    /// see, the handle facts they map back to, and a digest of every value ranking reads — the
    /// pinned version, the commit, the compiler stamp, the document's monotonic rebuild stamp, the
    /// section kind (retrieval drops reserved hard-rule kinds before scoring), the tokens and the
    /// span. Two passes that agree on the digest read a projection state between which no rebuild
    /// committed, and a rebuild is the only writer of these rows, so the ranking statement ranked
    /// exactly the rows both passes saw.
    async fn admitted_sections(
        &self,
        collection: &str,
        pinned: &[(&str, u64)],
    ) -> Result<AdmittedSections, KnowledgeError> {
        use sqlx::Row;

        let mut sections = AdmittedSections {
            visible: VisibleSet::new(),
            facts: std::collections::HashMap::new(),
            digest: String::new(),
        };
        if pinned.is_empty() {
            return Ok(sections);
        }
        let pairs = serde_json::to_string(pinned)
            .map_err(|_| KnowledgeError::ProviderFailed("the pinned set".into()))?;
        let mut lease = self
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let rows = sqlx::query(ADMITTED_SECTIONS)
            .bind(collection)
            .bind(&pairs)
            .fetch_all(&mut *lease)
            .await
            .map_err(|_| read_unavailable())?;
        let mut canonical = String::new();
        for row in &rows {
            let entry_id: String = row.get("entry_id");
            // The version the statement matched, not an entry-keyed lookup: the pair is what the
            // statement bound, so two pinned versions of one entry never collapse into one.
            let version = row.get::<i64, _>("version").max(0) as u64;
            let section_id: String = row.get("section_id");
            let kind: String = row.get("kind");
            let commit: String = row.get("commit_sha");
            let compiler: String = row.get("compiler_version");
            let rebuild_seq: i64 = row.get("rebuild_seq");
            let tokens: String = row.get("tokens");
            let byte_start: i64 = row.get("byte_start");
            let byte_end: i64 = row.get("byte_end");
            let span_digest: String = row.get("span_digest");
            canonical.push_str(&format!(
                "{entry_id}\u{1f}{section_id}\u{1f}{kind}\u{1f}{version}\u{1f}{commit}\
                 \u{1f}{compiler}\u{1f}{rebuild_seq}\u{1f}{byte_start}\u{1f}{byte_end}\
                 \u{1f}{span_digest}\u{1f}{tokens}\n"
            ));
            sections.visible.admit(entry_id.clone(), section_id.clone());
            sections.facts.insert(
                (entry_id, section_id.clone()),
                SectionFact {
                    section_id,
                    version,
                    byte_start,
                    byte_end,
                    span_digest,
                },
            );
        }
        sections.digest = blake3::hash(canonical.as_bytes()).to_hex()[..32].to_string();
        Ok(sections)
    }

    /// Rank only the admitted candidate sections, through the product ranking channel, and map
    /// the fused order back to pinned handles. Each candidate collection is read on its own
    /// binding, so a collection outside the set is never queried; the per-collection fused orders
    /// merge deterministically: score descending, then collection, entry and section id.
    ///
    /// The rows the ranking channel reads and the spans this answer carries must be one projection
    /// state. SQLite gives one statement one state, so the facts pass is repeated after ranking and
    /// the read is refused (`ViewStale`) unless both passes saw the same versions, tokens and
    /// spans: a reprojection between them never scores one version's tokens under another
    /// version's handle.
    async fn admitted_search(
        &self,
        candidates: &[DocumentVersion],
        query: &str,
        vector: Option<&VectorQuery>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        // One query per collection, not one per pinned document, and each statement binds only
        // the pinned `(entry, version)` pairs it may rank.
        let mut pinned: std::collections::BTreeMap<&str, Vec<(&str, u64)>> =
            std::collections::BTreeMap::new();
        for candidate in candidates {
            pinned
                .entry(candidate.document.collection.as_str())
                .or_default()
                .push((candidate.document.entry_id.as_str(), candidate.version));
        }
        for entries in pinned.values_mut() {
            entries.sort();
        }
        let mut sets: std::collections::BTreeMap<String, AdmittedSections> =
            std::collections::BTreeMap::new();
        for (collection, entries) in &pinned {
            let sections = self.admitted_sections(collection, entries).await?;
            sets.insert((*collection).to_owned(), sections);
        }
        // Test-only: a unit test mutates the projection here, between the pass that was ranked and
        // the ranking read.
        #[cfg(test)]
        if let Some((arrived, pauses)) = ranking_probe() {
            let _ = arrived.send(());
            pauses[0].notified().await;
        }

        let retrieval = SqliteRetrieval::new(self.connection.clone());
        let mut ranked: Vec<(f64, String, String, String)> = Vec::new();
        for (collection, sections) in &sets {
            let input = RetrievalInput {
                text: query.to_owned(),
                query: vector.cloned(),
                // The caller's limit is the provider's cap; nothing outside the admitted set is
                // ranked first, so post-filtering never rescues a hidden candidate.
                k: limit,
                per_document_cap: usize::MAX,
                visible: sections.visible.clone(),
            };
            // The statement is bound to the admitted pairs: a section outside the set is never
            // read, so it cannot move the statistics, take a cap slot or load a vector.
            let response: RetrievalResponse = match retrieval
                .search_admitted(collection, &input, &pinned[collection.as_str()])
                .await
            {
                SpokeResult::Ok(response) => response,
                SpokeResult::Reject(reject) => return Err(read_refusal(reject)),
            };
            for candidate in response.candidates {
                ranked.push((
                    candidate.score,
                    collection.clone(),
                    candidate.entry_id,
                    candidate.section_id,
                ));
            }
        }
        // Test-only: a unit test mutates the projection here, between the ranking read and the
        // pass that witnesses it.
        #[cfg(test)]
        if let Some((arrived, pauses)) = ranking_probe() {
            let _ = arrived.send(());
            pauses[1].notified().await;
        }
        for (collection, entries) in &pinned {
            let again = self.admitted_sections(collection, entries).await?;
            if again.digest != sets[*collection].digest {
                // The projection moved under the ranking read: the answer would mix two states.
                return Err(KnowledgeError::ViewStale);
            }
        }
        ranked.sort_by(|left, right| {
            right
                .0
                .total_cmp(&left.0)
                .then_with(|| (&left.1, &left.2, &left.3).cmp(&(&right.1, &right.2, &right.3)))
        });
        ranked.truncate(limit);
        let hits = ranked
            .into_iter()
            .map(|(score, collection, entry_id, section_id)| {
                let facts = &sets[&collection].facts;
                let fact = &facts[&(entry_id.clone(), section_id.clone())];
                SearchHit {
                    handle: SectionHandle {
                        document: DocumentRef {
                            collection,
                            entry_id,
                        },
                        version: fact.version,
                        section: fact.section_id.clone(),
                        span: fact.byte_start.max(0) as usize..fact.byte_end.max(0) as usize,
                        span_digest: fact.span_digest.clone(),
                    },
                    score,
                }
            })
            .collect();
        Ok(hits)
    }
}

/// One collection's admitted sections as one facts pass returned them.
struct AdmittedSections {
    visible: VisibleSet,
    facts: std::collections::HashMap<(String, String), SectionFact>,
    /// BLAKE3-128 of every ordered row's ranked inputs; equal digests mean equal projection state.
    digest: String,
}

/// Test-only: the two pauses of a ranked read — after the facts pass and after the ranking read.
/// Each mutation completes before its `notify_one`, so the ranking read always sees the first
/// mutation committed and the witnessing pass always sees the second. `notify_one` before
/// `notified()` stores a permit, so the search can never miss a release and the test never starts
/// a mutation before the search arrived.
#[cfg(test)]
type RankingProbe = (
    tokio::sync::mpsc::UnboundedSender<()>,
    [Arc<tokio::sync::Notify>; 2],
);

#[cfg(test)]
tokio::task_local! {
    static RANKING_PAUSE: RankingProbe;
}

/// Test-only: the pause between the pinned outline statement and its pinned-bytes fallback.
#[cfg(test)]
type OutlineProbe = (
    tokio::sync::mpsc::UnboundedSender<()>,
    Arc<tokio::sync::Notify>,
);

#[cfg(test)]
tokio::task_local! {
    static OUTLINE_PAUSE: OutlineProbe;
}

#[cfg(test)]
fn outline_probe() -> Option<OutlineProbe> {
    OUTLINE_PAUSE.try_with(Clone::clone).ok()
}

#[cfg(test)]
fn ranking_probe() -> Option<RankingProbe> {
    RANKING_PAUSE.try_with(Clone::clone).ok()
}

/// The named refusal of a layer this served read does not carry: an unsupported surface answers
/// its own capability, never an empty result a caller would trust as "nothing here".
fn unserved<T>(capability: &'static str) -> Result<T, KnowledgeError> {
    Err(KnowledgeError::CapabilityUnavailable(capability))
}

#[async_trait]
impl ReadBinding for ProjectionReadBinding {
    fn read_capabilities(&self) -> ReadCapabilities {
        ReadCapabilities {
            search: true,
            hydrate: true,
            // No anchor store, drift evidence or container surface is part of this read
            // (`knowledge-layered-read-contract.md`); the capabilities say so, and the operations
            // refuse by name instead of answering empty reads a caller would trust.
            anchored: false,
            findings: false,
        }
    }

    async fn ensure_view(
        &self,
        scope: &ReadScope,
        version: &DocumentVersion,
    ) -> Result<CurrentView, KnowledgeError> {
        self.memory.ensure_view(scope, version).await
    }

    async fn revalidate(&self, view: &CurrentView) -> Result<(), KnowledgeError> {
        self.memory.revalidate(view).await
    }

    async fn search(
        &self,
        _scope: &ReadScope,
        candidates: &[DocumentVersion],
        query: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        self.admitted_search(candidates, query, None, limit).await
    }

    async fn search_with_vector(
        &self,
        _scope: &ReadScope,
        candidates: &[DocumentVersion],
        query: &str,
        vector: Option<&VectorQuery>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        self.admitted_search(candidates, query, vector, limit).await
    }

    async fn hydrate(
        &self,
        scope: &ReadScope,
        handle: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError> {
        // Pinned: the store's bytes at the handle's own version, verified against the span and
        // digest. No head is read, so the answer never carries `ViewStale`.
        self.memory.hydrate(scope, handle).await
    }

    async fn anchored(
        &self,
        _scope: &ReadScope,
        _handle: &SectionHandle,
    ) -> Result<Vec<AnchoredEntry>, KnowledgeError> {
        unserved("knowledge.read.anchored")
    }

    async fn findings(
        &self,
        _scope: &ReadScope,
        _version: &DocumentVersion,
    ) -> Result<Vec<Finding>, KnowledgeError> {
        unserved("knowledge.read.findings")
    }
}

/// The declared L1 byte budget (`B_L1` in the layer contract). An answer stops before the entry
/// that would exceed it and names the continuation, so no document is refused for its size.
pub const B_L1: usize = 4096;

/// The node kinds a layer answer names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeKind {
    Collection,
    Document,
}

/// One L0 card: the document-level view a caller budgets from. Declared metadata only — no body
/// prose, no token set and no projection column.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct L0Card {
    pub node_kind: NodeKind,
    pub collection: String,
    pub entry_id: String,
    pub canonical_path: String,
    pub title: String,
    /// The compiler's declared document kind, when it declares one.
    pub kind: Option<String>,
    /// The compiler's declared tags, in declaration order.
    pub tags: Vec<String>,
    pub summary: String,
    pub version: u64,
    pub sections: u64,
    /// The pinned version's own byte length.
    pub size: u64,
}

/// One admitted child of a container: bounded navigation, never a child body.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ContainerChild {
    pub node_kind: NodeKind,
    pub entry_id: String,
    pub canonical_path: String,
    pub kind: Option<String>,
    pub version: u64,
}

/// The L0 card of a container node, derived from its admitted direct children — never a stored
/// descriptor (`derived-views-and-review.md` §2.1, §2.2).
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ContainerCard {
    pub node_kind: NodeKind,
    pub canonical_path: String,
    /// The path without its last segment; `None` for a top-level container.
    pub parent: Option<String>,
    /// The path's last segment.
    pub name: String,
    pub depth: usize,
    /// The derivation's deterministic summary of the visible children.
    pub summary: String,
    /// The kind the children agree on, when they agree on one.
    pub kind: Option<String>,
    /// The number of direct children this card was derived from.
    pub children: u64,
}

/// A container continuation: both ordering fields, so two children sharing a canonical path are
/// never skipped by a page boundary.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ContainerCursor {
    pub canonical_path: String,
    pub entry_id: String,
}

/// One container L1 answer: the derived card, its direct children in `(canonical_path, entry_id)`
/// order under the byte budget, and the continuation past the last emitted child.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct ContainerView {
    pub card: ContainerCard,
    pub children: Vec<ContainerChild>,
    pub truncated: bool,
    /// Children this answer did not carry; each is reachable through the continuation.
    pub omitted: usize,
    pub continuation: Option<ContainerCursor>,
}

/// One document L1 outline entry: the section's coordinates and its complete pinned handle, so a
/// caller holding only this answer can hydrate the section.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OutlineEntry {
    pub section_id: String,
    pub kind: String,
    pub title: String,
    /// The section's index in position order, the continuation's unit.
    pub position: usize,
    pub byte_start: u64,
    pub byte_end: u64,
    pub byte_size: u64,
    pub span_digest: String,
    pub handle: SectionHandle,
}

/// The fixed descriptor an outline answers when the next entry alone cannot fit the budget: the
/// entry is skipped, its handle is the only place its bytes can be fetched, and the continuation
/// advances past it, so no later section is lost.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OversizedEntry {
    pub entry_id: String,
    pub kind: String,
    pub byte_size: u64,
    pub oversized: bool,
    pub handle: SectionHandle,
}

/// One section of the requested pinned version, from the projection or from the compiled blob.
struct PinnedSection {
    section_id: String,
    kind: String,
    title: String,
    byte_start: u64,
    byte_end: u64,
    span_digest: String,
}

/// One document L1 answer: the entries that fit, the omitted count and where to resume.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct OutlineView {
    pub sections: Vec<OutlineEntry>,
    pub oversized: Option<OversizedEntry>,
    pub truncated: bool,
    pub omitted: usize,
    /// The position the next call starts at, after the last emitted or skipped entry.
    pub continuation: Option<usize>,
    /// The pinned version's own metadata when the projection no longer holds it: the section rows
    /// are then compiled from the pin's bytes, and the enclosing item must describe that version,
    /// not the head card. Internal to a served answer; the item carries the fields.
    #[serde(skip)]
    pub document: Option<OutlineDocument>,
}

/// The version metadata compiled from a pinned document's bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutlineDocument {
    pub canonical_name: String,
    pub summary: String,
    pub tags: Vec<String>,
}

/// L0 cards for one collection, bound to the caller's admitted `(entry, version)` pairs.
const L0_CARDS: &str = "\
SELECT d.entry_id, d.path, d.version, d.section_count, i.title, i.summary, i.kind, i.tags, \
       i.byte_size, i.tokens \
FROM documents d \
JOIN document_index i ON i.collection = d.collection AND i.entry_id = d.entry_id \
JOIN json_each(?2) AS pin \
  ON json_extract(pin.value, '$[0]') = d.entry_id \
 AND json_extract(pin.value, '$[1]') = d.version \
WHERE d.collection = ?1";

/// The page rows for one candidate window. The candidate query already selected the target
/// container's admitted direct children after the keyset and limited the window, so this read only
/// orders those pins for the answer.
const CONTAINER_PAGE: &str = "\
SELECT d.entry_id, d.path, d.version, i.kind \
FROM documents d \
JOIN document_index i ON i.collection = d.collection AND i.entry_id = d.entry_id \
JOIN json_each(?2) AS pin \
  ON json_extract(pin.value, '$[0]') = d.entry_id \
 AND json_extract(pin.value, '$[1]') = d.version \
WHERE d.collection = ?1 \
ORDER BY d.path, d.entry_id";

/// The kind declarations of the target container's admitted direct children: one row per distinct
/// non-null kind.
const CONTAINER_KINDS: &str = "\
SELECT i.kind, COUNT(*) AS n \
FROM documents d \
JOIN document_index i ON i.collection = d.collection AND i.entry_id = d.entry_id \
JOIN json_each(?2) AS pin \
  ON json_extract(pin.value, '$[0]') = d.entry_id \
 AND json_extract(pin.value, '$[1]') = d.version \
WHERE d.collection = ?1 AND i.kind IS NOT NULL \
GROUP BY i.kind";

/// One page's fetch window: enough rows to let the byte budget choose a prefix, never the whole
/// collection.
const CONTAINER_WINDOW: usize = 32;

/// One document's projected sections in position order. The version decision is a separate read
/// in the same transaction, so the two see one snapshot; a caller outside that transaction would
/// mix a newer projection's rows under the old pin.
const OUTLINE_SECTIONS: &str = "\
SELECT section_id, kind, title, byte_start, byte_end, span_digest \
FROM sections \
WHERE collection = ?1 AND entry_id = ?2 \
ORDER BY byte_start, section_id";

/// The admitted pairs whose projection is not ready to serve a card: no cursor, a cursor that is
/// not ready, or one naming another version, commit or compiler. A layer refuses rather than
/// reading the migration's defaults; the owning catch-up reindexes the rows and the caller retries.
const PROJECTION_READY: &str = "\
SELECT COUNT(*) \
FROM documents d \
LEFT JOIN projection_cursors c \
  ON c.collection = d.collection AND c.entry_id = d.entry_id \
JOIN json_each(?2) AS pin \
  ON json_extract(pin.value, '$[0]') = d.entry_id \
 AND json_extract(pin.value, '$[1]') = d.version \
WHERE d.collection = ?1 \
  AND (c.entry_id IS NULL \
       OR c.index_ready = 0 \
       OR c.projected_version != d.version \
       OR c.projected_commit != d.commit_sha \
       OR c.compiler_version != d.compiler)";

/// The `(entry, version)` pairs as the JSON array the layer statements join against.
fn pinned_json(pairs: &[(String, u64)]) -> Result<String, KnowledgeError> {
    serde_json::to_string(pairs)
        .map_err(|_| KnowledgeError::ProviderFailed("the pinned set".into()))
}

/// The serialized length of one value, as the budget counts it.
fn encoded_len(value: &impl serde::Serialize) -> Result<usize, KnowledgeError> {
    serde_json::to_vec(value)
        .map(|bytes| bytes.len())
        .map_err(|_| KnowledgeError::ProviderFailed("a layer page".into()))
}

/// The largest entry prefix whose whole serialized page fits `budget`, fitted incrementally: each
/// entry is encoded once, and only the small envelope (card, flags, omitted count, continuation) is
/// re-encoded per candidate count — never the whole page. The empty page is measured first, so a
/// budget that cannot carry the envelope refuses even when no entry remains.
fn fit_prefix<V: serde::Serialize>(
    total: usize,
    budget: usize,
    envelope: impl Fn(usize) -> V,
    entry_len: impl Fn(usize) -> Result<usize, KnowledgeError>,
) -> Result<usize, KnowledgeError> {
    if encoded_len(&envelope(0))? > budget {
        return Err(budget_too_small());
    }
    let mut take = 0usize;
    let mut used = 0usize;
    while take < total {
        // A JSON array adds one separator after every entry but the first.
        let cost = entry_len(take)? + usize::from(take > 0);
        if encoded_len(&envelope(take + 1))? + used + cost > budget {
            break;
        }
        used += cost;
        take += 1;
    }
    Ok(take)
}

/// One window's decision: `Some(take)` when the byte budget or the data has decided the page,
/// `None` when another bounded window must be fetched. The caller never loads more than one window
/// past the decision.
fn page_step<V: serde::Serialize>(
    page_len: usize,
    remaining: usize,
    window: usize,
    budget: usize,
    envelope: impl Fn(usize) -> V,
    entry_len: impl Fn(usize) -> Result<usize, KnowledgeError>,
) -> Result<Option<usize>, KnowledgeError> {
    let fit = fit_prefix(page_len, budget, envelope, entry_len)?;
    if page_len >= remaining || fit < page_len || window < CONTAINER_WINDOW {
        Ok(Some(fit))
    } else {
        Ok(None)
    }
}

/// The refusal a caller's budget gives when even the smallest answer cannot fit it: the caller's
/// budget, never the document's size.
fn budget_too_small() -> KnowledgeError {
    KnowledgeError::InvalidDocument("LAYER_BUDGET_TOO_SMALL".to_owned())
}

/// The document-level lexical score of one card: how many distinct query terms its own index row
/// carries. L0 ranks from document-level rows, never from a section list or a row order.
///
/// Single-character CJK query terms match both standalone unigram keys and bigram keys containing
/// that ideograph, keeping query scoring aligned with the bigram projection index. All CJK
/// ideographs present in the document's token keys are indexed in one pass when needed so scoring
/// stays linear in `|V_d| + |Q|`.
fn document_score(tokens: &str, terms: &[String]) -> usize {
    if terms.is_empty() {
        return 0;
    }
    let Ok(positions) =
        serde_json::from_str::<std::collections::BTreeMap<String, Vec<usize>>>(tokens)
    else {
        return 0;
    };
    let has_single_cjk = terms
        .iter()
        .any(|term| mindcore_base::tokenize::is_single_cjk_term(term));
    let cjk_chars: Option<std::collections::BTreeSet<char>> = has_single_cjk.then(|| {
        let mut chars = std::collections::BTreeSet::new();
        for key in positions.keys() {
            for ch in key.chars() {
                if mindcore_base::tokenize::is_cjk_ideograph(ch) {
                    chars.insert(ch);
                }
            }
        }
        chars
    });
    terms
        .iter()
        .filter(|term| {
            if mindcore_base::tokenize::is_single_cjk_term(term) {
                term.chars()
                    .next()
                    .is_some_and(|ch| cjk_chars.as_ref().is_some_and(|set| set.contains(&ch)))
            } else {
                positions.contains_key(term.as_str())
            }
        })
        .count()
}

/// The query's distinct lowercase terms, capped at [`mindcore_base::tokenize::MAX_QUERY_TERMS`].
fn layer_terms(query: Option<&str>) -> Vec<String> {
    let mut terms = query
        .map(mindcore_base::tokenize::query_terms)
        .unwrap_or_default();
    terms.truncate(mindcore_base::tokenize::MAX_QUERY_TERMS);
    terms
}

/// The one assembled layered read a served face hands out: the projection-backed binding and the
/// caller's own admission port, wrapped in the SPI admission boundary. Every read through
/// [`ServedLayeredRead::reader`] is admitted first — discovery and per-version disclosure alike —
/// and the grant predicate is the same one the frame's release transaction re-runs, so a
/// revocation that lands between admission and release stops the frame there. The layer views
/// ([`Self::l0`], [`Self::container`], [`Self::outline`]) are admitted through the same port and
/// read the projection only: they never carry a body.
pub struct ServedLayeredRead {
    binding: ProjectionReadBinding,
    admission: SqliteReadAdmission,
    mind: String,
    /// The tenant's document store, for a pinned version the projection no longer holds.
    documents: Arc<dyn DocumentStore>,
    /// The host composition the tenant's store was opened with: the pinned compile runs on it.
    services: HostServices,
}

impl ServedLayeredRead {
    /// The admitted wrapper over the assembled pair.
    pub fn reader(&self) -> AdmittedReadBinding<'_> {
        AdmittedReadBinding {
            binding: &self.binding,
            admission: &self.admission,
        }
    }

    /// The routing scope naming the Mind and the collection a read addresses. It is an input to
    /// admission, never proof of it.
    pub fn scope(&self, collection: &str) -> ReadScope {
        ReadScope {
            mind: self.mind.clone(),
            collection: collection.to_owned(),
        }
    }

    /// The admitted search with an optional query embedding, through the shared
    /// [`AdmittedReadBinding::search_with_vector`] path: the same discovery, pinned candidate
    /// set, ranking and per-hit re-authorization as [`Self::reader`]'s search.
    pub async fn search_with_vector(
        &self,
        scope: Option<&ReadScope>,
        query: &str,
        vector: Option<&VectorQuery>,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        self.reader()
            .search_with_vector(scope, query, vector, limit)
            .await
    }

    /// The Mind's registered knowledge collection: the one collection a layer view addresses.
    /// A Mind the registry no longer names answers not-found, never an empty view.
    pub async fn registered_collection(&self) -> Result<String, KnowledgeError> {
        let mut lease = match self.binding.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return Err(read_unavailable()),
        };
        match mindcore_sqlite::minds::registered_collection(&mut *lease, &self.mind).await {
            SpokeResult::Ok(Some(collection)) => Ok(collection),
            SpokeResult::Ok(None) => Err(KnowledgeError::NotFound(self.mind.clone())),
            SpokeResult::Reject(_) => Err(read_unavailable()),
        }
    }

    /// Re-admit every version a frame carries, in one transaction: the primitive a release
    /// boundary calls with the complete version set it is about to release. A grant revoked,
    /// expired or narrowed since the read refuses here, and a version that left the read set,
    /// became undisclosed or moved behind its pinned head answers `NotFound`, exactly like an
    /// absent document. It reuses the reader's own evaluation, so the two cannot drift.
    ///
    /// The frame's release checkpoint is `mindcore_spi::frame::revalidate_release`, called from
    /// `mindcore_spi::frame::revalidate` after content, rules, memory and document heads; the
    /// runtime's `FrameSnapshot` implementation reaches the same live authority through
    /// [`SqliteReadAdmission::release`], which re-derives the Mind's read set for the frame's
    /// collection instead of a version list.
    pub async fn release(&self, frame: &[DocumentVersion]) -> Result<(), KnowledgeError> {
        self.admission.verify(&self.mind, frame).await
    }

    /// The `(entry, version)` pairs the caller is admitted to in one collection, from the same
    /// derivation the search uses: the grant, the collections and every disclosed head are read in
    /// one authority transaction, so a hidden child never enters a layer answer.
    async fn admitted_pairs(
        &self,
        scope: &ReadScope,
    ) -> Result<Vec<(String, u64)>, KnowledgeError> {
        Ok(self
            .admission
            .candidates(scope)
            .await?
            .into_iter()
            .filter(|candidate| candidate.document.collection == scope.collection)
            .map(|candidate| (candidate.document.entry_id, candidate.version))
            .collect())
    }

    /// Refuse a layer card when any admitted document's projection is not ready: a card reads the
    /// index rows, and a projection the migration left unindexed still carries its defaults. The
    /// owning catch-up reindexes it; the caller retries.
    async fn require_ready_projection(
        &self,
        collection: &str,
        pairs: &[(String, u64)],
    ) -> Result<(), KnowledgeError> {
        if pairs.is_empty() {
            return Ok(());
        }
        let mut lease = self
            .binding
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let unready: i64 = sqlx::query_scalar(PROJECTION_READY)
            .bind(collection)
            .bind(pinned_json(pairs)?)
            .fetch_one(&mut *lease)
            .await
            .map_err(|_| read_unavailable())?;
        if unready > 0 {
            return Err(KnowledgeError::ViewStale);
        }
        Ok(())
    }

    /// The projection-readiness check inside a caller's transaction: the readiness rows and the
    /// page's projection rows are one snapshot.
    async fn require_ready_projection_in(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        collection: &str,
        pairs: &[(String, u64)],
    ) -> Result<(), KnowledgeError> {
        if pairs.is_empty() {
            return Ok(());
        }
        let unready: i64 = sqlx::query_scalar(PROJECTION_READY)
            .bind(collection)
            .bind(pinned_json(pairs)?)
            .fetch_one(&mut **tx)
            .await
            .map_err(|_| read_unavailable())?;
        if unready > 0 {
            return Err(KnowledgeError::ViewStale);
        }
        Ok(())
    }

    /// L0: the document cards of one collection the caller is admitted to. Cards are ranked from
    /// the document-level index against `query` — canonical-path order when there is none — so a
    /// long document's sections never decide the card order.
    pub async fn l0(
        &self,
        collection: &str,
        query: Option<&str>,
    ) -> Result<Vec<L0Card>, KnowledgeError> {
        use sqlx::Row;

        let scope = self.scope(collection);
        let pairs = self.admitted_pairs(&scope).await?;
        if pairs.is_empty() {
            return Ok(Vec::new());
        }
        self.require_ready_projection(collection, &pairs).await?;
        let mut lease = self
            .binding
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let rows = sqlx::query(L0_CARDS)
            .bind(collection)
            .bind(pinned_json(&pairs)?)
            .fetch_all(&mut *lease)
            .await
            .map_err(|_| read_unavailable())?;
        let terms = layer_terms(query);
        let mut cards: Vec<(usize, L0Card)> = rows
            .iter()
            .map(|row| {
                let tokens: String = row.get("tokens");
                (document_score(&tokens, &terms), l0_card(collection, row))
            })
            .collect();
        cards.sort_by(|(left_score, left), (right_score, right)| {
            right_score
                .cmp(left_score)
                .then_with(|| left.canonical_path.cmp(&right.canonical_path))
                .then_with(|| left.entry_id.cmp(&right.entry_id))
        });
        Ok(cards.into_iter().map(|(_, card)| card).collect())
    }

    /// The admitted L0 card of one entry, filtered by id: the same admission, disclosure and
    /// projection-readiness predicate as [`Self::l0`] without materialising or sorting every card.
    pub async fn card_by_id(
        &self,
        collection: &str,
        entry_id: &str,
    ) -> Result<Option<L0Card>, KnowledgeError> {
        let scope = self.scope(collection);
        let mut pairs = self.admitted_pairs(&scope).await?;
        pairs.retain(|(id, _)| id == entry_id);
        if pairs.is_empty() {
            return Ok(None);
        }
        self.require_ready_projection(collection, &pairs).await?;
        let mut lease = self
            .binding
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let rows = sqlx::query(L0_CARDS)
            .bind(collection)
            .bind(pinned_json(&pairs)?)
            .fetch_all(&mut *lease)
            .await
            .map_err(|_| read_unavailable())?;
        Ok(rows.first().map(|row| l0_card(collection, row)))
    }

    /// Container L1: the admitted L0 card of one container node and its direct children — the
    /// existing deterministic derivation over the admitted projected metadata, one level only —
    /// in `(canonical_path, entry_id)` order under the byte budget. The whole page, envelope and
    /// continuation included, fits `budget` (clamped to `B_L1`); a page that ends between two
    /// children sharing a path resumes after both.
    pub async fn container(
        &self,
        collection: &str,
        path: &str,
        after: Option<&ContainerCursor>,
        budget: usize,
    ) -> Result<ContainerView, KnowledgeError> {
        use sqlx::Row;

        let budget = budget.min(B_L1);
        let scope = self.scope(collection);
        // One transaction: the target-container candidates, the readiness check, the aggregates and
        // every page window are one snapshot, so the card, rows, omitted count and cursor cannot
        // describe two different projections.
        let mut lease = self
            .binding
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| read_unavailable())?;
        let built = async {
            let candidates = self
                .admission
                .candidates_under_in(&mut tx, &scope, path, None, None)
                .await?;
            let pairs: Vec<(String, u64)> = candidates
                .iter()
                .map(|candidate| (candidate.document.entry_id.clone(), candidate.version))
                .collect();
            self.require_ready_projection_in(&mut tx, collection, &pairs)
                .await?;
            let total = pairs.len();
            let remaining = match after {
                Some(after) => self
                    .admission
                    .candidates_under_in(
                        &mut tx,
                        &scope,
                        path,
                        Some((&after.canonical_path, &after.entry_id)),
                        None,
                    )
                    .await?
                    .len(),
                None => total,
            };
            let kind = if pairs.is_empty() {
                None
            } else {
                let pins = pinned_json(&pairs)?;
                let kinds = sqlx::query(CONTAINER_KINDS)
                    .bind(collection)
                    .bind(&pins)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(|_| read_unavailable())?;
                match kinds.as_slice() {
                    [row] => Some(row.get::<String, _>("kind")),
                    _ => None,
                }
            };
            let card = ContainerCard {
                node_kind: NodeKind::Collection,
                canonical_path: path.to_owned(),
                parent: path.rsplit_once('/').map(|(parent, _)| parent.to_owned()),
                name: path.rsplit('/').next().unwrap_or(path).to_owned(),
                depth: path.split('/').count(),
                summary: format!("{path}: {total} document(s)"),
                kind,
                children: total as u64,
            };
            let envelope = |page: &[ContainerChild], take: usize| ContainerView {
                card: card.clone(),
                children: Vec::new(),
                truncated: take < remaining,
                omitted: remaining - take,
                continuation: (take < remaining && take > 0).then(|| {
                    let last = &page[take - 1];
                    ContainerCursor {
                        canonical_path: last.canonical_path.clone(),
                        entry_id: last.entry_id.clone(),
                    }
                }),
            };
            if remaining == 0 {
                let empty = ContainerView {
                    card,
                    children: Vec::new(),
                    truncated: false,
                    omitted: 0,
                    continuation: None,
                };
                if encoded_len(&empty)? > budget {
                    return Err(budget_too_small());
                }
                return Ok(empty);
            }

            let mut page: Vec<ContainerChild> = Vec::new();
            let mut cursor = after
                .map(|after| (after.canonical_path.clone(), after.entry_id.clone()))
                .unwrap_or_default();
            let mut previous: Option<(String, String)> = None;
            let mut decided: Option<usize> = None;
            while decided.is_none() {
                if previous.as_ref() == Some(&cursor) {
                    return Err(KnowledgeError::ProviderFailed(
                        "the container page did not advance its cursor".into(),
                    ));
                }
                let window = self
                    .admission
                    .candidates_under_in(
                        &mut tx,
                        &scope,
                        path,
                        Some((&cursor.0, &cursor.1)),
                        Some(CONTAINER_WINDOW as i64),
                    )
                    .await?;
                if window.is_empty() {
                    break;
                }
                let window: Vec<(String, u64)> = window
                    .iter()
                    .map(|candidate| (candidate.document.entry_id.clone(), candidate.version))
                    .collect();
                let pins = pinned_json(&window)?;
                let rows = sqlx::query(CONTAINER_PAGE)
                    .bind(collection)
                    .bind(&pins)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(|_| read_unavailable())?;
                if rows.is_empty() {
                    // The candidate window named pins the projection no longer holds: the page would
                    // mix two snapshots, so it refuses as stale.
                    return Err(KnowledgeError::ViewStale);
                }
                let window_len = rows.len();
                for row in &rows {
                    page.push(ContainerChild {
                        node_kind: NodeKind::Document,
                        entry_id: row.get("entry_id"),
                        canonical_path: row.get("path"),
                        kind: row.get("kind"),
                        version: row.get::<i64, _>("version").max(0) as u64,
                    });
                }
                decided = page_step(
                    page.len(),
                    remaining,
                    window_len,
                    budget,
                    |take| envelope(&page, take),
                    |index| encoded_len(&page[index]),
                )?;
                if decided.is_some() {
                    break;
                }
                let last = page.last().expect("a fetched window");
                previous = Some(cursor);
                cursor = (last.canonical_path.clone(), last.entry_id.clone());
            }
            let take = match decided {
                Some(take) => take,
                None => {
                    if page.is_empty() {
                        return Err(KnowledgeError::ViewStale);
                    }
                    fit_prefix(
                        page.len(),
                        budget,
                        |take| envelope(&page, take),
                        |index| encoded_len(&page[index]),
                    )?
                }
            };
            if take == 0 {
                return Err(budget_too_small());
            }
            Ok::<_, KnowledgeError>(ContainerView {
                children: page[..take].to_vec(),
                ..envelope(&page, take)
            })
        }
        .await;
        match built {
            Ok(view) => {
                tx.commit().await.map_err(|_| read_unavailable())?;
                Ok(view)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    /// Document L1: the section outline of one admitted, pinned version, in position order. Every
    /// entry carries its complete pinned handle, so a caller holding only this answer hydrates any
    /// listed section. The whole page — entries, flags, omitted count and continuation — fits
    /// `budget` (clamped to `B_L1`). An entry that alone cannot fit answers the fixed oversized
    /// descriptor and the continuation advances past it; `after` resumes at that position.
    pub async fn outline(
        &self,
        collection: &str,
        entry_id: &str,
        version: u64,
        after: Option<usize>,
        budget: usize,
    ) -> Result<OutlineView, KnowledgeError> {
        use sqlx::Row;

        let budget = budget.min(B_L1);
        let scope = self.scope(collection);
        self.admission
            .admit(
                &scope,
                ReadTarget::Version(&DocumentVersion {
                    document: DocumentRef {
                        collection: collection.to_owned(),
                        entry_id: entry_id.to_owned(),
                    },
                    version,
                }),
            )
            .await?;
        // One read transaction: the version decision and the section read see one snapshot, so a
        // concurrent reprojection cannot answer a newer version's rows under the pin.
        let mut lease = self
            .binding
            .connection
            .acquire()
            .await
            .map_err(|_| read_unavailable())?;
        let mut tx = TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|_| read_unavailable())?;
        let read = async {
            let projected: Option<i64> = sqlx::query_scalar(
                "SELECT version FROM documents WHERE collection = ? AND entry_id = ?",
            )
            .bind(collection)
            .bind(entry_id)
            .fetch_optional(&mut **tx)
            .await
            .map_err(|_| read_unavailable())?;
            // Test-only: a unit test reprojects the document here, between the version decision and
            // the section read.
            #[cfg(test)]
            if let Some((arrived, release)) = outline_probe() {
                let _ = arrived.send(());
                release.notified().await;
            }
            let rows = if projected == Some(version as i64) {
                sqlx::query(OUTLINE_SECTIONS)
                    .bind(collection)
                    .bind(entry_id)
                    .fetch_all(&mut **tx)
                    .await
                    .map_err(|_| read_unavailable())?
            } else {
                Vec::new()
            };
            Ok::<_, KnowledgeError>(rows)
        }
        .await;
        let rows = match read {
            Ok(rows) => {
                tx.commit().await.map_err(|_| read_unavailable())?;
                rows
            }
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(error);
            }
        };
        let (sections, document): (Vec<PinnedSection>, Option<OutlineDocument>) = if rows.is_empty()
        {
            // The projection does not hold the pinned version (an older pin, or a reprojection
            // that moved the head): compile the pinned bytes, so the answer is always the pin's
            // own outline and never a newer version's rows under the old handles. The same
            // compilation names the pin's metadata, so a resumed item never wears the head's.
            let bytes = self
                .documents
                .blob(&DocumentVersion {
                    document: DocumentRef {
                        collection: collection.to_owned(),
                        entry_id: entry_id.to_owned(),
                    },
                    version,
                })
                .await?;
            let (compiled, _) = crate::spoke::entry::compile_on_host(&self.services, bytes).await?;
            let document = compiled.metadata.as_ref().map(|metadata| OutlineDocument {
                canonical_name: metadata.canonical_path.clone(),
                summary: metadata.summary.clone(),
                tags: metadata.tags.clone(),
            });
            let sections = compiled
                .sections
                .iter()
                .map(|section| PinnedSection {
                    section_id: section.id.clone(),
                    kind: section.kind.clone(),
                    title: section.heading.clone(),
                    byte_start: section.span.start as u64,
                    byte_end: section.span.end as u64,
                    span_digest: section.span_digest.clone(),
                })
                .collect();
            (sections, document)
        } else {
            (
                rows.into_iter()
                    .map(|row| PinnedSection {
                        section_id: row.get("section_id"),
                        kind: row.get("kind"),
                        title: row.get("title"),
                        byte_start: row.get::<i64, _>("byte_start").max(0) as u64,
                        byte_end: row.get::<i64, _>("byte_end").max(0) as u64,
                        span_digest: row.get("span_digest"),
                    })
                    .collect(),
                None,
            )
        };
        let total = sections.len();
        let start = after.unwrap_or(0).min(total);
        let entries: Vec<OutlineEntry> = sections
            .iter()
            .enumerate()
            .skip(start)
            .map(|(position, section)| OutlineEntry {
                section_id: section.section_id.clone(),
                kind: section.kind.clone(),
                title: section.title.clone(),
                position,
                byte_start: section.byte_start,
                byte_end: section.byte_end,
                byte_size: section.byte_end.saturating_sub(section.byte_start),
                span_digest: section.span_digest.clone(),
                handle: SectionHandle {
                    document: DocumentRef {
                        collection: collection.to_owned(),
                        entry_id: entry_id.to_owned(),
                    },
                    version,
                    section: section.section_id.clone(),
                    span: section.byte_start as usize..section.byte_end as usize,
                    span_digest: section.span_digest.clone(),
                },
            })
            .collect();
        let remaining = entries.len();
        let envelope = |take: usize| OutlineView {
            sections: Vec::new(),
            oversized: None,
            truncated: take < remaining,
            omitted: remaining - take,
            continuation: (take < remaining).then_some(start + take),
            document: document.clone(),
        };
        let take = fit_prefix(remaining, budget, envelope, |index| {
            encoded_len(&entries[index])
        })?;
        if take > 0 || remaining == 0 {
            return Ok(OutlineView {
                sections: entries[..take].to_vec(),
                ..envelope(take)
            });
        }
        // Nothing fits: the fixed descriptor is the only answer that keeps the later entries
        // reachable and the skipped one hydratable.
        let first = &entries[0];
        let descriptor = OversizedEntry {
            entry_id: entry_id.to_owned(),
            kind: first.kind.clone(),
            byte_size: first.byte_size,
            oversized: true,
            handle: first.handle.clone(),
        };
        let view = OutlineView {
            sections: Vec::new(),
            oversized: Some(descriptor),
            truncated: true,
            omitted: remaining - 1,
            continuation: Some(start + 1),
            document: document.clone(),
        };
        let size = serde_json::to_vec(&view)
            .map_err(|_| KnowledgeError::ProviderFailed("a layer page".into()))?
            .len();
        if size > budget {
            return Err(budget_too_small());
        }
        Ok(view)
    }
}

/// Lowercase sha256 of `bytes`: the digest a standard hydration handle carries.
fn sha256_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

impl ServedLayeredRead {
    /// One pinned span through the same admission and projection the M24 carriers use.
    pub async fn hydrate(&self, handle: &SectionHandle) -> SpokeResult<HydratedSpan> {
        let routing = self.scope(&handle.document.collection);
        match self.reader().hydrate(Some(&routing), handle).await {
            Ok(hydrated) => SpokeResult::Ok(hydrated),
            Err(error) => entry_refusal(error, &handle.document.entry_id),
        }
    }

    /// The standard view catalog of one admitted, pinned document: every section in outline
    /// order, hydrated at its own version, with the lowercase sha256 digest the standard handle
    /// carries. The catalog never invents a section: `outline` owns section identity, order and
    /// the pinned span each handle names.
    pub async fn view_sections(
        &self,
        collection: &str,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<Vec<ViewSection>> {
        let routing = self.scope(collection);
        let mut sections = Vec::new();
        let mut after = None;
        loop {
            let page = match self
                .outline(collection, entry_id, revision, after, B_L1)
                .await
            {
                Ok(page) => page,
                Err(error) => return entry_refusal(error, entry_id),
            };
            for entry in &page.sections {
                match self
                    .view_section(&routing, &entry.title, &entry.handle)
                    .await
                {
                    SpokeResult::Ok(section) => sections.push(section),
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            if let Some(oversized) = &page.oversized {
                // The one entry that alone cannot fit its page: its handle is the section's
                // identity, so the catalog still carries it under that id.
                let label = oversized.handle.section.clone();
                match self.view_section(&routing, &label, &oversized.handle).await {
                    SpokeResult::Ok(section) => sections.push(section),
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            match page.continuation {
                Some(next) if Some(next) != after => after = Some(next),
                _ => break,
            }
        }
        SpokeResult::Ok(sections)
    }

    /// The standard view catalog of one admitted, pinned document from one read and one
    /// compilation: every section in outline order, derived from the pinned bytes. Never the
    /// paged `outline`/`hydrate` loop, so an S-section document costs one read, not S.
    pub async fn view_catalog(
        &self,
        collection: &str,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<Vec<ViewSection>> {
        let routing = self.scope(collection);
        let version = DocumentVersion {
            document: DocumentRef {
                collection: collection.to_owned(),
                entry_id: entry_id.to_owned(),
            },
            version: revision,
        };
        if let Err(error) = self
            .admission
            .admit(&routing, ReadTarget::Version(&version))
            .await
        {
            return entry_refusal(error, entry_id);
        }
        let bytes = match self.documents.blob(&version).await {
            Ok(bytes) => bytes,
            Err(error) => return entry_refusal(error, entry_id),
        };
        let (compiled, bytes) =
            match crate::spoke::entry::compile_on_host(&self.services, bytes).await {
                Ok(compiled) => compiled,
                Err(error) => return entry_refusal(error, entry_id),
            };
        let mut sections = Vec::with_capacity(compiled.sections.len());
        for section in &compiled.sections {
            let Some(span) = bytes.get(section.span.clone()) else {
                return entry_refusal(KnowledgeError::NotFound(entry_id.to_owned()), entry_id);
            };
            let Ok(text) = String::from_utf8(span.to_vec()) else {
                return spoke_reject(
                    SpokeRejectCode::InvalidInput,
                    "a pinned section is not UTF-8 text",
                    None,
                );
            };
            let digest = sha256_hex(text.as_bytes());
            sections.push(ViewSection {
                section: KnowledgeViewSection {
                    section_id: section.id.clone(),
                    label: section.heading.clone(),
                    text,
                    byte_range: Some(KnowledgeViewSectionByteRange {
                        start: section.span.start as i64,
                        end: section.span.end as i64,
                    }),
                    digest: Some(KnowledgeViewSectionDigest {
                        algorithm: "sha256".to_owned(),
                        value: digest,
                    }),
                },
                handle: SectionHandle {
                    document: version.document.clone(),
                    version: revision,
                    section: section.id.clone(),
                    span: section.span.clone(),
                    span_digest: section.span_digest.clone(),
                },
            });
        }
        SpokeResult::Ok(sections)
    }

    async fn view_section(
        &self,
        routing: &ReadScope,
        label: &str,
        handle: &SectionHandle,
    ) -> SpokeResult<ViewSection> {
        let hydrated = match self.reader().hydrate(Some(routing), handle).await {
            Ok(hydrated) => hydrated,
            Err(error) => return entry_refusal(error, &handle.document.entry_id),
        };
        let Ok(text) = String::from_utf8(hydrated.bytes) else {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                "a pinned section is not UTF-8 text",
                None,
            );
        };
        let digest = sha256_hex(text.as_bytes());
        SpokeResult::Ok(ViewSection {
            section: KnowledgeViewSection {
                section_id: handle.section.clone(),
                label: label.to_owned(),
                text,
                byte_range: Some(KnowledgeViewSectionByteRange {
                    start: handle.span.start as i64,
                    end: handle.span.end as i64,
                }),
                digest: Some(KnowledgeViewSectionDigest {
                    algorithm: "sha256".to_owned(),
                    value: digest,
                }),
            },
            handle: handle.clone(),
        })
    }
}

impl MindKnowledgePort {
    /// One collection row by id through the authorized row read, never the file-backed primary
    /// read.
    ///
    /// The standard get's non-document fallback and its hidden-document check: a document that
    /// is not among the admitted L0 cards is answered absent from its `entry_type`, without
    /// reading or returning its document data (`standard-cohort.md` §3.5).
    pub async fn row(&self, scope: &Scope, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.store.get_scoped_knowledge_entry(scope, entry_id).await
    }

    /// Verify the collection's projection freshness for one authorized caller, without listing
    /// the rows: the read-only check the standard get runs before reading L0 cards. It writes no
    /// SQLite or Git state; under a writable access mode it enumerates the published heads and
    /// verifies each cursor against its chain, compiler stamp and index readiness, while a
    /// read-only access mode verifies the projection's cursor rows against the read-only head. A
    /// stale projection refuses with `details.reason = "projection_lag"`, a pending derived refresh
    /// with `"projection_refresh_pending"`, and a cursor/head conflict with `"projection_desync"`.
    /// Publication and explicit recovery own catch-up and derived-evidence refresh.
    pub async fn ensure(&self, scope: &Scope, collection: &str) -> SpokeResult<()> {
        let admitted = match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        self.ensured(&admitted, collection).await
    }

    /// The collection rows without the projection catch-up.
    ///
    /// The standard list's non-document source. A Mind whose collection exceeds the storage ref
    /// bound (64 bytes) cannot name a document ref at all, so its rows still list while its card
    /// source is empty (`standard-cohort.md` V32); the read still requires the caller's live
    /// `knowledge_read` grant.
    pub async fn rows(&self, scope: &Scope) -> SpokeResult<Vec<KnowledgeEntry>> {
        match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.store.list_scoped_knowledge_entries(scope).await
    }

    /// The served layered read for one admitted caller: the face's own `knowledge_read` grant
    /// check first, then the projection-backed binding over the tenant's Git store and the
    /// caller's own admission port. A scope that binds no caller, or a caller whose grant does
    /// not cover `knowledge_read`, answers the one fixed refusal before anything is assembled.
    pub async fn layered_read(&self, scope: &Scope) -> SpokeResult<ServedLayeredRead> {
        let admitted = match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let documents: Arc<dyn DocumentStore> = if admitted.authority.access_mode()
            != mindcore_sqlite::AccessMode::ReadWrite
        {
            let Some(repos) = self.repos.as_ref() else {
                return spoke_reject(
                        SpokeRejectCode::InternalError,
                        "the served face was built over a document-store cache of another authority root",
                        None,
                    );
            };
            let view = match repos.for_tenant_read_only(&admitted.authority.tenant).await {
                SpokeResult::Ok(view) => view,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            Arc::new(
                crate::spoke::entry::authority::ReadOnlyDocumentAdapter::new(
                    view,
                    repos.services().clone(),
                ),
            )
        } else {
            match self.tenant_store(&admitted).await {
                SpokeResult::Ok(store) => store as Arc<dyn DocumentStore>,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        SpokeResult::Ok(ServedLayeredRead {
            binding: ProjectionReadBinding::new(
                admitted.authority.connection.clone(),
                Arc::clone(&documents),
            ),
            admission: SqliteReadAdmission::new(
                admitted.authority.connection.clone(),
                admitted.principal.clone(),
            ),
            mind: scope.scope_id.clone(),
            documents,
            services: self.services.clone(),
        })
    }

    /// What one of the caller's own document writes resolved to.
    ///
    /// The decider is the internal one (`entry::receipt`), not a second copy: this entry adds the
    /// caller's live `knowledge_write`+`knowledge_read` grant, the Mind the request scope names,
    /// and the rule that a receipt is answered only under the Mind its request targeted. An
    /// update or a delete replay therefore resolves a dropped response without repeating the put,
    /// and another Mind's request id — even this caller's own — answers no receipt here.
    pub async fn write_receipt(
        &self,
        scope: &Scope,
        request_id: &str,
        digest: Option<&str>,
    ) -> SpokeResult<ServedWriteReceipt> {
        if request_id.is_empty() || request_id.len() > 128 {
            return invalid_input("the receipt lookup names no request id in 1 to 128 bytes");
        }
        let admitted = match self
            .authorize(scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let registered = match registered_collection(&admitted.authority, &scope.scope_id).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The lookup is Mind-scoped: a request recorded under another Mind is invisible and answers
        // exactly what a never-seen id answers, before any digest is judged.
        let intent = match read_intent_in(
            &admitted.authority.connection,
            &registered,
            &admitted.principal,
            request_id,
        )
        .await
        {
            SpokeResult::Ok(Some(intent)) => intent,
            SpokeResult::Ok(None) => {
                return SpokeResult::Ok(ServedWriteReceipt {
                    receipt: Receipt::Unknown,
                    written: false,
                    request_digest: None,
                })
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if digest.is_some_and(|digest| intent.request_digest != digest) {
            return SpokeResult::Reject(request_digest_mismatch());
        }
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            // Answer persisted terminal receipts directly on a read-only secondary with zero Git
            // or SQLite writes. An unsettled intent row requires the full `receipt_of` evidence
            // walk (batch/attempt/witness/settled refs) and read-repair transaction I2, which
            // cannot run read-only; refuse rather than fabricating `Unknown` or opening a writable
            // `GitDocumentStore`.
            return match intent.receipt {
                Some(stored) => match crate::spoke::entry::receipt::stored_receipt(stored, &intent)
                {
                    SpokeResult::Ok(receipt) => SpokeResult::Ok(ServedWriteReceipt {
                        receipt,
                        written: false,
                        request_digest: Some(intent.request_digest),
                    }),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                },
                None => crate::spoke::reject::read_only_secondary(),
            };
        }
        let store = match self.tenant_store(&admitted).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match crate::spoke::entry::receipt::receipt_of(
            &admitted.authority.connection,
            &store,
            &intent,
        )
        .await
        {
            SpokeResult::Ok((receipt, written)) => SpokeResult::Ok(ServedWriteReceipt {
                receipt,
                written,
                request_digest: Some(intent.request_digest),
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Delete one document through the write gate, answering its tombstone projection.
    ///
    /// This adds no writer: the gate's seven steps move the head, and the tombstone is the same
    /// one a put with its `document` member absent appends. What the tool adds over a put is the
    /// answer: an absent or already tombstoned id is one uniform absence, a live target answers
    /// `status: deleted` at its new revision, and a repeated request id resolves the original
    /// delete (or conflicts on another digest) without appending a second tombstone.
    pub async fn delete_document(
        &self,
        scope: &Scope,
        document: &DocumentRef,
        request_id: &str,
    ) -> SpokeResult<DeletedDocument> {
        if document.entry_id.is_empty() {
            return invalid_input("the delete names no document");
        }
        if request_id.is_empty() || request_id.len() > 128 {
            return invalid_input("the delete names no request id in 1 to 128 bytes");
        }
        let admitted = match self
            .authorize(scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        let registered = match registered_collection(&admitted.authority, &scope.scope_id).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The write path's addressing is the delete's too: only the Mind's registered collection
        // is writable, so a shared or foreign collection is not authorized rather than absent.
        if document.collection != registered {
            return refuse();
        }
        let digest = match delete_digest(&scope.scope_id, document) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let store = match self.tenant_store(&admitted).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let head = match crate::spoke::entry::git_job(&store, {
            let document = document.clone();
            move |store| store.head_sync(&document)
        })
        .await
        {
            Ok(Ok(head)) => head,
            Ok(Err(_)) => return storage_unavailable(),
            Err(reject) => return SpokeResult::Reject(reject),
        };
        // A retry that observes the tombstone (or no head at all) reconciles the request's intent
        // instead of answering the uniform absence: the first call recorded the intent before it
        // moved the head, so the same id and target replays its receipt, another id is a distinct
        // delete and stays absent, and a different digest is a conflict — after the recorded
        // request's Mind is authorized.
        if head.as_ref().is_none_or(|head| head.deleted) {
            return match self
                .delete_replay(
                    &admitted,
                    &store,
                    document,
                    &registered,
                    request_id,
                    &digest,
                )
                .await
            {
                SpokeResult::Ok(Some(deleted)) => SpokeResult::Ok(deleted),
                SpokeResult::Ok(None) => document_not_found(document),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            };
        }
        match self
            .delete_replay(
                &admitted,
                &store,
                document,
                &registered,
                request_id,
                &digest,
            )
            .await
        {
            SpokeResult::Ok(Some(deleted)) => return SpokeResult::Ok(deleted),
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let Some(head) = head else {
            return document_not_found(document);
        };
        let session = match bound_session(scope) {
            Some(session) => session.to_string(),
            None => return refuse(),
        };
        let lease =
            (Utc::now() + Duration::seconds(600)).to_rfc3339_opts(SecondsFormat::Nanos, true);
        let request = crate::spoke::entry::gate::GateRequest {
            principal_id: &admitted.principal,
            session_id: &session,
            request_id,
            request_digest: &digest,
            tool: "spec-delete",
            targets: vec![crate::spoke::entry::gate::Target {
                collection: document.collection.clone(),
                entry_id: document.entry_id.clone(),
                base: Some(head.version),
                bytes: Vec::new(),
            }],
            dependencies: None,
            lease_expires_at: &lease,
        };
        match crate::spoke::entry::gate::write(
            &admitted.authority.connection,
            &store,
            &request,
            &self.services,
        )
        .await
        {
            SpokeResult::Ok(receipt) => deleted_from(&store, receipt, document).await,
            SpokeResult::Reject(reject) if delete_target_race(&reject) => {
                // Another request may have deleted the target between the pre-read and the gate.
                // That is the target gone, not an unsettled write: reconcile the intent once more,
                // and answer the uniform absence when the head is now a tombstone. Every other
                // refusal — INTERNAL_ERROR included — is this call's answer: repairing it into a
                // success would hide a failed durable write.
                match self
                    .delete_replay(
                        &admitted,
                        &store,
                        document,
                        &registered,
                        request_id,
                        &digest,
                    )
                    .await
                {
                    SpokeResult::Ok(Some(deleted)) => SpokeResult::Ok(deleted),
                    SpokeResult::Ok(None) => match crate::spoke::entry::git_job(&store, {
                        let document = document.clone();
                        move |store| store.head_sync(&document)
                    })
                    .await
                    {
                        Ok(Ok(Some(head))) if !head.deleted => SpokeResult::Reject(reject),
                        Ok(Ok(_)) => document_not_found(document),
                        Ok(Err(_)) | Err(_) => SpokeResult::Reject(reject),
                    },
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The recorded delete one request id already holds, when it names this Mind and this target.
    ///
    /// `None` is a distinct request (a different id): its caller gets the uniform absence or a new
    /// delete, never the first call's success. The intent read is Mind-scoped, so a request id
    /// recorded under another Mind is invisible here.
    async fn delete_replay(
        &self,
        admitted: &Admitted,
        store: &crate::knowledge::store::GitDocumentStore,
        document: &DocumentRef,
        registered: &str,
        request_id: &str,
        digest: &str,
    ) -> SpokeResult<Option<DeletedDocument>> {
        let intent = match read_intent_in(
            &admitted.authority.connection,
            registered,
            &admitted.principal,
            request_id,
        )
        .await
        {
            SpokeResult::Ok(Some(intent)) => intent,
            SpokeResult::Ok(None) => return SpokeResult::Ok(None),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if intent.request_digest != digest {
            return SpokeResult::Reject(request_digest_mismatch());
        }
        let (receipt, _) = match crate::spoke::entry::receipt::receipt_of(
            &admitted.authority.connection,
            store,
            &intent,
        )
        .await
        {
            SpokeResult::Ok(answer) => answer,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // An unknown receipt means this id recorded an intent that published nothing (a released
        // delete): on a live target the caller must re-enter the gate's retry, not a resend
        // refusal. The absence and in-flight states keep their answers.
        if receipt == Receipt::Unknown {
            return SpokeResult::Ok(None);
        }
        match deleted_from(store, receipt, document).await {
            SpokeResult::Ok(deleted) => SpokeResult::Ok(Some(deleted)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}

/// One write-receipt lookup's answer: the decider's state, whether this call wrote it, and the
/// stored request digest the intent binds — the caller's request identity, present exactly when the
/// intent exists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedWriteReceipt {
    pub receipt: Receipt,
    pub written: bool,
    pub request_digest: Option<String>,
}

/// The tombstone projection a delete answers for a live target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedDocument {
    pub collection: String,
    pub entry_id: String,
    pub revision: u64,
    pub canonical_name: String,
}

impl DeletedDocument {
    /// The wire spelling: deleted, named, at its new revision, with no sections.
    pub fn to_value(&self) -> serde_json::Value {
        serde_json::json!({
            "collection": self.collection,
            "entry_id": self.entry_id,
            "revision": self.revision,
            "status": "deleted",
            "canonical_name": self.canonical_name,
            "sections": [],
        })
    }
}

/// The live predecessor's canonical path, the name a delete projects.
///
/// The tombstone itself carries no bytes; the named name is the deleted revision's live
/// predecessor, read at `revision - 1` and compiled. A version with no predecessor (or an
/// unreadable blob) falls back to the entry id rather than inventing a path.
async fn predecessor_canonical_name(
    store: &crate::knowledge::store::GitDocumentStore,
    document: &DocumentRef,
    revision: u64,
) -> Result<String, KnowledgeError> {
    let Some(previous) = revision.checked_sub(1) else {
        // No predecessor: nothing durable named the document, so the id is the only honest name.
        return Ok(document.entry_id.clone());
    };
    let bytes = match store
        .blob(&mindcore_spi::knowledge::DocumentVersion {
            document: document.clone(),
            version: previous,
        })
        .await
    {
        Ok(bytes) => bytes,
        // A missing predecessor is not a storage failure: the replayed version has no live bytes
        // to name, and the id is the only honest fallback.
        Err(KnowledgeError::NotFound(_)) => return Ok(document.entry_id.clone()),
        // Every other read failure is the storage's and must not be reported as a success.
        Err(error) => return Err(error),
    };
    Ok(crate::knowledge::compiler::compile(&bytes)
        .metadata
        .map(|metadata| metadata.canonical_path)
        .unwrap_or_else(|| document.entry_id.clone()))
}

/// The receipt a replay answers, projected where a document is deleted.
async fn deleted_from(
    store: &crate::knowledge::store::GitDocumentStore,
    receipt: Receipt,
    document: &DocumentRef,
) -> SpokeResult<DeletedDocument> {
    let outcomes = match receipt {
        Receipt::Committed(outcomes) | Receipt::Incomplete(outcomes) => outcomes,
        Receipt::InFlight => {
            return spoke_reject(
                SpokeRejectCode::RevisionConflict,
                "the delete is still in flight; look the receipt up again",
                Some(reason_details("WRITE_IN_FLIGHT")),
            )
        }
        Receipt::Unknown => return crate::spoke::entry::gate::unsettled(),
    };
    let outcome = match outcomes
        .iter()
        .find(|outcome| outcome.entry_id == document.entry_id)
    {
        Some(outcome) if outcome.published => outcome,
        _ => {
            return spoke_reject(
                SpokeRejectCode::RevisionConflict,
                "the delete published no tombstone; look the receipt up again",
                Some(reason_details("WRITE_INCOMPLETE")),
            )
        }
    };
    match outcome.version {
        Some(revision) => {
            let canonical_name = match predecessor_canonical_name(store, document, revision).await {
                Ok(name) => name,
                Err(error) => return entry_refusal(error, &document.entry_id),
            };
            SpokeResult::Ok(DeletedDocument {
                collection: document.collection.clone(),
                entry_id: document.entry_id.clone(),
                revision,
                canonical_name,
            })
        }
        None => spoke_reject(
            SpokeRejectCode::InternalError,
            "the delete receipt names no published version",
            None,
        ),
    }
}

/// The one absence a delete answers for a document with no live head.
fn document_not_found<T>(document: &DocumentRef) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::KnowledgeEntryNotFound,
        format!(
            "no live document {}/{} in the admitted scope",
            document.collection, document.entry_id
        ),
        None,
    )
}

/// The delete request's canonical identity: the Mind and the target, never the request id, so the
/// same id aimed at another document conflicts and one aimed at the same document replays.
/// Whether a gate refusal is the named target-moved/unsettled race a delete may reconcile.
///
/// The target moved between the pre-read and the gate's fence (the version details, or a tombstone
/// named by `DOCUMENT_DELETED`), or this request published nothing and holds no receipt
/// (`WRITE_UNSETTLED`). A settlement failure, a revoked attempt or a malformed write is not this
/// race and is returned unchanged.
fn delete_target_race(reject: &SpokeReject) -> bool {
    let reason = reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(serde_json::Value::as_str);
    reason == Some(crate::spoke::entry::gate::DOCUMENT_DELETED)
        || reason == Some(crate::spoke::entry::gate::WRITE_UNSETTLED)
        || reject
            .details
            .as_ref()
            .is_some_and(|details| details.contains_key("declared_version"))
}

fn delete_digest(scope_id: &str, document: &DocumentRef) -> SpokeResult<String> {
    match crate::spoke::policy::digest(&serde_json::json!({
        "operation": "delete",
        "scope_id": scope_id,
        "target": {
            "collection": document.collection,
            "entry_id": document.entry_id,
        },
    })) {
        Ok(digest) => SpokeResult::Ok(digest),
        Err(reject) => SpokeResult::Reject(reject.into_spoke()),
    }
}

/// The gate's own request-digest conflict, restated where a lookup answers it.
fn request_digest_mismatch() -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::IdempotencyConflict,
        message: "this request id already names a different request".into(),
        details: Some(reason_details(
            crate::spoke::entry::intent::REQUEST_DIGEST_MISMATCH,
        )),
    }
}

fn reason_details(reason: &str) -> serde_json::Map<String, serde_json::Value> {
    serde_json::Map::from_iter([(
        "reason".to_string(),
        serde_json::Value::String(reason.to_string()),
    )])
}

fn invalid_input<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

/// The host session the admission bound into the scope, for the write's attribution.
fn bound_session(scope: &Scope) -> Option<&str> {
    let key = ExtensionKey::try_from(mindcore_sqlite::CALLER_NAMESPACE).ok()?;
    scope
        .extensions
        .as_ref()?
        .0
        .get(&key)?
        .get(mindcore_sqlite::SESSION_MEMBER)?
        .as_str()
        .filter(|value| !value.is_empty())
}

/// The thread the last synchronous probe body ran on, recorded for the offload proof alone.
#[cfg(test)]
pub(crate) static HEAD_READ_THREAD: std::sync::Mutex<Option<std::thread::ThreadId>> =
    std::sync::Mutex::new(None);

/// One claimed id's head, read without creating or recovering anything: the probe the served get
/// runs on the blocking pool.
///
/// One commit read answers the version, the bytes and the attribution together, so the repair's
/// proof and the served document cannot come from two different commits. The repository itself is
/// opened by [`open_contained`], the one containment policy this face shares with export.
fn read_head(
    repository: &Path,
    directory: &Path,
    key: &DocumentRef,
) -> SpokeResult<Option<ServedHead>> {
    #[cfg(test)]
    {
        *HEAD_READ_THREAD.lock().expect("thread record") = Some(std::thread::current().id());
    }
    let view = match open_contained(repository, directory) {
        Ok(Some(view)) => view,
        Ok(None) => return SpokeResult::Ok(None),
        Err(_) => return storage_unavailable(),
    };
    let head = match view.head(key) {
        Ok(head) => head,
        Err(_) => return storage_unavailable(),
    };
    SpokeResult::Ok(head.map(|head| ServedHead {
        version: head.version,
        deleted: head.deleted,
        bytes: head.bytes,
        attribution: head.attribution,
    }))
}

/// What an authorized call carries forward: the caller, its tenant, and that tenant's authority.
struct Admitted {
    principal: String,
    authority: Arc<TenantDb>,
}

/// The Mind's registered knowledge collection, on the tenant's authority.
async fn registered_collection(authority: &TenantDb, mind: &str) -> SpokeResult<String> {
    let mut lease = match authority.connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage_unavailable(),
    };
    match mindcore_sqlite::minds::registered_collection(&mut *lease, mind).await {
        SpokeResult::Ok(Some(collection)) => SpokeResult::Ok(collection),
        SpokeResult::Ok(None) => refuse(),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

fn document(collection: &str, entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: collection.to_string(),
        entry_id: entry_id.to_string(),
    }
}

/// One served head: the version, its bytes, and the attribution its commit carries.
///
/// The two travel together because they are one commit read, and because §4's repair must prove
/// the head is this reservation's own publication — serving the bytes while the proof is checked
/// against a different read would let a moved head answer for a request that never wrote it.
struct ServedHead {
    version: u64,
    deleted: bool,
    bytes: Vec<u8>,
    attribution: Option<Attribution>,
}

impl ServedHead {
    /// Whether this head's commit names `claim`'s principal and request.
    ///
    /// A commit staged without attribution names no request, so it proves nothing and is never
    /// evidence for a repair.
    fn by_this_request(&self, claim: &Claim) -> bool {
        let (Some(attribution), Some(principal), Some(request)) = (
            self.attribution.as_ref(),
            claim.principal_id.as_deref(),
            claim.request_id.as_deref(),
        ) else {
            return false;
        };
        attribution.principal == principal && attribution.request_id == request
    }
}

/// The file store's answer for one by-id read: the head version's bytes, projected onto the wire
/// entry shape.
///
/// A tombstone is a head too — the claim routes the document's whole life — and it answers absent:
/// its bytes are empty and it names nothing to serve. `revision` is the immutable document version,
/// the fence the write side checks, and the compiled card supplies the name, the summary and the
/// tags.
async fn served_document(
    services: &HostServices,
    head: &ServedHead,
    entry_id: &str,
) -> SpokeResult<KnowledgeEntry> {
    if head.deleted {
        return absent(entry_id);
    }
    let (compilation, _) =
        match crate::spoke::entry::compile_on_host(services, head.bytes.clone()).await {
            Ok(compilation) => compilation,
            Err(error) => match error.host_blocking_refusal() {
                Some(reject) => return SpokeResult::Reject(reject),
                None => return storage_unavailable(),
            },
        };
    let card = compilation.metadata;
    let canonical_name = card
        .as_ref()
        .map(|card| card.canonical_path.clone())
        .unwrap_or_else(|| entry_id.to_string());
    let summary = card.as_ref().map(|card| card.summary.clone());
    SpokeResult::Ok(KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary,
            tags: card
                .as_ref()
                .map(|card| card.tags.clone())
                .unwrap_or_default(),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: match KnowledgeEntryCanonicalName::try_from(canonical_name) {
            Ok(name) => name,
            Err(_) => return storage_unavailable(),
        },
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: DOCUMENT_TYPE.to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: Some(head.version),
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: None,
        status: "confirmed".to_string(),
        updated_at: None,
    })
}

/// The wire label of a document (`tenant-authority.md` §3.2), and the compiler this face reads
/// bytes with — the same version the write gate pinned into the commit's attribution.
pub const DOCUMENT_TYPE: &str = "spec";
///
/// Publication's and explicit recovery's eager work: catch the collection's projection up to its
/// published heads and refresh the derived lineage, refusing a desync or an unclassifiable anchor.
pub(crate) async fn catch_up_and_refresh(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &crate::knowledge::store::GitDocumentStore,
    collection: &str,
) -> SpokeResult<()> {
    let outcome = match catchup::catch_up_collection(connection, store, collection).await {
        SpokeResult::Ok(outcome) => outcome,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // Every version the collection's walk advanced is the refresh's trigger (compass D16):
    // one call for the whole walk, so the sources of every moved target are recomputed once.
    let mut advanced = Vec::new();
    for (document, answer) in &outcome.documents {
        match answer {
            CatchUpOutcome::Applied { advanced: moved } => advanced.extend(moved.clone()),
            CatchUpOutcome::Desync {
                cursor_commit,
                head_commit,
            } => {
                return desync(
                    &document.collection,
                    &document.entry_id,
                    cursor_commit,
                    head_commit.as_deref(),
                )
            }
            CatchUpOutcome::Current | CatchUpOutcome::Rebuilt | CatchUpOutcome::Reindexed => {}
        }
    }
    // No early return on an empty `advanced`: the collection's walk is not the whole
    // obligation. A pass that failed after committing an advance left a row in
    // `projection_refresh_pending`, and only a refresh that reads the table discharges it —
    // this walk finding every head `Current` means no *new* advance, never no debt.
    match evidence::refresh(connection, store, &advanced, |document, version| {
        let connection = connection.clone();
        let document = document.clone();
        async move { evidence::projected_shape(&connection, &document, version).await }
    })
    .await
    {
        SpokeResult::Ok(rebuilt) => {
            match unclassifiable(
                rebuilt
                    .iter()
                    .flat_map(|rebuilt| rebuilt.unclassifiable.iter()),
            ) {
                Some(reject) => SpokeResult::Reject(reject),
                None => SpokeResult::Ok(()),
            }
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Refuse the read when the collection holds any undischarged derived refresh.
async fn ensure_no_pending_refresh(
    connection: &mindcore_sqlite::ConnectionHandle,
    collection: &str,
) -> SpokeResult<()> {
    let pending = match mindcore_sqlite::projection::read_pending_refreshes(connection).await {
        SpokeResult::Ok(pending) => pending,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    for (pending_collection, entry_id, _) in pending {
        if pending_collection == collection {
            return pending_refresh(collection, &entry_id);
        }
    }
    SpokeResult::Ok(())
}

/// Every cursor row of one collection, ordered by entry id, read on the caller's connection.
async fn read_collection_cursors(
    connection: &mindcore_sqlite::ConnectionHandle,
    collection: &str,
) -> SpokeResult<Vec<(String, mindcore_sqlite::projection::Cursor)>> {
    use sqlx::Row;
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage_unavailable(),
    };
    let rows = match sqlx::query(
        "SELECT entry_id, projected_version, projected_commit, compiler_version, index_ready \
         FROM projection_cursors WHERE collection = ? ORDER BY entry_id",
    )
    .bind(collection)
    .fetch_all(&mut *lease)
    .await
    {
        Ok(rows) => rows,
        Err(_) => return storage_unavailable(),
    };
    drop(lease);
    SpokeResult::Ok(
        rows.into_iter()
            .map(|row| {
                (
                    row.get::<String, _>(0),
                    mindcore_sqlite::projection::Cursor {
                        version: row.get::<i64, _>(1) as u64,
                        commit: row.get::<String, _>(2),
                        compiler: row.get::<String, _>(3),
                        index_ready: row.get::<i64, _>(4) == 1,
                    },
                )
            })
            .collect(),
    )
}

/// The classification's view of a stored cursor: the compiler stamp is the preconditions's
/// check, not a classification input.
fn classified(
    cursor: &mindcore_sqlite::projection::Cursor,
) -> crate::knowledge::projection::Cursor {
    crate::knowledge::projection::Cursor {
        version: cursor.version,
        commit: cursor.commit.clone(),
        index_ready: cursor.index_ready,
    }
}

/// The refusal of a chain read that failed for a reason other than "no head".
fn chain_refusal<T>(error: KnowledgeError) -> SpokeResult<T> {
    match error.host_blocking_refusal() {
        Some(reject) => SpokeResult::Reject(reject),
        None => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the document chain could not be read: {error}"),
            None,
        ),
    }
}

/// The stale-projection refusal: the cursor lags, is absent, names another compiler, or its index
/// rows are not ready. Repair is publication or the explicit recovery, never a read-time write.
fn lag<T>(
    collection: &str,
    entry_id: &str,
    cursor_version: Option<u64>,
    head_version: u64,
) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("projection_lag".to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "the projection of {collection}/{entry_id} is stale: its cursor names {} and its head \
             names version {head_version}",
            cursor_version.map_or_else(
                || "no version".to_owned(),
                |version| format!("version {version}")
            ),
        ),
        Some(details),
    )
}

/// The refusal a read answers when a derived refresh is still owed for the document.
fn pending_refresh<T>(collection: &str, entry_id: &str) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("projection_refresh_pending".to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("the projection of {collection}/{entry_id} owes a derived refresh"),
        Some(details),
    )
}

/// The §2.2 refusal: the cursor names work the head's chain does not contain.
///
/// It names the document and both commits, and carries a marker so a caller can tell this
/// corruption from a torn page without parsing the message. Repair is the explicit rebuild in
/// §5.3; a refusal never rewrites the cursor and never resets a head.
fn desync<T>(
    collection: &str,
    entry_id: &str,
    cursor_commit: &str,
    head_commit: Option<&str>,
) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("projection_desync".to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "the projection of {collection}/{entry_id} is desynced: its cursor names {cursor_commit} \
             and its head names {}",
            head_commit.unwrap_or("no commit")
        ),
        Some(details),
    )
}

/// The refusal a read answers when a refresh could not classify an anchor: every anchor it named,
/// with the owner, the section, the version it needed a shape for, and the repair that applies to
/// it (§5.2, D25).
///
/// **The two gaps are reported apart, because only one of them is repaired by this system.** A
/// recoverable gap is a shape the projection or the rows lack for a version the chain does carry —
/// a source read or a tenant rebuild restores it. An invalid reference names a version the chain
/// never carried, or a section that version never had: no read and no rebuild changes that, so the
/// refusal says the anchor must be re-anchored or its content restored. Promising a rebuild for it
/// would send an operator round a loop that cannot terminate.
fn unclassifiable<'a, I>(anchors: I) -> Option<SpokeReject>
where
    I: Iterator<Item = &'a Unclassifiable>,
{
    let named: Vec<_> = anchors.collect();
    if named.is_empty() {
        return None;
    }
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("evidence_unclassifiable".to_owned()),
    );
    details.insert(
        "unclassifiable".to_owned(),
        serde_json::Value::Array(
            named
                .iter()
                .map(|anchor| {
                    serde_json::json!({
                        "owner_kind": anchor.owner_kind,
                        "owner_identity": anchor.owner_identity,
                        "section_id": anchor.section_id,
                        "version": anchor.version,
                        "gap": match anchor.gap {
                            Gap::Recoverable => "recoverable",
                            Gap::InvalidReference => "invalid_reference",
                        },
                    })
                })
                .collect(),
        ),
    );
    let recoverable = named.iter().filter(|a| a.gap == Gap::Recoverable).count();
    let invalid = named.len() - recoverable;
    let mut repair = String::new();
    if recoverable > 0 {
        repair.push_str("a source read or a rebuild restores the recoverable shape(s)");
    }
    if invalid > 0 {
        if !repair.is_empty() {
            repair.push_str("; ");
        }
        repair.push_str(
            "the invalid reference(s) name a version or a section the history does not carry, \
             which no read or rebuild can supply: re-anchor the owner or restore that content",
        );
    }
    let reject = match spoke_reject::<()>(
        SpokeRejectCode::InternalError,
        format!(
            "{} stored finding{} could not be classified: {repair}",
            named.len(),
            if named.len() == 1 { "" } else { "s" },
        ),
        Some(details),
    ) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(()) => unreachable!("spoke_reject always refuses"),
    };
    Some(reject)
}

/// One refresh over the union of everything a read advanced — the walk and the ensures alike —
/// with the anchors it could not classify reported (D25). An empty list is no refresh at all.
async fn refresh_union<G, Sh>(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &crate::knowledge::store::GitDocumentStore,
    advanced: &[(DocumentRef, u64)],
    shape_of: G,
) -> SpokeResult<()>
where
    G: Fn(&DocumentRef, u64) -> Sh,
    Sh: Future<Output = SpokeResult<evidence::ProjectedShape>>,
{
    // No early return on an empty `advanced`: this call's advances are not the whole obligation.
    // A previous pass may have left a row in `projection_refresh_pending`, and it is only ever
    // discharged by a refresh that reads the table — an empty list here means "nothing new by this
    // read", never "nothing owed".
    match evidence::refresh(connection, store, advanced, shape_of).await {
        SpokeResult::Ok(rebuilt) => {
            match unclassifiable(
                rebuilt
                    .iter()
                    .flat_map(|rebuilt| rebuilt.unclassifiable.iter()),
            ) {
                Some(reject) => SpokeResult::Reject(reject),
                None => SpokeResult::Ok(()),
            }
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The L0 card one `L0_CARDS` row carries.
fn l0_card(collection: &str, row: &sqlx::sqlite::SqliteRow) -> L0Card {
    use sqlx::Row;

    let tags: String = row.get("tags");
    L0Card {
        node_kind: NodeKind::Document,
        collection: collection.to_owned(),
        entry_id: row.get("entry_id"),
        canonical_path: row.get("path"),
        title: row.get("title"),
        kind: row.get("kind"),
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        summary: row.get("summary"),
        version: row.get::<i64, _>("version").max(0) as u64,
        sections: row.get::<i64, _>("section_count").max(0) as u64,
        size: row.get::<i64, _>("byte_size").max(0) as u64,
    }
}

/// The wire entry a document-backed list item answers with when the collection's rows do not
/// already carry it: the card's declared metadata and the document's immutable version, never its
/// sections.
pub fn document_entry(card: &L0Card) -> SpokeResult<KnowledgeEntry> {
    let name = if card.canonical_path.is_empty() {
        card.entry_id.clone()
    } else {
        card.canonical_path.clone()
    };
    let Ok(canonical_name) = KnowledgeEntryCanonicalName::try_from(name) else {
        return storage_unavailable();
    };
    SpokeResult::Ok(KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some(card.summary.clone()),
            tags: card.tags.clone(),
            ..KnowledgeEntryBody::default()
        },
        canonical_name,
        created_at: None,
        disclosure: None,
        entry_id: card.entry_id.clone(),
        entry_type: DOCUMENT_TYPE.to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: Some(card.version),
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: None,
        status: "confirmed".to_string(),
        updated_at: None,
    })
}

/// Replace one served item's metadata with the pinned version's compiled metadata.
fn apply_outline_metadata(
    entry: &mut KnowledgeEntry,
    metadata: &OutlineDocument,
) -> SpokeResult<()> {
    let Ok(canonical_name) = KnowledgeEntryCanonicalName::try_from(metadata.canonical_name.clone())
    else {
        return storage_unavailable();
    };
    entry.canonical_name = canonical_name;
    entry.body.summary = Some(metadata.summary.clone());
    entry.body.tags = metadata.tags.clone();
    SpokeResult::Ok(())
}

/// The named refusal of a layer this surface does not serve on the op it was asked on.
fn carrier_layer_unsupported<T>(message: &str) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String(carrier::VIEW_LAYER_UNSUPPORTED.to_owned()),
    );
    spoke_reject(SpokeRejectCode::InvalidInput, message, Some(details))
}

/// A named refusal with a `details.reason` the caller can branch on.
fn named_refusal<T>(reason: &str, message: &str) -> SpokeResult<T> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String(reason.to_owned()),
    );
    spoke_reject(SpokeRejectCode::InvalidInput, message, Some(details))
}

/// `details.reason` of a primary-collection extension carrier retired behind the negotiated
/// `spoke-knowledge-view` capability (compass D5). A peer that does not demand a standard view
/// keeps the `1a036ae` answer; see [`view_request_refusal`].
pub const VIEW_CARRIER_RETIRED: &str = "VIEW_CARRIER_RETIRED";

/// The retirement refusal a peer that negotiated `spoke-knowledge-view` owes when a primary
/// read still carries `extensions.mindcore.view_levels` or `span_handles`.
///
/// A `document_ref`-qualified read and an `outline_cursor` continuation are *not* included: both
/// are retained extension paths (`standard-cohort.md` §3.7), and only the two primary spellings
/// retire — any of them, including an `l2` selection with no handle. The gate is the session's
/// negotiated capability, never a request marker.
pub fn retired_primary_carrier(scope: &Scope) -> Option<SpokeReject> {
    let carrier = match carrier::Request::from_scope(scope) {
        SpokeResult::Ok(carrier) => carrier,
        SpokeResult::Reject(reject) => return Some(reject),
    };
    match carrier.class() {
        carrier::CarrierClass::RetiredPrimary => Some(retirement_refusal()),
        _ => None,
    }
}

/// The retirement and mixing refusals a *standard* view request owes when its scope still
/// carries a collection or continuation extension.
///
/// `None` is the ordinary standard request: no carrier member rides the scope. A `document_ref`
/// or an `outline_cursor` mixes the extension path with the entry-only standard and is refused as
/// `MEMBER_UNSUPPORTED`; `view_levels`/`span_handles` are the two retired primary spellings and
/// are refused as `VIEW_CARRIER_RETIRED`.
pub fn view_request_refusal(scope: &Scope) -> Option<SpokeReject> {
    let carrier = match carrier::Request::from_scope(scope) {
        SpokeResult::Ok(carrier) => carrier,
        SpokeResult::Reject(reject) => return Some(reject),
    };
    match carrier.class() {
        carrier::CarrierClass::Plain => None,
        carrier::CarrierClass::RetiredPrimary => Some(retirement_refusal()),
        carrier::CarrierClass::Qualified => Some(member_unsupported(
            "a standard knowledge view serves the primary collection; document_ref is the extension path",
        )),
        carrier::CarrierClass::Continuation => Some(member_unsupported(
            "a standard knowledge view serves one entry; outline_cursor is the list extension path",
        )),
    }
}

/// The one named `MEMBER_UNSUPPORTED` mixing refusal.
fn member_unsupported(message: &str) -> SpokeReject {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String(carrier::MEMBER_UNSUPPORTED.to_owned()),
    );
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: message.to_owned(),
        details: Some(details),
    }
}

/// The one named retirement refusal.
fn retirement_refusal() -> SpokeReject {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String(VIEW_CARRIER_RETIRED.to_owned()),
    );
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: "the primary view/span carriers are retired behind the negotiated knowledge view"
            .to_owned(),
        details: Some(details),
    }
}

/// One standard-view section: the catalog entry and the handle that reproduces its bytes.
#[derive(Clone, Debug)]
pub struct ViewSection {
    pub section: KnowledgeViewSection,
    pub handle: SectionHandle,
}

/// The session scoped-knowledge seam the two standard `spoke-knowledge-view` faces delegate to.
///
/// `ScopedKnowledge` (mindcore-runtime) implements it behind the one scoped read; the trait
/// lives here so the faces can name it without depending on the runtime crate.
#[async_trait]
pub trait StandardKnowledgeSource: Send + Sync {
    /// The responder is about to serve a request that declared `knowledge_view`: the only signal
    /// the 0.20 responder gives a host before it calls the store, and the gate of
    /// [`view_request_refusal`].
    fn note_view_request(&self);

    /// The catalog issued for `(entry_id, revision)`, or `KNOWLEDGE_ENTRY_NOT_FOUND` when this
    /// session issued none.
    async fn issued_catalog(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog>;

    /// The pinned span for a handle issued earlier in this session; an unknown, foreign or
    /// cross-session handle omits.
    async fn issued_span(
        &self,
        principal: &Principal,
        handle: &HydrationHandle,
    ) -> SpokeResult<Option<KnowledgeHydrateSpan>>;
}

/// The `spoke-knowledge-view` catalog face: one session's issued catalogs.
pub struct KnowledgeViewFace {
    source: Arc<dyn StandardKnowledgeSource>,
}

impl KnowledgeViewFace {
    pub fn new(source: Arc<dyn StandardKnowledgeSource>) -> Self {
        Self { source }
    }

    /// Mark the request the responder is about to serve as a standard view request.
    pub fn note_view_request(&self) {
        self.source.note_view_request();
    }
}

#[async_trait]
impl KnowledgeViewPort for KnowledgeViewFace {
    async fn get_knowledge_view_section_catalog(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeViewSectionCatalog> {
        self.source.issued_catalog(entry_id, revision).await
    }
}

/// The `spoke-knowledge-view` pinned hydration face: one session's issued spans.
pub struct KnowledgeHydrationFace {
    source: Arc<dyn StandardKnowledgeSource>,
}

impl KnowledgeHydrationFace {
    pub fn new(source: Arc<dyn StandardKnowledgeSource>) -> Self {
        Self { source }
    }
}

#[async_trait]
impl KnowledgeHydrationPort for KnowledgeHydrationFace {
    /// The hydration admission's own scope names no Mind (limit L2), so the issuing scope comes
    /// from the session's issued table, never from `_admitted`.
    async fn read_knowledge_hydration_span(
        &self,
        principal: &Principal,
        _admitted: &Scope,
        handle: &HydrationHandle,
    ) -> SpokeResult<Option<KnowledgeHydrateSpan>> {
        self.source.issued_span(principal, handle).await
    }
}

/// A layer read's failure as the served face states it, for callers that assemble their own
/// layered read.
pub fn layer_refusal<T>(error: KnowledgeError, entry_id: &str) -> SpokeResult<T> {
    entry_refusal(error, entry_id)
}

/// A layer read's failure as the served face states it: an uncovered caller keeps the fixed
/// no-detail refusal, a vanished document answers absent-like, a named budget rule keeps its
/// reason, and a moved projection is the protocol's stale fence.
fn entry_refusal<T>(error: KnowledgeError, entry_id: &str) -> SpokeResult<T> {
    // A blocking job that did not finish keeps the host's own refusal: its message and retryable
    // details are what a caller can act on, not the served face's fixed storage sentence.
    if let Some(reject) = error.host_blocking_refusal() {
        return SpokeResult::Reject(reject);
    }
    match error {
        KnowledgeError::CapabilityUnavailable(_) => refuse(),
        KnowledgeError::NotFound(_) => absent(entry_id),
        KnowledgeError::ViewStale => spoke_reject(
            SpokeRejectCode::StoredRevisionStale,
            "the projection moved; retry the read",
            None,
        ),
        KnowledgeError::InvalidDocument(reason) => {
            let mut details = serde_json::Map::new();
            details.insert(
                "reason".to_owned(),
                serde_json::Value::String(reason.clone()),
            );
            spoke_reject(SpokeRejectCode::InvalidInput, reason, Some(details))
        }
        _ => storage_unavailable(),
    }
}

/// One absent document: the answer a missing row gives on this face, so a read cannot tell a
/// reservation apart from an id that never existed.
fn absent<T>(entry_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::KnowledgeEntryNotFound,
        format!("no knowledge entry {entry_id} in the admitted scope"),
        None,
    )
}

#[async_trait]
impl ScopedKnowledgePort for MindKnowledgePort {
    /// The by-id read is the only op the claim routes: a document never exists as a row, so the
    /// wrapped store never sees an id a claim sends to the file store.
    ///
    /// The `mindcore` carrier rides the request scope: a `document_ref` qualifies the read to a
    /// collection in the caller's admitted read set, and `span_handles` asks for pinned `l2` spans
    /// hydrated at exactly the version they name. A get serves no other layer — cards and outlines
    /// belong to the list — so an `l0`/`l1` selection is refused by name rather than downgraded.
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        let carrier = match carrier::Request::from_scope(scope) {
            SpokeResult::Ok(carrier) => carrier,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if carrier.wants(ViewLayer::L0) || carrier.wants(ViewLayer::L1) {
            return carrier_layer_unsupported(
                "a get serves l2 spans; cards and outlines are a list",
            );
        }
        if carrier.outline_cursor.is_some() {
            return carrier_layer_unsupported("an outline cursor belongs to a list");
        }
        if carrier.wants(ViewLayer::L2) && carrier.span_handles.is_empty() {
            let mut details = serde_json::Map::new();
            details.insert(
                "reason".to_owned(),
                serde_json::Value::String(carrier::SPAN_SELECTION_REQUIRED.to_owned()),
            );
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                "an l2 get must name the span handles it reads",
                Some(details),
            );
        }
        let mut entry = match &carrier.document_ref {
            None => match self.read(scope, entry_id).await {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
            Some(reference) if reference.entry_id == entry_id => {
                match self.read_qualified(scope, reference).await {
                    SpokeResult::Ok(entry) => entry,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            Some(_) => {
                return spoke_reject(
                    SpokeRejectCode::InvalidInput,
                    "extensions.mindcore.document_ref names another entry",
                    None,
                )
            }
        };
        if carrier.span_handles.is_empty() {
            return SpokeResult::Ok(entry);
        }
        // A handle is served only for the document this get reads. Its target is that document's
        // `(collection, entry_id)`; a handle naming any other document — including one the caller
        // may read on its own — is refused rather than answered beside the allowed entry.
        if entry.entry_type != DOCUMENT_TYPE {
            return named_refusal(
                carrier::SPAN_TARGET_NOT_DOCUMENT,
                "a span read needs a document; this entry carries no sections",
            );
        }
        let collection = match &carrier.document_ref {
            Some(reference) => reference.collection.clone(),
            None => match self.primary_collection(scope).await {
                SpokeResult::Ok(collection) => collection,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            },
        };
        let document = DocumentRef {
            collection,
            entry_id: entry_id.to_owned(),
        };
        // The read that produced `entry` already applied the scope predicate; re-assert it here so
        // the span answer is gated by the same rule as the entry it travels on.
        match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
            SpokeResult::Ok(visible) if visible.is_empty() => return absent(entry_id),
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let layered = match self.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut spans = Vec::with_capacity(carrier.span_handles.len());
        for handle in &carrier.span_handles {
            if handle.document != document {
                return named_refusal(
                    carrier::SPAN_HANDLE_MISMATCH,
                    "a span handle names another document than the one this get reads",
                );
            }
            let routing = layered.scope(&handle.document.collection);
            let hydrated = match layered.reader().hydrate(Some(&routing), handle).await {
                Ok(hydrated) => hydrated,
                Err(error) => return entry_refusal(error, &handle.document.entry_id),
            };
            match Span::from_hydrated(&hydrated) {
                SpokeResult::Ok(span) => spans.push(span),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        match carrier::attach(
            &mut entry,
            EntryPayload {
                layers: vec![ViewLayer::L2.as_str()],
                spans,
                ..EntryPayload::default()
            },
        ) {
            SpokeResult::Ok(()) => SpokeResult::Ok(entry),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// A put is authorized on both capabilities: Connect reads the entry through `get` before it
    /// writes, for the anchor check and the compare-and-swap, and that read passes this port's
    /// `get`. The cognition append is guarded here, not removed: a caller holding such a grant
    /// appends records exactly as before.
    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        // A document is not a row: the write gate is its only writer and it cannot join a caller's
        // transaction, so the ordinary path routes a document exactly as before (the split's own
        // document branch and its receipt). Every row write is the guarded boundary with a guard that
        // changes nothing — one authorization, one store body, one receipt.
        if entry.entry_type == crate::spoke::entry::split::DOCUMENT_TYPE {
            match self
                .authorize(scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
                .await
            {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            return self
                .store
                .put_scoped_knowledge_entry(scope, entry, expected_base_revision)
                .await;
        }
        self.put_scoped_knowledge_entry_guarded(
            scope,
            entry,
            expected_base_revision,
            &mut mindcore_sqlite::NoGuard,
        )
        .await
    }

    /// The collection read: the registered collection's rows, after the projection has been
    /// brought to the collection's heads (§5.2).
    ///
    /// This is the served face's one collection-scope read, so it is where the search discipline
    /// attaches: the head inventory is refreshed and every lagging or unready document is ensured
    /// before anything ranks the projection. A document is not a row, so no claim is consulted
    /// (§4, last paragraph); what the list returns is unchanged, and what ranks against it is S7's.
    ///
    /// With a `view_levels` hint, each document-backed item also carries the requested layer in
    /// `extensions.mindcore`: an `l0` card, an `l1` outline with a complete pinned handle per
    /// section, or both. A hinted list never recurses into a container and never serves `l2` — a
    /// span is fetched by handle from a get.
    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        let carrier = match carrier::Request::from_scope(scope) {
            SpokeResult::Ok(carrier) => carrier,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if carrier.wants(ViewLayer::L2) {
            return carrier_layer_unsupported("a list serves l0 and l1; l2 is a pinned span read");
        }
        if carrier.document_ref.is_some() || !carrier.span_handles.is_empty() {
            let mut details = serde_json::Map::new();
            details.insert(
                "reason".to_owned(),
                serde_json::Value::String(carrier::MEMBER_UNSUPPORTED.to_owned()),
            );
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                "a list serves no document_ref or span_handles",
                Some(details),
            );
        }
        if carrier.outline_cursor.is_some() {
            if !carrier.wants(ViewLayer::L1) {
                return named_refusal(
                    carrier::OUTLINE_CURSOR_REQUIRES_L1,
                    "an outline cursor continues an l1 outline",
                );
            }
            // The card is derived from the head and the outline from the cursor's pinned version:
            // one answer cannot carry both coherently.
            if carrier.wants(ViewLayer::L0) {
                return named_refusal(
                    carrier::OUTLINE_CURSOR_MIXED_SELECTION,
                    "a cursor request serves l1 only; l0 would describe another version",
                );
            }
        }
        let admitted = match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let collection = match registered_collection(&admitted.authority, &scope.scope_id).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = self.ensured(&admitted, &collection).await {
            return SpokeResult::Reject(reject);
        }
        let mut entries = match self.store.list_scoped_knowledge_entries(scope).await {
            SpokeResult::Ok(entries) => entries,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if carrier.view_levels.is_empty() {
            return SpokeResult::Ok(entries);
        }
        let layered = match self.layered_read(scope).await {
            SpokeResult::Ok(layered) => layered,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let cards = match layered.l0(&collection, None).await {
            Ok(cards) => cards,
            Err(error) => return entry_refusal(error, &collection),
        };
        let mut rows: HashMap<String, usize> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| (entry.entry_id.clone(), index))
            .collect();
        let mut cursor_consumed = false;
        let mut pinned_document: Option<OutlineDocument> = None;
        for card in cards {
            // The layered read admits by grant, read set and disclosure; the scope predicate
            // (`entry_ids`, `entry_types`, `source_id`, `viewpoint`) is applied here, on the
            // document view, so a hinted list never hands out a card or outline for a document the
            // rows were filtered out of.
            let mut document = match document_entry(&card) {
                SpokeResult::Ok(document) => document,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            match filter_knowledge_entries_by_scope(std::slice::from_ref(&document), scope) {
                SpokeResult::Ok(visible) if visible.is_empty() => continue,
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            let mut payload = EntryPayload {
                document_ref: Some(DocumentRef {
                    collection: collection.clone(),
                    entry_id: card.entry_id.clone(),
                }),
                ..EntryPayload::default()
            };
            if carrier.wants(ViewLayer::L0) {
                payload.layers.push(ViewLayer::L0.as_str());
                payload.card = Some(card.clone());
            }
            let pinned_version = carrier.outline_cursor.as_ref().and_then(|cursor| {
                (cursor.document_ref.collection == collection
                    && cursor.document_ref.entry_id == card.entry_id)
                    .then_some(cursor.version)
            });
            if pinned_version.is_some() {
                cursor_consumed = true;
            }
            if carrier.wants(ViewLayer::L1) {
                // A list-only cursor resumes one document's outline at the exact version it names,
                // even when the head advanced: a stale cursor never silently returns the new
                // head's first page. The pinned version is re-admitted by `outline`, so a pin no
                // longer admitted is an explicit refusal.
                let (outline_version, after) =
                    match (pinned_version, carrier.outline_cursor.as_ref()) {
                        (Some(version), Some(cursor)) => (version, Some(cursor.after)),
                        _ => (card.version, None),
                    };
                let outline = match layered
                    .outline(&collection, &card.entry_id, outline_version, after, B_L1)
                    .await
                {
                    Ok(outline) => outline,
                    Err(error) => return entry_refusal(error, &card.entry_id),
                };
                pinned_document = outline.document.clone();
                payload.layers.push(ViewLayer::L1.as_str());
                payload.outline = Some(outline);
            }
            match rows.get(&card.entry_id).copied() {
                Some(index) => {
                    entries[index].revision = Some(pinned_version.unwrap_or(card.version));
                    if let Some(metadata) = pinned_document.as_ref() {
                        if let SpokeResult::Reject(reject) =
                            apply_outline_metadata(&mut entries[index], metadata)
                        {
                            return SpokeResult::Reject(reject);
                        }
                    }
                    if let SpokeResult::Reject(reject) =
                        carrier::attach(&mut entries[index], payload)
                    {
                        return SpokeResult::Reject(reject);
                    }
                }
                None => {
                    if let Some(version) = pinned_version {
                        document.revision = Some(version);
                    }
                    if let Some(metadata) = pinned_document.as_ref() {
                        if let SpokeResult::Reject(reject) =
                            apply_outline_metadata(&mut document, metadata)
                        {
                            return SpokeResult::Reject(reject);
                        }
                    }
                    if let SpokeResult::Reject(reject) = carrier::attach(&mut document, payload) {
                        return SpokeResult::Reject(reject);
                    }
                    rows.insert(card.entry_id.clone(), entries.len());
                    entries.push(document);
                }
            }
        }
        if carrier.outline_cursor.is_some() && !cursor_consumed {
            return named_refusal(
                carrier::OUTLINE_CURSOR_TARGET_ABSENT,
                "the cursor names a document this list does not serve",
            );
        }
        SpokeResult::Ok(entries)
    }
}

/// Q01-AC18: the served knowledge face keeps a host blocking failure's own refusal.
#[cfg(test)]
mod refusal_tests {
    use super::*;

    #[test]
    fn a_join_failure_keeps_the_hosts_refusal() {
        let mut details = serde_json::Map::new();
        details.insert(
            "kind".to_owned(),
            serde_json::Value::String("blocking_join_failed".to_owned()),
        );
        details.insert(
            "retry_class".to_owned(),
            serde_json::Value::String("retryable".to_owned()),
        );
        let error = KnowledgeError::HostBlockingFailed {
            message: "the host blocking service failed to finish a job".to_owned(),
            details,
        };
        let reject = match entry_refusal::<()>(error, "spec.a") {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("a failed worker cannot answer"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The wrapped store this file's read probe never reaches: every op refuses. Only `served_head`
    /// is exercised here, and it answers before any store call.
    struct UnusedStore;

    #[async_trait]
    impl ScopedKnowledgePort for UnusedStore {
        async fn get_scoped_knowledge_entry(
            &self,
            _scope: &Scope,
            _entry_id: &str,
        ) -> SpokeResult<KnowledgeEntry> {
            refuse()
        }

        async fn put_scoped_knowledge_entry(
            &self,
            _scope: &Scope,
            _entry: KnowledgeEntry,
            _expected_base_revision: Option<u64>,
        ) -> SpokeResult<KnowledgeEntry> {
            refuse()
        }

        async fn list_scoped_knowledge_entries(
            &self,
            _scope: &Scope,
        ) -> SpokeResult<Vec<KnowledgeEntry>> {
            refuse()
        }
    }

    #[async_trait]
    impl ScopedKnowledgePortInTx for UnusedStore {
        async fn put_scoped_knowledge_entry_guarded(
            &self,
            _scope: &Scope,
            _entry: KnowledgeEntry,
            _expected_base_revision: Option<u64>,
            _guard: &mut dyn ScopedPutGuard,
        ) -> SpokeResult<KnowledgeEntry> {
            refuse()
        }
    }

    #[async_trait]
    impl KnowledgeRevocation for UnusedStore {
        async fn revoke_scoped_knowledge_entry(
            &self,
            _scope: &Scope,
            _entry_id: &str,
        ) -> SpokeResult<u64> {
            refuse()
        }
    }

    /// QC3-02: the page decision stops after one bounded window when the byte budget chooses its
    /// prefix, and only a page that needs more rows fetches another window.
    #[test]
    fn a_container_page_decides_after_one_bounded_window() {
        let envelope_len = |take: usize| take * 10 + 50;
        let entry_len = |_index: usize| Ok::<usize, KnowledgeError>(120);
        // A 1000-child page with a budget that fits five: the first window decides.
        let mut page_len = 0usize;
        let mut windows = 0usize;
        loop {
            windows += 1;
            let window = CONTAINER_WINDOW.min(1000 - page_len);
            page_len += window;
            if let Some(take) = page_step(page_len, 1000, window, 800, envelope_len, entry_len)
                .expect("the first decision")
            {
                assert!(take < CONTAINER_WINDOW, "the budget chose a prefix");
                break;
            }
        }
        assert_eq!(windows, 1, "one bounded window decides the page");

        // Forty children with an unbounded budget need exactly two windows.
        let mut page_len = 0usize;
        let mut windows = 0usize;
        loop {
            windows += 1;
            let window = CONTAINER_WINDOW.min(40 - page_len);
            page_len += window;
            if let Some(take) = page_step(page_len, 40, window, 1_000_000, envelope_len, entry_len)
                .expect("the forty-child decision")
            {
                assert_eq!(take, 40);
                break;
            }
        }
        assert_eq!(windows, 2, "forty children take two bounded windows");
    }

    /// Q01-AC3: a served-head probe whose worker does not finish answers the wrapper's frozen
    /// refusal — code, fixed message and `blocking_join_failed`/`retryable` details — never an
    /// invented storage fault and never an absent head.
    #[tokio::test]
    async fn a_failed_head_worker_answers_the_frozen_refusal() {
        let dir = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities))
                .with_host_services(crate::spoke::entry::host_fixture::failing()),
        );
        let port = MindKnowledgePort::new(
            Arc::clone(&authorities),
            repos,
            Arc::new(UnusedStore),
            Arc::new(UnusedStore),
        );
        let admitted = Admitted {
            principal: "p_wren".to_string(),
            authority,
        };

        let reject = match port
            .served_head(&admitted, "mind_wren", "spec.policy")
            .await
        {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("a failed worker answered a head"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
        authorities.close_all().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    /// QC3-P2-4: `served_head`'s synchronous filesystem and object work runs on the host's worker,
    /// not on the async task that awaits it.
    ///
    /// The observation is the thread `read_head` actually ran on: the probe records it, and the
    /// awaiting task's own id is read in the test. A read that ran inline would record the
    /// awaiting thread's id — the mutation this case catches is `served_head` calling `read_head`
    /// directly, or composing the bare inline worker.
    async fn the_claimed_head_read_runs_on_the_host_worker() {
        let dir = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let repos = Arc::new(
            TenantRepos::new(Arc::clone(&authorities))
                .with_host_services(crate::spoke::entry::host_fixture::threaded().0),
        );
        let port = MindKnowledgePort::new(
            Arc::clone(&authorities),
            repos,
            Arc::new(UnusedStore),
            Arc::new(UnusedStore),
        );
        // The adapter is never asked to recover anything, so the probe leaves the leaf absent.
        let admitted = Admitted {
            principal: "p_wren".to_string(),
            authority,
        };
        let worker = std::thread::current().id();
        *HEAD_READ_THREAD.lock().expect("thread record") = None;

        match port
            .served_head(&admitted, "mind_wren", "spec.policy")
            .await
        {
            SpokeResult::Ok(None) => {}
            SpokeResult::Ok(Some(_)) => panic!("an absent leaf has never held a head"),
            SpokeResult::Reject(reject) => panic!("an absent leaf answers no head: {reject:?}"),
        }

        let read_on = HEAD_READ_THREAD
            .lock()
            .expect("thread record")
            .expect("the probe ran");
        assert_ne!(
            read_on, worker,
            "the probe runs on a blocking thread, not on the runtime worker that awaits it"
        );
        authorities.close_all().await;
    }

    /// QC1-R2-02: a served read and an export name one repository leaf, so a leaf re-pointed
    /// under a running server cannot make them read two stores.
    ///
    /// The shape: the tenant's `knowledge.git` is a link to `store-a` when the server warms, a
    /// head is published, and the link is then re-pointed at `store-b` (which holds a different
    /// version). Both boundaries resolve the configured leaf on every call, so both refuse it —
    /// the accepted alternative is that both read `store-a`, which the link's re-point forbids
    /// only because the leaf is a link at all. What may never happen is one of them reading
    /// `store-b` while the other keeps `store-a`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_re_pointed_leaf_is_refused_by_the_read_and_the_export_alike() {
        use crate::knowledge::store::GitDocumentStore;
        use mindcore_spi::knowledge::{DocumentStore, StageRequest};

        let dir = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let leaf = authority
            .directory
            .join(crate::spoke::entry::authority::REPOSITORY);
        // Two contained bare repositories, both holding `spec.policy` at version 1 but with
        // different bytes: a reader of the wrong one is visible in the answer, not only in a log.
        for (name, body) in [
            (
                "store-a",
                "---\ncanonical_path: docs/spec.policy\nsummary: A\n---\n\n# A\n",
            ),
            (
                "store-b",
                "---\ncanonical_path: docs/spec.policy\nsummary: B\n---\n\n# B\n",
            ),
        ] {
            let store =
                GitDocumentStore::init(authority.directory.join(name)).expect("bare repository");
            let document = DocumentRef {
                collection: "mind_wren".to_string(),
                entry_id: "spec.policy".to_string(),
            };
            let attempt = store.begin_attempt().await.expect("attempt");
            let candidate = store
                .stage(StageRequest {
                    document: &document,
                    path: "docs/spec.policy",
                    bytes: body.as_bytes(),
                    expected_base: None,
                    attempt: &attempt,
                })
                .await
                .expect("stage");
            store.publish(&attempt, &candidate).await.expect("publish");
        }
        // The configured leaf is a link at the instant the server resolves its tenant.
        std::os::unix::fs::symlink("store-a", &leaf).expect("the contained repository link");

        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let port = MindKnowledgePort::new(
            Arc::clone(&authorities),
            repos,
            Arc::new(UnusedStore),
            Arc::new(UnusedStore),
        );
        let admitted = Admitted {
            principal: "p_wren".to_string(),
            authority: Arc::clone(&authority),
        };
        let served_before = port
            .served_head(&admitted, "mind_wren", "spec.policy")
            .await;

        // Re-point the link under the running server: `store-b` from here on.
        std::fs::remove_file(&leaf).expect("remove the link");
        std::os::unix::fs::symlink("store-b", &leaf).expect("re-point the link");

        let served_after = port
            .served_head(&admitted, "mind_wren", "spec.policy")
            .await;
        let exported = crate::spoke::entry::export::export(
            &dir.path().join("root"),
            "acme",
            "mind_wren",
            "spec.policy",
            1,
            &dir.path().join("export"),
        );

        // The accepted lifecycle is that both boundaries refuse: a linked leaf is never followed,
        // so neither reader can be moved to `store-b` while the other stays on `store-a`.
        assert!(
            matches!(served_before, SpokeResult::Reject(_)),
            "a linked leaf is refused from the first read"
        );
        assert!(
            matches!(served_after, SpokeResult::Reject(_)),
            "the re-pointed leaf is refused by the served read"
        );
        let refused = exported.expect_err("the re-pointed leaf");
        assert!(
            refused.contains("is a link"),
            "{refused} names the rule the served read applies"
        );
        assert!(
            !dir.path().join("export/document.md").exists(),
            "the refused export wrote no version from either store"
        );
        authorities.close_all().await;
    }

    /// Finding 2: the ranked rows and the returned spans must be one projection state. A version
    /// reprojection, a same-version kind rebuild, and an A→B→A restore that leaves every content
    /// hash identical must all refuse instead of re-rank under the old handle.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_projection_move_under_the_ranking_read_refuses_instead_of_mixing_versions() {
        reprojection_under_ranking_refuses().await;
        kind_rebuild_under_ranking_refuses().await;
        aba_restore_under_ranking_refuses().await;
        drop_replay_under_ranking_refuses().await;
    }

    /// One tenant, one published `spec.rules` (v1, `alpha`), projected, and the binding over it.
    async fn ranking_fixture() -> (
        tempfile::TempDir,
        Arc<crate::knowledge::store::GitDocumentStore>,
        ProjectionReadBinding,
        mindcore_sqlite::ConnectionHandle,
        DocumentRef,
    ) {
        use mindcore_spi::knowledge::StageRequest;

        let dir = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("the tenant store: {reject:?}"),
        };
        let connection = authority.connection.clone();
        let document = DocumentRef {
            collection: "mind:spc_wren".to_owned(),
            entry_id: "spec.rules".to_owned(),
        };
        let attempt = store.begin_attempt().await.expect("an attempt");
        let first = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.rules.md",
                bytes: &bytes("alpha"),
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged first version");
        store
            .publish(&attempt, &first)
            .await
            .expect("the first head");
        match crate::spoke::entry::catchup::catch_up_collection(
            &connection,
            store.as_ref(),
            &document.collection,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the projection: {reject:?}"),
        }
        let binding = ProjectionReadBinding::new(
            connection.clone(),
            store.clone() as Arc<dyn mindcore_spi::knowledge::DocumentStore>,
        );
        (dir, store, binding, connection, document)
    }

    /// What the probe observed about one paused search. A scenario may only judge the refusal
    /// meaningful when both pauses fired and both mutations ran: a search that refused before the
    /// ranking read never interleaved the drop, the rebuild or the restore, and its `ViewStale`
    /// proves nothing about them.
    #[derive(Debug, Default, PartialEq, Eq)]
    struct ProbeReport {
        /// Pause arrivals: 2 when the search passed the facts and the ranking pauses.
        pauses: usize,
        /// Mutation futures that ran to completion: 2 when the first mutation finished before the
        /// ranking read and the second finished before the witnessing pass.
        mutations: usize,
    }

    /// Run one search through its two pauses — after the facts pass and after the ranking read —
    /// mutating authority between them. The mutation futures run on this task only after the
    /// search reported it reached that phase, and each completes before its release, so every
    /// interleaving is deterministic. The report is the scenario's proof the interleaving actually
    /// happened. The probe lives in a task-local scope so a parallel non-probe test never enters
    /// this pause protocol.
    async fn drive_probe<Fut, F, G>(
        search: Fut,
        first: F,
        second: G,
    ) -> (Result<Vec<SearchHit>, KnowledgeError>, ProbeReport)
    where
        Fut: Future<Output = Result<Vec<SearchHit>, KnowledgeError>>,
        F: Future<Output = ()>,
        G: Future<Output = ()>,
    {
        let (tx, mut arrived) = tokio::sync::mpsc::unbounded_channel();
        let pauses = [
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        ];
        RANKING_PAUSE
            .scope((tx, pauses.clone()), async move {
                // Each mutation runs at most once, so pinning keeps the loop's repeated polls
                // legal.
                tokio::pin!(search, first, second);
                let mut report = ProbeReport::default();
                let answer = tokio::time::timeout(std::time::Duration::from_secs(10), async {
                    // The search may refuse before reaching a later pause, so the arrival signal
                    // races its completion; whichever comes first drives the next mutation or
                    // ends the probe.
                    let mut phase = 0usize;
                    loop {
                        tokio::select! {
                            biased;
                            answer = &mut search => break answer,
                            arrived = arrived.recv() => {
                                if arrived.is_none() {
                                    // The search ended without another pause.
                                    break tokio::time::timeout(
                                        std::time::Duration::from_secs(4),
                                        &mut search,
                                    )
                                    .await
                                    .expect("the ranked read finished");
                                }
                                report.pauses += 1;
                                match phase {
                                    0 => {
                                        first.as_mut().await;
                                        report.mutations += 1;
                                        pauses[0].notify_one();
                                    }
                                    1 => {
                                        second.as_mut().await;
                                        report.mutations += 1;
                                        pauses[1].notify_one();
                                    }
                                    _ => panic!(
                                        "the search reported a pause the probe does not have"
                                    ),
                                }
                                phase += 1;
                            }
                        }
                    }
                })
                .await
                .expect("the ranked read finished in time");
                (answer, report)
            })
            .await
    }

    /// One projection-only search through the probe, over the fixture's single pinned document.
    async fn search_paused<F, G>(
        binding: ProjectionReadBinding,
        document: &DocumentRef,
        first: F,
        second: G,
    ) -> (Result<Vec<SearchHit>, KnowledgeError>, ProbeReport)
    where
        F: Future<Output = ()>,
        G: Future<Output = ()>,
    {
        let candidates = vec![DocumentVersion {
            document: document.clone(),
            version: 1,
        }];
        let scope = ReadScope {
            mind: "spc_wren".to_owned(),
            collection: document.collection.clone(),
        };
        drive_probe(
            binding.search(&scope, &candidates, "keep", 10),
            first,
            second,
        )
        .await
    }

    /// One served search through the probe: the admitted wrapper derives the candidate set, ranks
    /// and limits, then re-derives the set at the ranking boundary.
    async fn admitted_search_paused<F, G>(
        binding: &ProjectionReadBinding,
        admission: &SqliteReadAdmission,
        collection: &str,
        limit: usize,
        first: F,
        second: G,
    ) -> (Result<Vec<SearchHit>, KnowledgeError>, ProbeReport)
    where
        F: Future<Output = ()>,
        G: Future<Output = ()>,
    {
        let scope = ReadScope {
            mind: "spc_wren".to_owned(),
            collection: collection.to_owned(),
        };
        let reader = AdmittedReadBinding { binding, admission };
        drive_probe(reader.search(Some(&scope), "keep", limit), first, second).await
    }

    /// The authority a served search needs: a registered Mind whose collection holds two published
    /// and projected documents, each with its own live disclosure record, and the reader's grant.
    async fn admitted_ranking_fixture() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        Arc<crate::knowledge::store::GitDocumentStore>,
        ProjectionReadBinding,
        mindcore_sqlite::ConnectionHandle,
        String,
    ) {
        use mindcore_base::boundary::CallerId;
        use mindcore_base::ids::MindId;
        use mindcore_spi::knowledge::StageRequest;
        use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};

        let dir = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let connection = authority.connection.clone();
        let collection = "mind:spc_wren".to_owned();
        // The registry row comes first: its collection must not already be occupied.
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the Mind");
        match mindcore_sqlite::minds::create(
            &mut tx,
            &mindcore_sqlite::minds::CreateMind {
                mind_id: Some(MindId::new("spc_wren")),
                display_name: None,
                owner: CallerId::new("p_reader"),
            },
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the Mind: {reject:?}"),
        }
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("the tenant store: {reject:?}"),
        };
        for entry_id in ["spec.first", "spec.second"] {
            let document = DocumentRef {
                collection: collection.clone(),
                entry_id: entry_id.to_owned(),
            };
            let body = format!(
                "---\ncanonical_path: docs/{entry_id}.md\nsummary: the alpha revision\n---\n\n\
                 # {entry_id}\n\n## rule {{#rule kind=policy}}\n\nkeep alpha days.\n"
            );
            let attempt = store.begin_attempt().await.expect("an attempt");
            let staged = store
                .stage(StageRequest {
                    document: &document,
                    path: &format!("docs/{entry_id}.md"),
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
            let mut lease = connection.acquire().await.expect("the tenant's connection");
            let mut tx = lease
                .begin_with("BEGIN IMMEDIATE")
                .await
                .expect("begin the disclosure row");
            match mindcore_sqlite::write_entry(
                &mut tx,
                &collection,
                KnowledgeEntry {
                    adoption_anchor: None,
                    body: KnowledgeEntryBody::default(),
                    canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                        .expect("a canonical name"),
                    created_at: None,
                    disclosure: None,
                    entry_id: entry_id.to_owned(),
                    entry_type: "spec".to_owned(),
                    extensions: Default::default(),
                    modules: Default::default(),
                    owner: None,
                    revision: None,
                    schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
                    source_anchor: None,
                    status: "confirmed".to_owned(),
                    updated_at: None,
                },
                None,
            )
            .await
            {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => panic!("the disclosure row: {reject:?}"),
            }
            tx.commit().await.expect("commit the disclosure row");
            drop(lease);
        }
        match crate::spoke::entry::catchup::catch_up_collection(
            &connection,
            store.as_ref(),
            &collection,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the projection: {reject:?}"),
        }
        let binding = ProjectionReadBinding::new(
            connection.clone(),
            store.clone() as Arc<dyn mindcore_spi::knowledge::DocumentStore>,
        );
        let database = authority.directory.join("authority.sqlite3");
        (dir, database, store, binding, connection, collection)
    }

    /// A concurrent reprojection cannot mix versions into an outline: the statement answers only
    /// the pinned version, and when the projection has moved the pinned bytes are compiled.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_outline_is_one_pinned_snapshot_under_a_concurrent_reprojection() {
        use mindcore_spi::knowledge::StageRequest;

        let (_dir, database, store, _binding, connection, collection) =
            admitted_ranking_fixture().await;
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: "spec.first".to_owned(),
        };
        let body = |marker: &str| {
            format!(
                "---\ncanonical_path: docs/spec.first.md\nsummary: the {marker} revision\n---\n\n\
                 # spec.first\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
            )
            .into_bytes()
        };
        // The fixture published v1; publish v2 and project it, so the head is v2.
        let attempt = store.begin_attempt().await.expect("an attempt");
        let second = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.first.md",
                bytes: &body("beta"),
                expected_base: Some(1),
                attempt: &attempt,
            })
            .await
            .expect("a staged second version");
        store
            .publish(&attempt, &second)
            .await
            .expect("the second head");
        match crate::spoke::entry::catchup::catch_up_collection(
            &connection,
            store.as_ref(),
            &collection,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the projection: {reject:?}"),
        }
        // The outline holds the read-only connection inside its read transaction, so the
        // reprojection runs on the tenant's single writer connection without a second writer.
        let reader = mindcore_sqlite::MindStore::open_read_only(&database)
            .await
            .expect("a read-only connection");
        let reader_binding = ProjectionReadBinding::new(
            reader.connection(),
            store.clone() as Arc<dyn mindcore_spi::knowledge::DocumentStore>,
        );
        let admission = SqliteReadAdmission::new(reader.connection(), "p_reader");
        let served = ServedLayeredRead {
            binding: reader_binding,
            admission,
            mind: "spc_wren".to_owned(),
            documents: store.clone() as Arc<dyn mindcore_spi::knowledge::DocumentStore>,
            services: HostServices::single_threaded(),
        };
        let (arrived, mut reached) = tokio::sync::mpsc::unbounded_channel();
        let release = Arc::new(tokio::sync::Notify::new());
        let outline = served.outline(&collection, "spec.first", 2, None, B_L1);
        let reproject = async {
            let _ = reached.recv().await;
            // A third version lands while the outline is paused, before its pinned read.
            let attempt = store.begin_attempt().await.expect("an attempt");
            let third = store
                .stage(StageRequest {
                    document: &document,
                    path: "docs/spec.first.md",
                    bytes: &body("gamma"),
                    expected_base: Some(2),
                    attempt: &attempt,
                })
                .await
                .expect("a staged third version");
            store
                .publish(&attempt, &third)
                .await
                .expect("the third head");
            match crate::spoke::entry::catchup::catch_up_collection(
                &connection,
                store.as_ref(),
                &collection,
            )
            .await
            {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => panic!("the reprojection: {reject:?}"),
            }
            release.notify_one();
        };
        let (answer, ()) = OUTLINE_PAUSE
            .scope((arrived, release.clone()), async move {
                tokio::join!(outline, reproject)
            })
            .await;
        let view = match answer {
            Ok(view) => view,
            Err(error) => panic!("the pinned outline: {error:?}"),
        };
        assert!(!view.sections.is_empty(), "the pinned version has sections");
        assert!(view.sections.iter().all(|entry| entry.handle.version == 2));
        let handle = view.sections[0].handle.clone();
        let hydrated = match served
            .reader()
            .hydrate(Some(&served.scope(&collection)), &handle)
            .await
        {
            Ok(hydrated) => hydrated,
            Err(error) => panic!("the pinned hydration: {error:?}"),
        };
        assert!(
            String::from_utf8_lossy(&hydrated.bytes).contains("beta"),
            "the pinned version's bytes, not the reprojected head's"
        );
        reader.close().await;
        connection.close().await.expect("the connection closes");
    }

    /// Retire one document's disclosure record: the authority that admitted it is gone.
    async fn revoke_disclosure(
        connection: &mindcore_sqlite::ConnectionHandle,
        collection: &str,
        entry_id: &str,
    ) {
        sqlx::query(
            "UPDATE knowledge_entries SET revoked_at = '2020-01-01T00:00:00Z' \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(collection)
        .bind(entry_id)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the revocation");
    }

    /// A candidate that loses its authorization between the candidate set's build and the ranking
    /// read cannot shape the page: it may have taken the only limit slot and its tokens were part
    /// of the ranking, and the per-hit drop cannot restore what it displaced. The served read
    /// re-derives the complete candidate set at the ranking boundary and refuses instead of
    /// answering a page that candidate decided.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_candidate_deauthorized_under_the_ranking_read_refuses() {
        let (_dir, _database, _store, binding, connection, collection) =
            admitted_ranking_fixture().await;
        let admission = SqliteReadAdmission::new(connection.clone(), "p_reader");
        let first_connection = connection.clone();
        let first_collection = collection.clone();
        let second_connection = connection.clone();
        let second_collection = collection.clone();
        let (answer, report) =
            admitted_search_paused(
                &binding,
                &admission,
                &collection,
                1,
                async move {
                    revoke_disclosure(&first_connection, &first_collection, "spec.first").await
                },
                async move {
                    revoke_disclosure(&second_connection, &second_collection, "spec.second").await
                },
            )
            .await;
        expect_full_interleaving(&report);
        match answer {
            Err(KnowledgeError::ViewStale) => {}
            other => panic!("a deauthorized candidate must refuse the page: {other:?}"),
        }
        connection.close().await.expect("the connection closes");
    }

    /// Every scenario's refusal is only evidence when the interleaving actually happened: both
    /// pauses fired and both mutations ran to completion, so the ranking read saw the first
    /// mutation committed and the witnessing pass saw the second.
    fn expect_full_interleaving(report: &ProbeReport) {
        assert_eq!(
            report,
            &ProbeReport {
                pauses: 2,
                mutations: 2,
            },
            "the search refused before the drop/rebuild/restore interleaving completed"
        );
    }

    /// A second version with the same section id and different tokens and spans.
    async fn reprojection_under_ranking_refuses() {
        use mindcore_spi::knowledge::StageRequest;

        let (_dir, store, binding, connection, document) = ranking_fixture().await;
        let attempt = store.begin_attempt().await.expect("an attempt");
        let (answer, report) = search_paused(
            binding,
            &document,
            async {
                let second = store
                    .stage(StageRequest {
                        document: &document,
                        path: "docs/spec.rules.md",
                        bytes: &bytes("beta"),
                        expected_base: Some(1),
                        attempt: &attempt,
                    })
                    .await
                    .expect("a staged second version");
                store
                    .publish(&attempt, &second)
                    .await
                    .expect("the second head");
                match crate::spoke::entry::catchup::catch_up_collection(
                    &connection,
                    store.as_ref(),
                    &document.collection,
                )
                .await
                {
                    SpokeResult::Ok(_) => {}
                    SpokeResult::Reject(reject) => panic!("the second projection: {reject:?}"),
                }
            },
            async {},
        )
        .await;
        expect_full_interleaving(&report);
        match answer {
            Err(KnowledgeError::ViewStale) => {}
            other => panic!(
                "a reprojection under the ranking read must refuse, not mix versions: {other:?}"
            ),
        }
        connection.close().await.expect("the connection closes");
    }

    /// A same-version, same-commit rebuild that changes the section's kind: the digest must catch
    /// it, because retrieval drops reserved hard-rule kinds before scoring.
    async fn kind_rebuild_under_ranking_refuses() {
        use mindcore_sqlite::projection::{read_document, replace_document, ProjectionRows};

        let (_dir, _store, binding, connection, document) = ranking_fixture().await;
        let (answer, report) = search_paused(
            binding,
            &document,
            async {
                let stored = match read_document(
                    &connection,
                    &document.collection,
                    &document.entry_id,
                )
                .await
                {
                    SpokeResult::Ok(Some(stored)) => stored,
                    SpokeResult::Ok(None) => panic!("the fixture's projection"),
                    SpokeResult::Reject(reject) => panic!("the projection read: {reject:?}"),
                };
                let cursor = stored.cursor.expect("the fixture's cursor");
                let mut rows = ProjectionRows {
                    document: stored.document,
                    sections: stored.sections,
                    document_index: stored.document_index,
                    section_index: stored.section_index,
                    vectors: stored.vectors,
                };
                for section in &mut rows.sections {
                    section.kind = "rule".to_owned();
                }
                match replace_document(&connection, Some(&cursor.fence()), &rows).await {
                    SpokeResult::Ok(true) => {}
                    SpokeResult::Ok(false) => panic!("the kind rebuild was fenced out"),
                    SpokeResult::Reject(reject) => panic!("the kind rebuild: {reject:?}"),
                }
            },
            async {},
        )
        .await;
        expect_full_interleaving(&report);
        match answer {
            Err(KnowledgeError::ViewStale) => {}
            other => {
                panic!("a same-version kind rebuild under the ranking read must refuse: {other:?}")
            }
        }
        connection.close().await.expect("the connection closes");
    }

    /// Round 3: an A→B→A restore. The excluded kind is in place during the ranking read and the
    /// admitted kind is back before the witnessing pass, so every content hash matches and only
    /// the rebuild stamps differ. The read must still refuse.
    async fn aba_restore_under_ranking_refuses() {
        use mindcore_sqlite::projection::{read_document, replace_document, ProjectionRows};

        let (_dir, _store, binding, connection, document) = ranking_fixture().await;
        let stored =
            match read_document(&connection, &document.collection, &document.entry_id).await {
                SpokeResult::Ok(Some(stored)) => stored,
                SpokeResult::Ok(None) => panic!("the fixture's projection"),
                SpokeResult::Reject(reject) => panic!("the projection read: {reject:?}"),
            };
        let fence = stored.cursor.expect("the fixture's cursor").fence();
        let mut excluded = ProjectionRows {
            document: stored.document.clone(),
            sections: stored.sections.clone(),
            document_index: stored.document_index.clone(),
            section_index: stored.section_index.clone(),
            vectors: stored.vectors.clone(),
        };
        for section in &mut excluded.sections {
            section.kind = "rule".to_owned();
        }
        let admitted = ProjectionRows {
            document: stored.document,
            sections: stored.sections,
            document_index: stored.document_index,
            section_index: stored.section_index,
            vectors: stored.vectors,
        };
        let (answer, report) = search_paused(
            binding,
            &document,
            async {
                match replace_document(&connection, Some(&fence), &excluded).await {
                    SpokeResult::Ok(true) => {}
                    other => panic!("the flip to the excluded kind: {other:?}"),
                }
            },
            async {
                match replace_document(&connection, Some(&fence), &admitted).await {
                    SpokeResult::Ok(true) => {}
                    other => panic!("the restore to the admitted kind: {other:?}"),
                }
            },
        )
        .await;
        expect_full_interleaving(&report);
        match answer {
            Err(KnowledgeError::ViewStale) => {}
            other => panic!(
                "an A→B→A restore under the ranking read must refuse, not answer the gap: \
                 {other:?}"
            ),
        }
        connection.close().await.expect("the connection closes");
    }

    /// Round 4: a rebuild's drop-and-replay reset. The drop commits before the ranking read, so
    /// ranking sees nothing, and the replay recreates the identical document before the witnessing
    /// pass. The read must refuse: a drop may reset the cursor, never the stamp.
    async fn drop_replay_under_ranking_refuses() {
        use mindcore_sqlite::projection::{
            drop_derived, read_document, replace_document, ProjectionRows,
        };

        let (_dir, _store, binding, connection, document) = ranking_fixture().await;
        let stored =
            match read_document(&connection, &document.collection, &document.entry_id).await {
                SpokeResult::Ok(Some(stored)) => stored,
                SpokeResult::Ok(None) => panic!("the fixture's projection"),
                SpokeResult::Reject(reject) => panic!("the projection read: {reject:?}"),
            };
        let rows = ProjectionRows {
            document: stored.document,
            sections: stored.sections,
            document_index: stored.document_index,
            section_index: stored.section_index,
            vectors: stored.vectors,
        };
        let (answer, report) = search_paused(
            binding,
            &document,
            async {
                match drop_derived(&connection).await {
                    SpokeResult::Ok(dropped) => {
                        assert!(
                            dropped.contains(&"projection_cursors".to_owned()),
                            "the drop took the cursors: {dropped:?}"
                        );
                    }
                    SpokeResult::Reject(reject) => panic!("the drop: {reject:?}"),
                }
            },
            async {
                match replace_document(&connection, None, &rows).await {
                    SpokeResult::Ok(true) => {}
                    other => panic!("the replay: {other:?}"),
                }
            },
        )
        .await;
        expect_full_interleaving(&report);
        match answer {
            Err(KnowledgeError::ViewStale) => {}
            other => panic!(
                "a drop-and-replay under the ranking read must refuse, not answer the gap: \
                 {other:?}"
            ),
        }
        connection.close().await.expect("the connection closes");
    }

    /// One canonical document whose `marker` revision carries distinct tokens and spans, so a
    /// mixed version is visible in the answer.
    fn bytes(marker: &str) -> Vec<u8> {
        format!(
            "---\ncanonical_path: docs/spec.rules.md\nsummary: the {marker} revision\n---\n\n\
             # spec.rules\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
        )
        .into_bytes()
    }
    /// QC3-05: a delete whose I2 settlement fails answers the failure, never the tombstone it
    /// published. The one-shot fault is consumed by that call; an explicit receipt request then
    /// repairs the row, and the replay returns the delete.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_delete_i2_failure_is_returned_and_a_later_receipt_repairs_it() {
        use mindcore_base::boundary::CallerId;
        use mindcore_base::ids::MindId;
        use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
        use mindcore_sqlite::{bind_caller, MindStore, RoutedKnowledgeStore};
        use spoke_operations::ScopedKnowledgePort;
        use spoke_schemas::Scope;

        let dir = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(dir.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let authority = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => panic!("acme: {reject:?}"),
        };
        let mind_store = MindStore::from_tenant(&authority, HostServices::single_threaded());
        let connection = mind_store.connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the Mind");
        match mindcore_sqlite::minds::create(
            &mut tx,
            &CreateMind {
                mind_id: Some(MindId::new("spc_i2")),
                display_name: None,
                owner: CallerId::new("p_i2"),
            },
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the Mind: {reject:?}"),
        }
        tx.commit().await.expect("commit the Mind");
        drop(lease);
        match crate::spoke::entry::activation::activate(&connection).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("activation: {reject:?}"),
        }
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind("grt_spc_i2_p_i2")
        .bind("spc_i2")
        .bind("p_i2")
        .bind(
            serde_json::to_string(&serde_json::json!(["knowledge_read", "knowledge_write"]))
                .expect("capabilities"),
        )
        .bind("2026-12-03T00:00:00.000Z")
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the grant");
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(crate::spoke::entry::TenantRepos::new(Arc::clone(
            &authorities,
        )));
        let split = Arc::new(crate::spoke::entry::split::SplitKnowledgePort::new(
            Arc::clone(&authorities),
            routed.clone(),
            Arc::clone(&repos),
        ));
        let port =
            MindKnowledgePort::new(Arc::clone(&authorities), Arc::clone(&repos), split, routed);
        let store = match repos.for_tenant("acme").await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("the tenant store: {reject:?}"),
        };
        let collection = knowledge_collection_of(&MindId::new("spc_i2"));
        let mut scope: Scope =
            serde_json::from_value(serde_json::json!({ "scope_id": "spc_i2" })).expect("scope");
        bind_caller(&mut scope, "p_i2", "acme", "1733020800000000000-1");
        let body = "---\ncanonical_path: docs/spec.i2\nsummary: the i2 revision\n---\n\n\
                    # spec.i2\n\n## rule {#rule kind=policy}\n\nkeep i2 days.\n";
        let entry: KnowledgeEntry = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": "spec.i2",
            "entry_type": "spec",
            "canonical_name": "spec.i2",
            "status": "confirmed",
            "body": {},
            "extensions": {
                "mindcore": { "request_id": "create-i2", "document": body }
            }
        }))
        .expect("the document entry");
        match port.put_scoped_knowledge_entry(&scope, entry, None).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the create: {reject:?}"),
        }
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: "spec.i2".to_owned(),
        };

        crate::spoke::entry::gate::faults::arm("gate-i2-single:p_i2/delete-i2");
        let reject = match port.delete_document(&scope, &document, "delete-i2").await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(deleted) => {
                panic!("an I2 failure must not answer a delete: {deleted:?}")
            }
        };
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "the failed settlement is this call's answer: {reject:?}"
        );
        let head = store
            .head(&document)
            .await
            .expect("the head")
            .expect("the tombstone");
        assert!(
            head.deleted,
            "the failed settlement still published the tombstone"
        );
        assert_eq!(head.version, 2);

        let repaired = match port.write_receipt(&scope, "delete-i2", None).await {
            SpokeResult::Ok(answer) => answer,
            SpokeResult::Reject(reject) => panic!("the receipt request: {reject:?}"),
        };
        assert!(
            repaired.written,
            "the receipt read repairs the failed I2 row"
        );
        match repaired.receipt {
            Receipt::Committed(outcomes) => {
                assert_eq!(outcomes.len(), 1);
                assert_eq!(outcomes[0].version, Some(2));
                assert!(outcomes[0].published);
            }
            other => panic!("the repaired receipt is committed: {other:?}"),
        }
        let replayed = match port.delete_document(&scope, &document, "delete-i2").await {
            SpokeResult::Ok(deleted) => deleted,
            SpokeResult::Reject(reject) => panic!("the replay: {reject:?}"),
        };
        assert_eq!(
            replayed.revision, 2,
            "the repaired delete replays its tombstone"
        );
        authorities.close_all().await;
    }

    /// Fix 3: the batch catalog is one admitted pinned read and one compilation for the whole
    /// document, never one read per section.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_batch_catalog_reads_the_pinned_document_once() {
        use mindcore_spi::knowledge::{
            AttemptCredential, BatchOutcome, ChangeEntry, DocumentDiff, DocumentHead,
            LineageRecord, StageRequest, StagedCandidate, StoreCapabilities,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingStore {
            inner: Arc<dyn DocumentStore>,
            reads: AtomicUsize,
        }

        #[async_trait]
        impl DocumentStore for CountingStore {
            fn capabilities(&self) -> StoreCapabilities {
                self.inner.capabilities()
            }

            async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
                self.inner.begin_attempt().await
            }

            async fn head(
                &self,
                document: &DocumentRef,
            ) -> Result<Option<DocumentHead>, KnowledgeError> {
                self.inner.head(document).await
            }

            async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
                self.reads.fetch_add(1, Ordering::SeqCst);
                self.inner.blob(version).await
            }

            async fn stage(
                &self,
                request: StageRequest<'_>,
            ) -> Result<StagedCandidate, KnowledgeError> {
                self.inner.stage(request).await
            }

            async fn publish(
                &self,
                attempt: &AttemptCredential,
                candidate: &StagedCandidate,
            ) -> Result<DocumentVersion, KnowledgeError> {
                self.inner.publish(attempt, candidate).await
            }

            async fn publish_batch(
                &self,
                operation_id: &str,
                attempt: &AttemptCredential,
                candidates: &[StagedCandidate],
                lineage: Option<&LineageRecord>,
                require_atomic: bool,
            ) -> Result<BatchOutcome, KnowledgeError> {
                self.inner
                    .publish_batch(operation_id, attempt, candidates, lineage, require_atomic)
                    .await
            }

            async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
                self.inner.discard(attempt).await
            }

            async fn lineage(
                &self,
                operation_id: &str,
            ) -> Result<Option<LineageRecord>, KnowledgeError> {
                self.inner.lineage(operation_id).await
            }

            async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
                self.inner.write_lineage(record).await
            }

            async fn changes(
                &self,
                document: &DocumentRef,
            ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
                self.inner.changes(document).await
            }

            async fn log(
                &self,
                from: &DocumentVersion,
                to: &DocumentVersion,
            ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
                self.inner.log(from, to).await
            }

            async fn diff(
                &self,
                from: &DocumentVersion,
                to: &DocumentVersion,
            ) -> Result<DocumentDiff, KnowledgeError> {
                self.inner.diff(from, to).await
            }
        }

        let (_dir, _database, store, binding, connection, collection) =
            admitted_ranking_fixture().await;
        let entry_id = "spec.many";
        let body = "---\ncanonical_path: docs/spec.many.md\nsummary: the many revision\n---\n\n\
                    # spec.many\n\n## alpha {#alpha kind=policy}\n\nalpha text\n\n\
                    ## beta {#beta kind=policy}\n\nbeta text\n\n\
                    ## gamma {#gamma kind=policy}\n\ngamma text\n";
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = store.begin_attempt().await.expect("an attempt");
        let staged = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.many.md",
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
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut tx = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the disclosure row");
        match mindcore_sqlite::write_entry(
            &mut tx,
            &collection,
            KnowledgeEntry {
                adoption_anchor: None,
                body: KnowledgeEntryBody::default(),
                canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                    .expect("a canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: entry_id.to_owned(),
                entry_type: "spec".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
                source_anchor: None,
                status: "confirmed".to_owned(),
                updated_at: None,
            },
            None,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the disclosure row: {reject:?}"),
        }
        tx.commit().await.expect("commit the disclosure row");
        drop(lease);
        match crate::spoke::entry::catchup::catch_up_collection(
            &connection,
            store.as_ref(),
            &collection,
        )
        .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => panic!("the projection: {reject:?}"),
        }

        let counting = Arc::new(CountingStore {
            inner: store as Arc<dyn DocumentStore>,
            reads: AtomicUsize::new(0),
        });
        let closing = connection.clone();
        let served = ServedLayeredRead {
            binding,
            admission: SqliteReadAdmission::new(connection, "p_reader"),
            mind: "spc_wren".to_owned(),
            documents: counting.clone() as Arc<dyn DocumentStore>,
            services: HostServices::single_threaded(),
        };
        let sections = match served.view_catalog(&collection, entry_id, 1).await {
            SpokeResult::Ok(sections) => sections,
            SpokeResult::Reject(reject) => panic!("the batch catalog: {reject:?}"),
        };
        assert_eq!(
            sections.len(),
            3,
            "every compiled section is in the catalog"
        );
        assert_eq!(
            counting.reads.load(Ordering::SeqCst),
            1,
            "one pinned read for the whole document"
        );
        closing.close().await.expect("the connection closes");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn vector_search_ranks_only_the_admitted_pinned_set() {
        let (_dir, _database, store, binding, connection, collection) =
            admitted_ranking_fixture().await;
        let identity = mindcore_spi::EmbeddingIdentity {
            provider_id: "test".to_owned(),
            model_id: "scripted".to_owned(),
            model_version: "1".to_owned(),
            dim: 2,
        };
        let (section_id, section_fingerprint): (String, String) = sqlx::query_as(
            "SELECT section_id, fingerprint FROM sections \
             WHERE collection = ?1 AND entry_id = 'spec.first' \
               AND kind NOT IN ('rule', 'rule.waivable', 'procedure') \
             ORDER BY byte_start, section_id LIMIT 1",
        )
        .bind(&collection)
        .fetch_one(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the fixture's ranked section");
        let embedding = match mindcore_sqlite::vectors::encode_vector(&[1.0, 0.0]) {
            SpokeResult::Ok(bytes) => bytes,
            SpokeResult::Reject(reject) => panic!("the fixture vector: {reject:?}"),
        };
        let hash = match mindcore_sqlite::vectors::identity_hash(
            &identity.provider_id,
            &identity.model_id,
            &identity.model_version,
            identity.dim,
        ) {
            SpokeResult::Ok(hash) => hash,
            SpokeResult::Reject(reject) => panic!("identity hash: {reject:?}"),
        };
        sqlx::query(
            "INSERT INTO vectors (collection, entry_id, section_id, section_fingerprint, \
             identity_hash, provider, model, model_version, dimensions, embedding) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )
        .bind(&collection)
        .bind("spec.first")
        .bind(&section_id)
        .bind(&section_fingerprint)
        .bind(hash)
        .bind(&identity.provider_id)
        .bind(&identity.model_id)
        .bind(&identity.model_version)
        .bind(identity.dim as i64)
        .bind(embedding)
        .execute(&mut *connection.acquire().await.expect("conn"))
        .await
        .expect("the vector row");

        let served = ServedLayeredRead {
            binding,
            admission: SqliteReadAdmission::new(connection.clone(), "p_reader"),
            mind: "spc_wren".to_owned(),
            documents: store.clone() as Arc<dyn DocumentStore>,
            services: HostServices::single_threaded(),
        };
        let scope = served.scope(&collection);
        let vector = VectorQuery {
            vector: vec![1.0, 0.0],
            identity,
        };
        let hits = served
            .search_with_vector(Some(&scope), "zebraquasar", Some(&vector), 10)
            .await
            .expect("the vector search");
        assert!(
            !hits.is_empty(),
            "the vector channel ranks the pinned section"
        );
        assert!(
            hits.iter()
                .all(|hit| hit.handle.document.entry_id == "spec.first"),
            "only the pinned document under the matching identity ranks: {hits:?}"
        );
        assert_eq!(
            hits,
            served
                .search_with_vector(Some(&scope), "zebraquasar", Some(&vector), 10)
                .await
                .expect("the repeated vector search"),
            "the ranking order is deterministic"
        );

        assert!(
            served
                .search_with_vector(Some(&scope), "zebraquasar", None, 10)
                .await
                .expect("the lexical search")
                .is_empty(),
            "without a vector the same query has no lexical match"
        );
        let lexical = served
            .reader()
            .search(Some(&scope), "keep", 10)
            .await
            .expect("the lexical path");
        assert!(
            lexical
                .iter()
                .any(|hit| hit.handle.document.entry_id == "spec.first")
                && lexical
                    .iter()
                    .any(|hit| hit.handle.document.entry_id == "spec.second"),
            "the existing lexical callers keep ranking both pinned documents: {lexical:?}"
        );

        revoke_disclosure(&connection, &collection, "spec.first").await;
        assert!(
            served
                .search_with_vector(Some(&scope), "zebraquasar", Some(&vector), 10)
                .await
                .expect("the search after revocation")
                .is_empty(),
            "a withheld document is outside the visible set even under vector similarity"
        );
        connection.close().await.expect("the connection closes");
    }
}
