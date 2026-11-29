//! One authority database per tenant, opened by name.
//!
//! The daemon's `store_path` is the root directory; each tenant's rows and its bare document
//! repository live under `<root>/tenants/<tenant>/`. The tenant is a directory component, so a
//! handle that names one tenant cannot reach another's rows or refs: the file is the boundary,
//! which is why the entry tables carry no tenant column.
//!
//! Opening is lazy and cached for the process's life. The tenant set is the configured peer set,
//! so the cache is bounded by configuration rather than by traffic, and no eviction runs.
//!
//! Paths are canonical the moment they are adopted: a linked tenant directory, or two directories
//! resolving to one, would otherwise hand two cache keys one authority file and one repository.
//! Distinct configured tenants that resolve to the same canonical directory are a configuration
//! error and are refused, not shared. The same holds one level down: a leaf that aliases another
//! tenant's `authority.sqlite3` or `knowledge.git` is refused by [`storage_leaf`] at the boundary
//! that opens it.
//!
//! A canonical path is not the whole boundary, because a hard link keeps its path and still names
//! one file. Each opened leaf is therefore also claimed by its storage identity — `(device, inode)`
//! — in [`TenantAuthorities`], which refuses a leaf whose identity the process already holds under
//! a different tenant. The claim is taken once the leaf exists and before the first statement runs
//! on its pool or its repository handle is retained, so no two tenants can reach one database or
//! one repository through a link of any kind.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::sqlite::SqlitePoolOptions;
use sqlx::SqlitePool;

use crate::store::{authority_options, MIGRATOR};

/// The directory under the authority root that holds one directory per tenant.
const TENANTS: &str = "tenants";

/// Longest tenant token, in bytes.
const MAX_TENANT: usize = 63;

/// The file identity of one opened leaf: `(device, inode)`.
///
/// Two names for one file share this pair whatever the path says, which is what a hard link is;
/// see [`TenantAuthorities::claim_leaf`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct StorageIdentity {
    pub device: u64,
    pub inode: u64,
}

