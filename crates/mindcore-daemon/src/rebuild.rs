//! The `rebuild` subcommand's work: one tenant's derived projection, dropped and replayed.
//!
//! The tenant must already exist. [`TenantAuthorities::for_tenant`] creates a tenant on demand,
//! so a command that opened it first would materialize a misspelled tenant — a fresh authority
//! database and repository — and report a successful rebuild of nothing. The store lock is taken
//! because a rebuild writes the tenant database a serving daemon projects into: two writers
//! racing one tenant's fences is exactly what the lock exists to refuse.

use std::path::Path;
use std::sync::Arc;

use mindcore_runtime::spoke::entry::{rebuild, TenantRepos};
use mindcore_sqlite::TenantAuthorities;
use spoke_operations::SpokeResult;

use crate::lock::{self, StoreLock};
use crate::DaemonError;

/// What one rebuild of one tenant did.
#[derive(Clone, Debug)]
pub struct Report {
    /// The derived tables the tenant's database held and the rebuild emptied.
    pub dropped: usize,
    /// The documents the replay projected, one entry per version its cursor moved to.
    pub replayed: usize,
    /// The anchors the evidence pass could not classify — owner kind, identity, section and
    /// cited version — reported to the operator, never silently dropped (D25).
    pub unclassifiable: Vec<mindcore_runtime::spoke::entry::evidence::Unclassifiable>,
}

/// Rebuild `tenant` under the authority root `config_path` names, and answer what it did.
///
/// The tenant's existence is the command's first check, judged from the config's raw root path
/// before the lock is taken or anything is opened: `for_tenant` creates a tenant on demand, so a
/// misspelled tenant must be refused before the lock's file or the root's directories exist, or
/// the refusal would leave files behind and its message would be untrue. A lock another process
/// holds is refused as [`DaemonError::LockHeld`]; every other refusal is [`DaemonError::Store`].
pub async fn rebuild(config_path: &Path, tenant: &str) -> Result<Report, DaemonError> {
    let config = crate::config::load(config_path)?;
    if !TenantAuthorities::tenant_exists_at(&config.store_path, tenant) {
        return Err(DaemonError::Store(format!(
            "tenant {tenant} was not found under this authority root; nothing was created or \
             rebuilt"
        )));
    }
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
    let repos = TenantRepos::new(Arc::clone(&authorities));
    let connection = match authorities.for_tenant(tenant).await {
        SpokeResult::Ok(db) => db.connection.clone(),
        SpokeResult::Reject(reject) => {
            return Err(DaemonError::Store(format!(
                "tenant {tenant}: {}",
                crate::serve::open_reason(&reject)
            )))
        }
    };
    let store = match repos.for_tenant(tenant).await {
        SpokeResult::Ok(store) => store,
        SpokeResult::Reject(reject) => {
            let _ = connection.close().await;
            return Err(DaemonError::Store(format!(
                "{}: {}",
                reject.code, reject.message
            )));
        }
    };
    let outcome = match rebuild::rebuild(&connection, store.as_ref()).await {
        SpokeResult::Ok(outcome) => outcome,
        SpokeResult::Reject(reject) => {
            let _ = connection.close().await;
            return Err(DaemonError::Store(format!(
                "{}: {}",
                reject.code, reject.message
            )));
        }
    };
    let _ = connection.close().await;
    Ok(Report {
        dropped: outcome.dropped.len(),
        replayed: outcome
            .collections
            .iter()
            .map(|collection| collection.documents.len())
            .sum(),
        unclassifiable: outcome.unclassifiable,
    })
}
