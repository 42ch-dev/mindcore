//! One document store per tenant, opened by name and cached for the process's life.
//!
//! The SQLite crate keeps the pools and the path layout and never names `gix`; this module owns the
//! repository half of the tenant handle because only the entry layer depends on both crates. The
//! store is opened with [`GitDocumentStore::open`], so its recovery runs before the first request,
//! and one tenant's handle cannot reach another tenant's refs.
//!
//! Opening is lazy and cached, like the pool cache in [`TenantAuthorities`], and the cache is
//! bounded by the configured tenant set rather than by traffic.

use std::collections::BTreeMap;
use std::sync::Arc;

use mindcore_knowledge::store::GitDocumentStore;
use mindcore_sqlite::{storage_leaf, TenantAuthorities};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use tokio::sync::Mutex;

/// The document stores behind one tenant authority set, one per tenant.
pub struct TenantRepos {
    authorities: Arc<TenantAuthorities>,
    opened: Mutex<BTreeMap<String, Arc<GitDocumentStore>>>,
}

impl TenantRepos {
    pub fn new(authorities: Arc<TenantAuthorities>) -> Self {
        Self {
            authorities,
            opened: Mutex::new(BTreeMap::new()),
        }
    }

    /// The tenant's document store, created and recovered on first use.
    ///
    /// The cache lock is held across the open, so two concurrent callers cannot build two stores
    /// for one tenant — and two recovery passes cannot race on one repository.
    pub async fn for_tenant(&self, tenant: &str) -> SpokeResult<Arc<GitDocumentStore>> {
        let mut opened = self.opened.lock().await;
        if let Some(store) = opened.get(tenant) {
            return SpokeResult::Ok(Arc::clone(store));
        }
        let db = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let store = match storage_leaf(&db.directory, "knowledge.git") {
            SpokeResult::Ok(path) => {
                // A repository that already exists is claimed before its open: `init` runs recovery,
                // which moves refs, so a hard link into another tenant's repository must be refused
                // before the first read rather than after it.
                if let SpokeResult::Reject(reject) = self.authorities.claim_leaf(tenant, &path) {
                    return SpokeResult::Reject(reject);
                }
                match GitDocumentStore::init(&path) {
                    Ok(store) => {
                        // The init created a directory that was absent: register its identity so a
                        // later tenant that hard-links it is refused by the same registry.
                        if let SpokeResult::Reject(reject) =
                            self.authorities.claim_leaf(tenant, &path)
                        {
                            return SpokeResult::Reject(reject);
                        }
                        Arc::new(store)
                    }
                    Err(error) => {
                        return spoke_reject(
                            SpokeRejectCode::InternalError,
                            format!(
                            "the document store for tenant {tenant} could not be opened: {error}"
                        ),
                            None,
                        )
                    }
                }
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        opened.insert(tenant.to_string(), Arc::clone(&store));
        SpokeResult::Ok(store)
    }

    /// Every configured tenant's store, in tenant order: the startup warm before a socket is bound.
    pub async fn open_all(&self) -> SpokeResult<Vec<String>> {
        let tenants = match self.authorities.open_all().await {
            SpokeResult::Ok(tenants) => tenants,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for tenant in &tenants {
            if let SpokeResult::Reject(reject) = self.for_tenant(tenant).await {
                return SpokeResult::Reject(reject);
            }
        }
        SpokeResult::Ok(tenants)
    }
}