/// The identity of `path`, read without following a link.
///
/// An absent leaf answers `None`: the open that follows creates it, and the caller takes the
/// identity again once it exists ([`TenantAuthorities::claim_leaf`] is called after the file is
/// created, never before).
#[cfg(unix)]
pub fn storage_identity(path: &Path) -> std::io::Result<Option<StorageIdentity>> {
    match std::fs::symlink_metadata(path) {
        Ok(file) => Ok(Some(StorageIdentity {
            device: file.dev(),
            inode: file.ino(),
        })),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// shortcut: no portable file identity outside unix, so the registry holds nothing there; add a
// Windows identity (volume serial + file index) when a Windows target ships.
#[cfg(not(unix))]
pub fn storage_identity(_path: &Path) -> std::io::Result<Option<StorageIdentity>> {
    Ok(None)
}

/// One tenant's authority: its migrated database pool and the path its document repository
/// lives at.
///
/// Reachable only through [`TenantAuthorities::for_tenant`], so a statement that wants a pool
/// must name a tenant first. That is the static form of "selection precedes every query".
pub struct TenantDb {
    pub tenant: String,
    pub pool: SqlitePool,
    /// This tenant's directory, canonical: no link and no `..` survives in it.
    pub directory: PathBuf,
    /// This tenant's bare document repository, beside its authority database.
    pub repo_path: PathBuf,
}

/// The tenant authorities under one root, each opened on first use and cached.
///
/// The set of storage identities the process holds is shared by every clone, so the repository
/// cache in another crate sees the claims the pool cache made.
#[derive(Clone)]
pub struct TenantAuthorities {
    /// `<root>/tenants`, canonical once at open, so every tenant directory is compared on the
    /// same resolved form.
    tenants: PathBuf,
    opened: Arc<tokio::sync::Mutex<BTreeMap<String, Arc<TenantDb>>>>,
    /// The `(device, inode)` of every leaf this process holds, under the tenant that holds it.
    /// A leaf whose identity is already here under another tenant is refused, which is the check a
    /// canonical path cannot make: a hard link keeps its path and still names one file.
    identities: Arc<std::sync::Mutex<BTreeMap<StorageIdentity, (String, PathBuf)>>>,
}

impl TenantAuthorities {
    /// Adopt `root` as the authority root and create `<root>/tenants` beneath it.
    ///
    /// The tenant directory is canonicalized once here, so every later tenant path is compared on
    /// its resolved form and a linked component cannot make two names one directory. A root that
    /// cannot be created is an environment fault, not a caller's mistake: no wire member names it.
    pub async fn open(root: PathBuf) -> SpokeResult<Self> {
        let tenants = root.join(TENANTS);
        if let Err(error) = std::fs::create_dir_all(&tenants) {
            return unopenable(&tenants, &error.to_string());
        }
        let tenants = match std::fs::canonicalize(&tenants) {
            Ok(canonical) => canonical,
            Err(error) => return unopenable(&tenants, &error.to_string()),
        };
        SpokeResult::Ok(Self {
            tenants,
            opened: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
            identities: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
        })
    }

    /// The tenant's authority, created and migrated on first use.
    ///
    /// A tenant name that is not one directory component is refused before any path is built, so
    /// no name can select a directory outside `<root>/tenants`. The cache lock is held across the
    /// open, so two concurrent callers cannot build two pools for one tenant.
    ///
    /// The directory is canonicalized and must be a direct child of the root: a symbolic link is
    /// refused rather than followed, because a link would let one tenant name another tenant's
    /// authority file and repository. For the same reason a directory another name already
    /// resolved to is refused — two configured tenants pointing at one directory is a
    /// configuration error, and sharing it would defeat the one-handle-per-tenant guarantee.
    ///
    /// An invalid name answers `INTERNAL_ERROR`: config load refuses a peer row's invalid token
    /// before a peer can carry one, so reaching this guard is a deployment fault, not caller input.
    pub async fn for_tenant(&self, tenant: &str) -> SpokeResult<Arc<TenantDb>> {
        if !is_tenant_token(tenant) {
            return invalid_tenant(tenant);
        }
        let mut opened = self.opened.lock().await;
        if let Some(db) = opened.get(tenant) {
            return SpokeResult::Ok(Arc::clone(db));
        }
        let directory = self.tenants.join(tenant);
        if let Err(error) = std::fs::create_dir_all(&directory) {
            return unopenable(&directory, &error.to_string());
        }
        let canonical = match std::fs::canonicalize(&directory) {
            Ok(canonical) => canonical,
            Err(error) => return unopenable(&directory, &error.to_string()),
        };
        // A path that resolves to anything but its own direct child is a link into another
        // tenant's directory: refuse it instead of handing two names one authority file.
        if canonical != directory {
            return unopenable(
                &directory,
                "the tenant directory is a link or resolves outside the tenant root",
            );
        }
        let db = match open_tenant(tenant, &canonical, self).await {
            SpokeResult::Ok(db) => Arc::new(db),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        opened.insert(tenant.to_string(), Arc::clone(&db));
        SpokeResult::Ok(db)
    }

    /// Claim one opened leaf for `tenant` by its storage identity, in the process-wide registry.
    ///
    /// The leaf must exist: call this once the open created it and before the first statement runs
    /// on its pool or its handle is retained. An identity already held under another tenant is
    /// refused — that is a hard link, which keeps its own path and canonical form and would
    /// otherwise hand two tenants one database or one repository. Claiming the same leaf again
    /// under the same tenant is the idempotent re-open.
    ///
    /// The refusal is the same `INTERNAL_ERROR` a leaf outside its directory gets: no wire member
    /// selects a tenant's storage, so reaching this is a deployment fault, and the message names
    /// both tenants and both paths.
    pub fn claim_leaf(&self, tenant: &str, leaf: &Path) -> SpokeResult<()> {
        let identity = match storage_identity(leaf) {
            Ok(Some(identity)) => identity,
            Ok(None) => return SpokeResult::Ok(()),
            Err(error) => return unopenable(leaf, &error.to_string()),
        };
        let mut held = match self.identities.lock() {
            Ok(held) => held,
            Err(poisoned) => poisoned.into_inner(),
        };
        match held.get(&identity) {
            Some((holder, first)) if holder != tenant => unopenable(
                leaf,
                &format!(
                    "its storage identity is already held by tenant {holder} at {}",
                    first.display()
                ),
            ),
            Some(_) => SpokeResult::Ok(()),
            None => {
                held.insert(identity, (tenant.to_string(), leaf.to_path_buf()));
                SpokeResult::Ok(())
            }
        }
    }

    /// Open every tenant directory under the root and return their names in path order.
    ///
    /// This is the startup warm: a peer never pays for a first-use open, and no write can race
    /// its tenant's activation.
    pub async fn open_all(&self) -> SpokeResult<Vec<String>> {
        let entries = match std::fs::read_dir(&self.tenants) {
            Ok(entries) => entries,
            Err(error) => return unopenable(&self.tenants, &error.to_string()),
        };
        let mut names = Vec::new();
        for entry in entries {
            let entry = match entry {
                Ok(entry) => entry,
                Err(error) => return unopenable(&self.tenants, &error.to_string()),
            };
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                return unopenable(&path, "the directory name is not UTF-8");
            };
            if !is_tenant_token(&name) {
                return unopenable(&path, "the directory name is not a tenant id");
            }
            names.push(name);
        }
        names.sort();
        for name in &names {
            if let SpokeResult::Reject(reject) = self.for_tenant(name).await {
                return SpokeResult::Reject(reject);
            }
        }
        SpokeResult::Ok(names)
    }
}

/// Open and migrate one tenant directory's authority database.
///
/// The database leaf is claimed by its storage identity **after** the open created the file and
/// **before** the migration's first statement runs, so a hard link into another tenant's
/// `authority.sqlite3` is refused without that database ever being written through this handle.
async fn open_tenant(
    tenant: &str,
    directory: &Path,
    authorities: &TenantAuthorities,
) -> SpokeResult<TenantDb> {
    let path = match storage_leaf(directory, "authority.sqlite3") {
        SpokeResult::Ok(path) => path,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let repo_path = match storage_leaf(directory, "knowledge.git") {
        SpokeResult::Ok(path) => path,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // A leaf that already exists is claimed before the pool opens it: `connect_with` sets
    // `journal_mode=Wal`, which writes to the file, so the identity has to be taken first.
    if let SpokeResult::Reject(reject) = authorities.claim_leaf(tenant, &path) {
        return SpokeResult::Reject(reject);
    }
    let pool = match SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(authority_options(&path))
        .await
    {
        Ok(pool) => pool,
        Err(error) => return unopenable(&path, &error.to_string()),
    };
    // The open created a leaf that was absent: claim it now, before the migration writes.
    if let SpokeResult::Reject(reject) = authorities.claim_leaf(tenant, &path) {
        pool.close().await;
        return SpokeResult::Reject(reject);
    }
    if let Err(error) = MIGRATOR.run(&pool).await {
        pool.close().await;
        return unopenable(&path, &error.to_string());
    }
    // `crate::entry::activate` is the seed transaction; starting it here rather than at
    // `for_tenant`'s return keeps this module to the open policy and leaves the call site to the
    // activation task, which owns the marker's gate.
    SpokeResult::Ok(TenantDb {
        tenant: tenant.to_string(),
        pool,
        directory: directory.to_path_buf(),
        repo_path,
    })
}

/// Resolve one storage leaf of a tenant directory, refusing a leaf that is a link out of it.
///
/// A tenant's `authority.sqlite3` and `knowledge.git` are reached by joining its canonical
/// directory, so only the leaf itself can still alias another tenant's file: SQLite would open
/// that other database under this tenant's cache key, and the repository open would recover and
/// then move another tenant's refs. An absent leaf is fine — the open creates it. Callers guard at
/// the boundary that opens the leaf, because that is the instant the path is acted on.
pub fn storage_leaf(directory: &Path, name: &str) -> SpokeResult<PathBuf> {
    let leaf = directory.join(name);
    match std::fs::symlink_metadata(&leaf) {
        Ok(_) => match std::fs::canonicalize(&leaf) {
            // `directory` is canonical, so containment is a plain prefix test on resolved paths.
            Ok(canonical) if canonical.starts_with(directory) => SpokeResult::Ok(canonical),
            Ok(_) => unopenable(
                &leaf,
                "the storage path resolves outside the tenant directory",
            ),
            Err(error) => unopenable(&leaf, &error.to_string()),
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => SpokeResult::Ok(leaf),
        Err(error) => unopenable(&leaf, &error.to_string()),
    }
}

/// Whether `tenant` is one directory component: `^[a-z0-9][a-z0-9_-]{0,62}$`.
///
/// The token grammar also keeps a name from being `.`, `..` or a path with a separator, so no
/// tenant can name a directory outside `<root>/tenants`.
pub fn is_tenant_token(tenant: &str) -> bool {
    let bytes = tenant.as_bytes();
    let Some((first, rest)) = bytes.split_first() else {
        return false;
    };
    if !(first.is_ascii_lowercase() || first.is_ascii_digit()) || tenant.len() > MAX_TENANT {
        return false;
    }
    rest.iter().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'_' || *byte == b'-'
    })
}

/// The one answer a path the daemon cannot use gives: no wire member selects it.
fn unopenable<T>(path: &Path, reason: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "the tenant authority {} could not be opened: {reason}",
            path.display()
        ),
        None,
    )
}

/// A tenant name outside the token grammar never reaches a path: config load refuses an invalid
/// token before a peer can carry it, so this guard is the deployment fault the layout relies on.
fn invalid_tenant<T>(tenant: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{tenant:?} is not a tenant id: `^[a-z0-9][a-z0-9_-]{{0,62}}$`"),
        None,
    )
}
