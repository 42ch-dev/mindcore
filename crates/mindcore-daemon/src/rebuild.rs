//! The `rebuild` subcommand's work: one tenant's derived projection, dropped and replayed.
//!
//! The tenant must already exist. [`TenantAuthorities::for_tenant`] creates a tenant on demand,
//! so a command that opened it first would materialize a misspelled tenant — a fresh authority
//! database and repository — and report a successful rebuild of nothing. The store lock is taken
//! because a rebuild writes the tenant database a serving daemon projects into: two writers
//! racing one tenant's fences is exactly what the lock exists to refuse.

use std::path::Path;
use std::sync::Arc;

use mindcore_spoke::entry::{rebuild, TenantRepos};
use mindcore_sqlite::TenantAuthorities;
use spoke_operations::SpokeResult;

use crate::lock::{self, StoreLock};
use crate::DaemonError;

/// What one rebuild of one tenant did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// The derived tables the tenant's database held and the rebuild emptied.
    pub dropped: usize,
    /// The documents the replay projected, one entry per version its cursor moved to.
    pub replayed: usize,
}

/// Rebuild `tenant` under the authority root `config_path` names, and answer what it did.
///
/// A tenant the root does not already hold is refused before anything is created; a lock another
/// process holds is refused as [`DaemonError::LockHeld`], and every other refusal is
/// [`DaemonError::Store`].
pub async fn rebuild(config_path: &Path, tenant: &str) -> Result<Report, DaemonError> {
    let config = crate::config::load(config_path)?;
    let store_path = lock::canonical_store_path(&config.store_path)?;
    let _lock = StoreLock::acquire(&store_path)?;
    let authorities = Arc::new(match TenantAuthorities::open(store_path).await {
        SpokeResult::Ok(authorities) => authorities,
        SpokeResult::Reject(reject) => {
            return Err(DaemonError::Store(format!(
                "{}: {}",
                reject.code, reject.message
            )))
        }
    });
    if !authorities.tenant_exists(tenant) {
        return Err(DaemonError::Store(format!(
            "tenant {tenant} was not found under this authority root; nothing was created or \
             rebuilt"
        )));
    }
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let pool = match authorities.for_tenant(tenant).await {
        SpokeResult::Ok(db) => db.pool.clone(),
        SpokeResult::Reject(reject) => {
            return Err(DaemonError::Store(format!(
                "{}: {}",
                reject.code, reject.message
            )))
        }
    };
    let store = match repos.for_tenant(tenant).await {
        SpokeResult::Ok(store) => store,
        SpokeResult::Reject(reject) => {
            return Err(DaemonError::Store(format!(
                "{}: {}",
                reject.code, reject.message
            )))
        }
    };
    let outcome = match rebuild::rebuild(&pool, store.as_ref()).await {
        SpokeResult::Ok(outcome) => outcome,
        SpokeResult::Reject(reject) => {
            return Err(DaemonError::Store(format!(
                "{}: {}",
                reject.code, reject.message
            )))
        }
    };
    Ok(Report {
        dropped: outcome.dropped.len(),
        replayed: outcome
            .collections
            .iter()
            .map(|collection| collection.documents.len())
            .sum(),
    })
}
