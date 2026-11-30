//! The one served knowledge port a face installs, and the grant check it and the later served
//! faces share.
//!
//! SPOKE's [`ScopedKnowledgePort`] carries no principal, so the store cannot know whose grant to
//! read. The admission callback that does know the peer binds the caller into the scope it
//! returns (`mindcore_sqlite::bind_caller`); this port reads that binding back and authorizes
//! every operation on the caller's own live grant in the Mind's space, through the adapter's own
//! evaluation ([`crate::admission`]), never a second copy of it. Grant evaluation belongs to the
//! protocol adapter, not to the storage crate (`2026-11-20-storage-ir-layering.md`), which is why
//! the guard lives here rather than inside `RoutedKnowledgeStore`.
//!
//! A scope with no binding, a caller with no live grant in the Mind's space and a caller whose
//! grant does not cover the operation answer one fixed `NOT_AUTHORIZED` with no `details`, in
//! Connect's own admission-deny words. No answer names the caller, the capability or the space.

use async_trait::async_trait;
use chrono::Utc;
use sqlx::{Sqlite, Transaction};
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::Arc;

use mindcore_base::ids::SpaceId;
use mindcore_knowledge::store::Attribution;
use mindcore_knowledge::CanonicalCompiler;
use mindcore_spi::knowledge::{Compiler, DocumentRef, DocumentStore, DocumentVersion};
use mindcore_sqlite::entry::{read_claim, Claim, ClaimTarget};
use mindcore_sqlite::{
    bound_caller, bound_tenant, validate_admission_scope, TenantAuthorities, TenantDb,
};
use spoke_operations::{
    spoke_reject, GrantRequirement, ScopedKnowledgePort, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::{KnowledgeEntry, Scope};

use crate::admission;
use crate::entry::routing::{self, Reading};
use crate::entry::TenantRepos;
use crate::{KNOWLEDGE_READ, KNOWLEDGE_WRITE};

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
    let rows = match mindcore_sqlite::decodable_grants(tx, space, Some(principal)).await {
        Ok(rows) => rows,
        Err(_) => return storage_unavailable(),
    };
    let now = Utc::now();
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
    store: Arc<dyn ScopedKnowledgePort + Send + Sync>,
    repos: Arc<TenantRepos>,
}

impl MindKnowledgePort {
    /// The port over a tenant cache and the storage port it wraps.
    ///
    /// The document stores are composed here from the same cache: a read that a claim routes to
    /// the file store needs that tenant's repository, and a host has no second handle to hand it.
    /// Opening is lazy and cached by [`TenantRepos`], so a tenant that never holds a document
    /// never opens a repository, and the cache is bounded by the configured tenant set.
    pub fn new(
        authorities: Arc<TenantAuthorities>,
        store: Arc<dyn ScopedKnowledgePort + Send + Sync>,
    ) -> Self {
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        Self {
            authorities,
            store,
            repos,
        }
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
                tenant: tenant.to_string(),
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

    /// The caller's own live grant covering every named capability, on the tenant's pool.
    async fn granted(admitted: &Admitted, scope: &Scope, capabilities: &[&str]) -> SpokeResult<()> {
        let selected = &admitted.authority;
        let space = SpaceId::new(scope.scope_id.as_str());
        let mut tx = match selected.pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        if let SpokeResult::Reject(reject) =
            authorize_knowledge(&mut tx, &admitted.principal, &space, capabilities).await
        {
            return SpokeResult::Reject(reject);
        }
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(()),
            Err(_) => storage_unavailable(),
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
        let claim = read_claim(&admitted.authority.pool, &collection, entry_id).await;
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
            routing::Route::Sqlite | routing::Route::Absent => None,
        };
        match routing::resolve(route, head.is_some()) {
            Reading::File => {
                let head = match head {
                    Some(head) => head,
                    // A `published` claim with no head is a state no rule writes; the id owns
                    // nothing to serve, and answering that is better than a storage refusal.
                    None => return absent(entry_id),
                };
                let document = match served_document(&head, entry_id).await {
                    SpokeResult::Ok(document) => document,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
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

    /// The head a claimed id's read needs, without creating or recovering a repository.
    ///
    /// A reservation exists before its attempt and its repository do (§2.2, I1 → fence), so this
    /// probe must not initialize one: an id no head names answers absent, and paying for a store
    /// open — and worse, answering its failure instead — would turn a routing decision into a
    /// storage one. An absent repository is therefore no head; one that exists but cannot be read
    /// is still a real refusal.
    async fn served_head(
        &self,
        admitted: &Admitted,
        collection: &str,
        entry_id: &str,
    ) -> SpokeResult<Option<ServedHead>> {
        let repository = &admitted.authority.repo_path;
        if std::fs::symlink_metadata(repository).is_err() {
            return SpokeResult::Ok(None);
        }
        let store = match self.repos.for_tenant(&admitted.tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = document(collection, entry_id);
        // One commit read answers the version, the bytes and the attribution together, so the
        // repair's proof and the served document cannot come from two different commits.
        let head = match store.head_attribution(&document) {
            Ok(Some(head)) => head,
            Ok(None) => return SpokeResult::Ok(None),
            Err(_) => return storage_unavailable(),
        };
        let bytes = match store
            .blob(&DocumentVersion {
                document,
                version: head.head.version,
            })
            .await
        {
            Ok(bytes) => bytes,
            Err(_) => return storage_unavailable(),
        };
        SpokeResult::Ok(Some(ServedHead {
            version: head.head.version,
            deleted: head.head.deleted,
            bytes,
            attribution: head.attribution,
        }))
    }

    /// The I2 repair that follows a served head: `reserved → published`, in its own transaction.
    ///
    /// The proof is the head this read just observed, which is the strongest evidence there is;
    /// [`publish_claim`](mindcore_sqlite::entry::publish_claim) re-checks that the claim is still
    /// this request's own reservation, so a concurrent release or publish leaves it untouched and
    /// answers no error. A repair that cannot be written is not allowed to fail the read: the
    /// document is already served, and the next read repairs again.
    async fn repair(&self, admitted: &Admitted, claim: &Claim, collection: &str, entry_id: &str) {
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
            &admitted.authority.pool,
            principal,
            request,
            &target,
        )
        .await;
    }
}

/// What an authorized call carries forward: the caller, its tenant, and that tenant's authority.
struct Admitted {
    principal: String,
    tenant: String,
    authority: Arc<TenantDb>,
}

/// The Mind's registered knowledge collection, on the tenant's authority.
async fn registered_collection(authority: &TenantDb, mind: &str) -> SpokeResult<String> {
    match mindcore_sqlite::minds::registered_collection(&authority.pool, mind).await {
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
async fn served_document(head: &ServedHead, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
    if head.deleted {
        return absent(entry_id);
    }
    let compilation = match CanonicalCompiler.compile(&head.bytes) {
        Ok(compilation) => compilation,
        Err(_) => return storage_unavailable(),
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
const DOCUMENT_TYPE: &str = "spec";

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
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        self.read(scope, entry_id).await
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
        match self
            .authorize(scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
            .await
        {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.store
            .put_scoped_knowledge_entry(scope, entry, expected_base_revision)
            .await
    }

    /// The list is unchanged: it serves the registered collection's rows, and a document is not a
    /// row, so no claim is consulted (§4, last paragraph).
    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        match self.authorize(scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.store.list_scoped_knowledge_entries(scope).await
    }
}
