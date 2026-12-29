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
//! a different tenant. The leaf is created (file or directory), claimed, and only then initialized,
//! so the claim precedes the first statement on its pool and the first read of its repository. The
//! registration is `pending` until that handle exists and `committed` afterwards: a pending one is
//! shared by every open of its tenant and released by the last of them, so one open's failure never
//! frees an identity a live open still uses, and a committed one is held for the process's life.
//! No two tenants can reach one database or one repository through a link of any kind.

use std::collections::btree_map::Entry;
use std::collections::BTreeMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};

use crate::connection::{AccessMode, ConnectionHandle};
use crate::open_lock::{
    canonical_database_path, check_database_leaf, OpenLock, OwnerGuard, OwnerToken, WriterLock,
};
use crate::store::{
    initialize_auto, initialize_locked, initialize_read_only, initialize_shared_sqlite,
    startup_worker, try_promote_connection, worker_failure, Ack, Answer, OpenMode,
};
use crate::StoreError;

/// The directory under the authority root that holds one directory per tenant.
const TENANTS: &str = "tenants";

/// A tenant's authority database, the leaf `for_tenant` creates and migrates on first use.
pub(crate) const AUTHORITY_DB: &str = "authority.sqlite3";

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
/// An absent leaf answers `None`; the open creates it and claims what it created, because a leaf
/// has no identity to claim until it exists.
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

#[cfg(any(windows, test))]
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct FileTime {
    dw_low_date_time: u32,
    dw_high_date_time: u32,
}

#[cfg(any(windows, test))]
#[allow(dead_code)]
#[repr(C)]
#[derive(Clone, Copy)]
struct ByHandleFileInformation {
    dw_file_attributes: u32,
    ft_creation_time: FileTime,
    ft_last_access_time: FileTime,
    ft_last_write_time: FileTime,
    dw_volume_serial_number: u32,
    n_file_size_high: u32,
    n_file_size_low: u32,
    n_number_of_links: u32,
    n_file_index_high: u32,
    n_file_index_low: u32,
}

/// The identity of `path`, read without following a reparse point.
///
/// An absent leaf answers `None`; the open creates it and claims what it created, because a leaf
/// has no identity to claim until it exists.
#[cfg(windows)]
pub fn storage_identity(path: &Path) -> std::io::Result<Option<StorageIdentity>> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;

    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut core::ffi::c_void,
            info: *mut ByHandleFileInformation,
        ) -> i32;
    }

    let file = match std::fs::OpenOptions::new()
        .access_mode(0)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };

    let mut info = std::mem::MaybeUninit::<ByHandleFileInformation>::zeroed();
    let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    Ok(Some(StorageIdentity {
        device: u64::from(info.dw_volume_serial_number),
        inode: (u64::from(info.n_file_index_high) << 32) | u64::from(info.n_file_index_low),
    }))
}

#[cfg(not(any(unix, windows)))]
pub fn storage_identity(_path: &Path) -> std::io::Result<Option<StorageIdentity>> {
    Ok(None)
}

/// One tenant's authority: its migrated database connection and the path its document repository
/// lives at.
///
/// Reachable only through [`TenantAuthorities::for_tenant`], so a statement that wants the
/// connection must name a tenant first. That is the static form of "selection precedes every
/// query".
pub struct TenantDb {
    pub tenant: String,
    pub connection: ConnectionHandle,
    /// This tenant's directory, canonical: no link and no `..` survives in it.
    pub directory: PathBuf,
    /// This tenant's bare document repository, beside its authority database.
    pub repo_path: PathBuf,
}

/// One leaf's registration in the process-wide identity registry.
///
/// `pending` while the open that took it has not yet produced its handle, `committed` afterwards
/// for the process's life. While pending, `holders` counts the opens sharing it, so each open
/// releases only its own reference and the registration disappears with the last one.
struct Registration {
    tenant: String,
    path: PathBuf,
    holders: usize,
    committed: bool,
}

impl TenantDb {
    /// The effective access mode this tenant's authority database currently serves under.
    pub fn access_mode(&self) -> AccessMode {
        self.connection.access_mode()
    }

    /// Attempts to promote a [`AccessMode::ReadOnly`] or [`AccessMode::SharedSqlite`] tenant
    /// authority to [`AccessMode::ReadWrite`] in place.
    ///
    /// Promoting updates the underlying shared [`ConnectionHandle`], so every clone — including
    /// cached [`TenantAuthorities`] entries and open `Mind` handles — observes
    /// [`AccessMode::ReadWrite`] immediately. Returns `Err(StoreError::WriterLocked(_))` without
    /// disturbing the existing connection or access mode when another process still holds the lock.
    pub async fn try_promote_writer(&self) -> Result<AccessMode, StoreError> {
        let canonical = canonical_database_path(&self.directory.join(AUTHORITY_DB))?;
        try_promote_connection(&self.connection, &canonical).await
    }
}

/// The tenant authorities under one root, each opened on first use and cached.
///
/// The set of storage identities the process holds is shared by every clone, so the repository
/// cache in another crate sees the claims the connection cache made.
#[derive(Clone)]
pub struct TenantAuthorities {
    /// `<root>/tenants`, canonical once at open, so every tenant directory is compared on the
    /// same resolved form.
    tenants: PathBuf,
    /// The default open mode used by [`Self::for_tenant`].
    mode: OpenMode,
    opened: Arc<TenantCache>,
    /// The `(device, inode)` of every leaf this process holds, under the tenant that holds it.
    /// A leaf whose identity is already here under another tenant is refused, which is the check a
    /// canonical path cannot make: a hard link keeps its path and still names one file.
    identities: Arc<std::sync::Mutex<BTreeMap<StorageIdentity, Registration>>>,
}

/// The cache one tenant name serves, with opens serialized by an async gate.
///
/// The gate keeps two concurrent callers from building two handles — two connections — for one
/// tenant without holding a standard-library mutex guard across the open's await points.
struct TenantCache {
    entries: Mutex<BTreeMap<String, Arc<TenantDb>>>,
    gate: AsyncGate,
}

impl TenantCache {
    fn entries(&self) -> MutexGuard<'_, BTreeMap<String, Arc<TenantDb>>> {
        self.entries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// One async holder at a time, with no runtime and no executor behind it.
///
/// A release wakes every waiter: a waiter that was dropped simply wakes nothing, and the live ones
/// re-check. Cancellation therefore never strands the gate.
#[derive(Default)]
struct AsyncGate {
    state: Mutex<GateState>,
}

#[derive(Default)]
struct GateState {
    held: bool,
    /// The next waiter id, so a waiter can replace its own parked waker and remove it on drop.
    next_waiter: u64,
    waiters: Vec<(u64, Waker)>,
}

impl AsyncGate {
    fn acquire(&self) -> GateWait<'_> {
        GateWait {
            gate: self,
            id: None,
        }
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

struct GateWait<'a> {
    gate: &'a AsyncGate,
    /// This waiter's registration, removed when the wait is dropped without taking the gate.
    id: Option<u64>,
}

impl<'a> Future for GateWait<'a> {
    type Output = GateGuard<'a>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut state = this.gate.state();
        if state.held {
            match this.id {
                Some(id) => {
                    // A release drained the registrations while this future was not polled:
                    // re-register under a fresh id.
                    if let Some((_, waker)) = state.waiters.iter_mut().find(|(slot, _)| *slot == id)
                    {
                        *waker = context.waker().clone();
                    } else {
                        let id = state.next_waiter;
                        state.next_waiter += 1;
                        state.waiters.push((id, context.waker().clone()));
                        this.id = Some(id);
                    }
                }
                None => {
                    let id = state.next_waiter;
                    state.next_waiter += 1;
                    state.waiters.push((id, context.waker().clone()));
                    this.id = Some(id);
                }
            }
            return Poll::Pending;
        }
        state.held = true;
        // The gate was won: its release drained the registrations this wait no longer needs.
        this.id = None;
        Poll::Ready(GateGuard(this.gate))
    }
}

impl Drop for GateWait<'_> {
    fn drop(&mut self) {
        let Some(id) = self.id else {
            return;
        };
        let mut state = self.gate.state();
        state.waiters.retain(|(slot, _)| *slot != id);
    }
}

struct GateGuard<'a>(&'a AsyncGate);

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.held = false;
        let waiters = std::mem::take(&mut state.waiters);
        drop(state);
        for (_, waker) in waiters {
            waker.wake();
        }
    }
}

impl TenantAuthorities {
    /// Adopt `root` as the authority root and create `<root>/tenants` beneath it.
    ///
    /// The tenant directory is canonicalized once here, so every later tenant path is compared on
    /// its resolved form and a linked component cannot make two names one directory. A root that
    /// cannot be created is an environment fault, not a caller's mistake: no wire member names it.
    pub async fn open(root: PathBuf) -> SpokeResult<Self> {
        Self::open_with_mode(root, OpenMode::ReadWrite).await
    }

    /// Adopt an existing `root` strictly read-only without creating any directory or file.
    pub async fn open_read_only(root: PathBuf) -> SpokeResult<Self> {
        Self::open_with_mode(root, OpenMode::ReadOnly).await
    }

    /// Adopt `root` under the requested [`OpenMode`].
    ///
    /// In [`OpenMode::ReadOnly`], `<root>/tenants` must already exist and nothing is created on
    /// disk. In [`OpenMode::Auto`], an existing directory is adopted without modification while a
    /// missing root is created so an uncontended opener can become the primary writer.
    pub async fn open_with_mode(root: PathBuf, mode: OpenMode) -> SpokeResult<Self> {
        let tenants = root.join(TENANTS);
        match mode {
            OpenMode::ReadOnly => match std::fs::symlink_metadata(&tenants) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return unopenable(
                        &tenants,
                        "the tenants directory is a link or not a directory",
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return open_failure(&tenants, StoreError::NotInitialized(tenants.clone()));
                }
                Err(error) => return unopenable(&tenants, &error.to_string()),
            },
            OpenMode::ReadWrite => {
                if let Err(error) = std::fs::create_dir_all(&tenants) {
                    return unopenable(&tenants, &error.to_string());
                }
            }
            OpenMode::Auto => match std::fs::symlink_metadata(&tenants) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return unopenable(
                        &tenants,
                        "the tenants directory is a link or not a directory",
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if let Err(error) = std::fs::create_dir_all(&tenants) {
                        return unopenable(&tenants, &error.to_string());
                    }
                }
                Err(error) => return unopenable(&tenants, &error.to_string()),
            },
        }
        let tenants = match std::fs::canonicalize(&tenants) {
            Ok(canonical) => canonical,
            Err(error) => return unopenable(&tenants, &error.to_string()),
        };
        SpokeResult::Ok(Self {
            tenants,
            mode,
            opened: Arc::new(TenantCache {
                entries: Mutex::new(BTreeMap::new()),
                gate: AsyncGate::default(),
            }),
            identities: Arc::new(std::sync::Mutex::new(BTreeMap::new())),
        })
    }

    /// The default [`OpenMode`] this authority cache opens tenants under.
    pub fn mode(&self) -> OpenMode {
        self.mode
    }

    /// The tenant's authority, opened under this cache's default [`OpenMode`].
    ///
    /// A tenant name that is not one directory component is refused before any path is built, so
    /// no name can select a directory outside `<root>/tenants`. The open runs under the cache's
    /// gate, so two concurrent callers cannot build two handles for one tenant.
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
        self.for_tenant_with_mode(tenant, self.mode).await
    }

    /// The tenant's authority, opened under the requested [`OpenMode`] if not already cached.
    ///
    /// In [`OpenMode::ReadOnly`], neither the tenant directory nor `authority.sqlite3` is created
    /// and no companion writer lock is acquired; a missing or uninitialized tenant refuses with
    /// `NOT_INITIALIZED` and an unmigrated database refuses with `MIGRATION_REQUIRED`.
    pub async fn for_tenant_with_mode(
        &self,
        tenant: &str,
        mode: OpenMode,
    ) -> SpokeResult<Arc<TenantDb>> {
        if !is_tenant_token(tenant) {
            return invalid_tenant(tenant);
        }
        // One open per tenant at a time; the guard is released by drop on every path, including a
        // caller dropped mid-open.
        let _opening = self.opened.gate.acquire().await;
        if let Some(db) = self.opened.entries().get(tenant) {
            return SpokeResult::Ok(Arc::clone(db));
        }
        let directory = self.tenants.join(tenant);
        match mode {
            OpenMode::ReadOnly => match std::fs::symlink_metadata(&directory) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return unopenable(
                        &directory,
                        "the tenant directory is a link or not a directory",
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return open_failure(&directory, StoreError::NotInitialized(directory.clone()));
                }
                Err(error) => return unopenable(&directory, &error.to_string()),
            },
            OpenMode::ReadWrite => {
                if let Err(error) = std::fs::create_dir_all(&directory) {
                    return unopenable(&directory, &error.to_string());
                }
            }
            OpenMode::Auto => match std::fs::symlink_metadata(&directory) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => {
                    return unopenable(
                        &directory,
                        "the tenant directory is a link or not a directory",
                    );
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    if let Err(error) = std::fs::create_dir_all(&directory) {
                        return unopenable(&directory, &error.to_string());
                    }
                }
                Err(error) => return unopenable(&directory, &error.to_string()),
            },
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
        let (db, ack) = match open_tenant_with_mode(tenant, &canonical, self, mode).await {
            SpokeResult::Ok(served) => served,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let db = Arc::new(db);
        self.opened
            .entries()
            .insert(tenant.to_string(), Arc::clone(&db));
        // The cache holds the handle: the worker may release the store root's lock.
        ack.acknowledge();
        SpokeResult::Ok(db)
    }

    /// Attempts to promote a cached [`TenantDb`] for `tenant` from [`AccessMode::ReadOnly`] or
    /// [`AccessMode::SharedSqlite`] to [`AccessMode::ReadWrite`] in place.
    pub async fn try_promote_writer(&self, tenant: &str) -> SpokeResult<AccessMode> {
        let db = match self.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match db.try_promote_writer().await {
            Ok(mode) => SpokeResult::Ok(mode),
            Err(error) => open_failure(&db.directory.join(AUTHORITY_DB), error),
        }
    }

    /// The identity registry's lock, taken for the shortest window a claim needs.
    fn registry(&self) -> std::sync::MutexGuard<'_, BTreeMap<StorageIdentity, Registration>> {
        match self.identities.lock() {
            Ok(held) => held,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    /// Claim one opened leaf for `tenant` by its storage identity, in the process-wide registry.
    ///
    /// The leaf must exist: call this before the first statement runs on its pool or its handle is
    /// retained. An identity already held under another tenant is refused — that is a hard link,
    /// which keeps its own path and canonical form and would otherwise hand two tenants one
    /// database or one repository.
    ///
    /// A registration belongs to an open, not to a call. One opened by an earlier open that has
    /// not produced its handle yet is `pending`, and this claim takes a reference to it: the
    /// identity then survives either open's failure and disappears only when the last holder is
    /// gone. A `committed` registration is held for the process's life, so it is neither extended
    /// nor released here.
    ///
    /// The answer holds this claim only while it lives: [`LeafClaim::commit`] makes it permanent
    /// once the handle it guards exists, and dropping it pending releases its own reference. The
    /// open of a leaf fails after the claim in several ways (the pool's first statement, the
    /// migration, the repository init), and an identity left behind by a failed open would refuse
    /// a later tenant whose leaf received the freed inode on the same device.
    ///
    /// The refusal is the same `INTERNAL_ERROR` a leaf outside its directory gets: no wire member
    /// selects a tenant's storage, so reaching this is a deployment fault, and the message names
    /// both tenants and both paths.
    pub fn claim_leaf(&self, tenant: &str, leaf: &Path) -> SpokeResult<LeafClaim<'_>> {
        match self.claim_identity(tenant, leaf) {
            SpokeResult::Ok(identity) => SpokeResult::Ok(LeafClaim {
                authorities: self,
                identity,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Claim one leaf for a caller whose guard must outlive it.
    ///
    /// A worker owns the open, so the guard travels with the submitted job: the awaiting caller
    /// only ever cancels, and the identity stays taken until that job ends.
    pub fn claim_leaf_owned(
        self: &Arc<Self>,
        tenant: &str,
        leaf: &Path,
    ) -> SpokeResult<OwnedLeafClaim> {
        match self.claim_identity(tenant, leaf) {
            SpokeResult::Ok(identity) => SpokeResult::Ok(OwnedLeafClaim {
                authorities: Arc::clone(self),
                identity,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Register this open's reference to the leaf's identity, if it owns one.
    fn claim_identity(&self, tenant: &str, leaf: &Path) -> SpokeResult<Option<StorageIdentity>> {
        let identity = match storage_identity(leaf) {
            Ok(Some(identity)) => identity,
            Ok(None) => return SpokeResult::Ok(None),
            Err(error) => return unopenable(leaf, &error.to_string()),
        };
        let mut held = self.registry();
        match held.entry(identity) {
            Entry::Occupied(mut entry) => {
                let registration = entry.get_mut();
                if registration.tenant != tenant {
                    return unopenable(
                        leaf,
                        &format!(
                            "its storage identity is already held by tenant {} at {}",
                            registration.tenant,
                            registration.path.display()
                        ),
                    );
                }
                if registration.committed {
                    return SpokeResult::Ok(None);
                }
                registration.holders += 1;
                SpokeResult::Ok(Some(identity))
            }
            Entry::Vacant(entry) => {
                entry.insert(Registration {
                    tenant: tenant.to_string(),
                    path: leaf.to_path_buf(),
                    holders: 1,
                    committed: false,
                });
                SpokeResult::Ok(Some(identity))
            }
        }
    }

    /// Every tenant directory under the root, in path order, without opening any.
    ///
    /// A caller that must isolate one tenant's open failure — the sweeper — lists first and opens
    /// each itself, so one unopenable tenant does not hide the rest.
    pub fn tenant_names(&self) -> SpokeResult<Vec<String>> {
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
            // A directory that is not a tenant is skipped, not fatal: one stray entry under the
            // root (a backup, a temp dir, a name from another tool) must not hide every tenant
            // behind it. Only an unreadable root is a whole-listing refusal.
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if !is_tenant_token(&name) {
                continue;
            }
            names.push(name);
        }
        names.sort();
        SpokeResult::Ok(names)
    }

    /// Open every tenant directory under the root and return their names in path order.
    ///
    /// This is the startup warm: a peer never pays for a first-use open, and no write can race
    /// its tenant's activation. It fails on the first unopenable tenant; a caller that wants the
    /// rest despite one failure uses [`tenant_names`](Self::tenant_names) and opens each itself.
    pub async fn open_all(&self) -> SpokeResult<Vec<String>> {
        let names = match self.tenant_names() {
            SpokeResult::Ok(names) => names,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        for name in &names {
            if let SpokeResult::Reject(reject) = self.for_tenant(name).await {
                return SpokeResult::Reject(reject);
            }
        }
        SpokeResult::Ok(names)
    }

    /// Closes every cached tenant authority connection and waits for each worker to exit.
    pub async fn close_all(&self) {
        let entries: Vec<Arc<TenantDb>> = self.opened.entries().values().cloned().collect();
        for db in entries {
            let _ = db.connection.close().await;
        }
    }

    /// Whether `root` already holds `tenant`'s authority database, judged from paths alone.
    ///
    /// [`for_tenant`](Self::for_tenant) creates a tenant on demand, so an operator path that
    /// names a tenant asks this first — from the caller's raw root path, before the root's lock
    /// file or `tenants` directory exist: a misspelled tenant is refused instead of materialized
    /// as a fresh database and repository and reported as a successful rebuild of nothing. The
    /// check reads paths only and creates nothing.
    pub fn tenant_exists_at(root: &Path, tenant: &str) -> bool {
        is_tenant_token(tenant) && root.join(TENANTS).join(tenant).join(AUTHORITY_DB).is_file()
    }
}

/// What an in-crate test may observe about the open ordering: the registry is private, so the
/// open records, per leaf, whether the leaf was already claimed when the pool started.
#[cfg(test)]
pub(crate) mod probe {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static STARTED: Mutex<Option<BTreeMap<PathBuf, bool>>> = Mutex::new(None);

    fn with<T>(observe: impl FnOnce(&mut BTreeMap<PathBuf, bool>) -> T) -> T {
        let mut started = match STARTED.lock() {
            Ok(started) => started,
            Err(poisoned) => poisoned.into_inner(),
        };
        observe(started.get_or_insert_with(BTreeMap::new))
    }

    pub(crate) fn record(leaf: &Path, claimed: bool) {
        with(|started| {
            started.insert(leaf.to_path_buf(), claimed);
        });
    }

    /// Whether the pool started on `leaf`, and whether the leaf was already claimed when it did.
    pub(crate) fn observed(leaf: &Path) -> Option<bool> {
        with(|started| started.get(leaf).copied())
    }
}

/// Record, at the instant the pool starts, whether the leaf is already in the registry.
#[cfg(test)]
fn note_claim_at_connect(authorities: &TenantAuthorities, tenant: &str, leaf: &Path) {
    let identity = match storage_identity(leaf) {
        Ok(Some(identity)) => identity,
        _ => return probe::record(leaf, false),
    };
    let claimed = matches!(
        authorities.registry().get(&identity),
        Some(registration) if registration.tenant == tenant
    );
    probe::record(leaf, claimed);
}

/// The order in which a cancelled delivery settles its pool and the store root's lock, keyed by
/// the leaf so a parallel test's open cannot be mistaken for this one's.
#[cfg(test)]
mod delivery_order {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    static EVENTS: Mutex<BTreeMap<PathBuf, Vec<&'static str>>> = Mutex::new(BTreeMap::new());

    fn lock() -> std::sync::MutexGuard<'static, BTreeMap<PathBuf, Vec<&'static str>>> {
        match EVENTS.lock() {
            Ok(events) => events,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    pub(super) fn record(leaf: &Path, event: &'static str) {
        lock().entry(leaf.to_path_buf()).or_default().push(event);
    }

    pub(super) fn has(leaf: &Path, event: &'static str) -> bool {
        lock()
            .get(leaf)
            .is_some_and(|events| events.contains(&event))
    }

    pub(super) fn take(leaf: &Path) -> Vec<&'static str> {
        lock().remove(leaf).unwrap_or_default()
    }
}

/// One open's reference to a storage identity, held only until the handle it guards exists.
///
/// [`TenantAuthorities::claim_leaf`] answers this: the identity is registered from the claim until
/// the answer is dropped or committed. The open sequence takes it before the pool's first
/// statement or the repository's first read, and commits it once the handle is cached; every
/// failure in between drops it, so a failed open cannot keep an identity that a later tenant's
/// leaf may receive from the freed inode on the same device.
///
/// The reference is this open's own: dropping it while the identity is `pending` releases one
/// holder, and the registration goes with the last. A claim that holds nothing — an absent leaf,
/// or an identity already committed for the process — owns no reference, so dropping it is inert.
pub struct LeafClaim<'a> {
    authorities: &'a TenantAuthorities,
    /// The identity this claim holds a reference to; `None` when it holds nothing to release.
    identity: Option<StorageIdentity>,
}

impl LeafClaim<'_> {
    /// Keep the claim for the process's life: the handle it guards is now cached. A registration
    /// shared with another open is promoted whole, so that open's failure cannot release it.
    pub fn commit(mut self) {
        commit_claim(self.authorities, self.identity.take());
    }
}

impl Drop for LeafClaim<'_> {
    fn drop(&mut self) {
        release_claim(self.authorities, self.identity.take());
    }
}

/// One open's claim, owned so it can travel into the worker that runs the open.
///
/// The worker hands it back with the handle only on a successful delivery, and the caller
/// commits it before it caches that handle; a cancelled caller drops the pair, which releases
/// the identity after the job ended rather than under it.
pub struct OwnedLeafClaim {
    authorities: Arc<TenantAuthorities>,
    identity: Option<StorageIdentity>,
}

impl OwnedLeafClaim {
    /// Keep the claim for the process's life, as [`LeafClaim::commit`] does.
    pub fn commit(mut self) {
        commit_claim(&self.authorities, self.identity.take());
    }
}

impl Drop for OwnedLeafClaim {
    fn drop(&mut self) {
        release_claim(&self.authorities, self.identity.take());
    }
}

/// Promote one registration to the process's life.
fn commit_claim(authorities: &TenantAuthorities, identity: Option<StorageIdentity>) {
    let Some(identity) = identity else {
        return;
    };
    let mut held = authorities.registry();
    if let Some(registration) = held.get_mut(&identity) {
        registration.committed = true;
    }
}

/// Release one open's reference, dropping the registration with the last holder.
fn release_claim(authorities: &TenantAuthorities, identity: Option<StorageIdentity>) {
    let Some(identity) = identity else {
        return;
    };
    let mut held = authorities.registry();
    let last = match held.get_mut(&identity) {
        Some(registration) if !registration.committed => {
            registration.holders -= 1;
            registration.holders == 0
        }
        _ => false,
    };
    if last {
        held.remove(&identity);
    }
}

/// Open and migrate one tenant directory's authority database.
///
/// The whole open runs on a startup worker of its own: the directory's open lock, the file's
/// creation, its claim, the one-connection initialization window and the served connection. Because
/// the lock is taken before the leaf is created and claimed, a cooperating opener of the same
/// authority waits instead of racing that creation (`create_new` would refuse the opener that lost)
/// and never classifies a file another is halfway through initializing. The worker owns the window,
/// so a caller that waits here — or that drops its future — never stops it; the claim is committed
/// only once the connection exists and dropped otherwise.
async fn open_tenant_with_mode(
    tenant: &str,
    directory: &Path,
    authorities: &TenantAuthorities,
    mode: OpenMode,
) -> SpokeResult<(TenantDb, Ack)> {
    let path = match storage_leaf(directory, AUTHORITY_DB) {
        SpokeResult::Ok(path) => path,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let repo_path = match storage_leaf(directory, "knowledge.git") {
        SpokeResult::Ok(path) => path,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let worker_tenant = tenant.to_string();
    let worker_path = path.clone();
    // The claim shares this process's registry, so the worker holds an owned clone rather than a
    // borrow that could not cross the thread boundary.
    let worker_authorities = authorities.clone();
    let outcome = startup_worker(
        move |answer| {
            open_tenant_worker_with_mode(
                &worker_tenant,
                &worker_path,
                &worker_authorities,
                mode,
                answer,
            )
        },
        || TenantOpen::Failed(worker_failure()),
    )
    .await;
    match outcome {
        Ok(served) => {
            let (connection, ack) = served.into_parts();
            // The worker's claim covered the initialization; the caller commits the registration
            // here and publishes the handle in `for_tenant`, then acknowledges — the worker releases
            // the store root's lock only after that answer.
            match authorities.claim_leaf(tenant, &path) {
                SpokeResult::Ok(claim) => {
                    claim.commit();
                    SpokeResult::Ok((
                        TenantDb {
                            tenant: tenant.to_string(),
                            connection,
                            directory: directory.to_path_buf(),
                            repo_path,
                        },
                        ack,
                    ))
                }
                SpokeResult::Reject(reject) => {
                    // Nothing was published, so the connection is closed and the ack dropped: the
                    // worker closes its own handle and drops the uncommitted claim before the
                    // unlock.
                    let _ = connection.close().await;
                    SpokeResult::Reject(reject)
                }
            }
        }
        Err(TenantOpen::Refused(reject)) => SpokeResult::Reject(reject),
        Err(TenantOpen::Failed(error)) => open_failure(&path, error),
    }
}

/// What one tenant's startup worker answers when it could not serve the tenant.
enum TenantOpen {
    /// A refusal already in the tenant envelope: a leaf that is not a regular file, or a claim
    /// another tenant holds.
    Refused(SpokeReject),
    /// A store failure the async caller maps with [`open_failure`].
    Failed(StoreError),
}

/// One tenant's whole open, run on its startup worker.
///
/// The claim is not committed here: it is committed by the async caller before it publishes the
/// handle, because only the caller knows the answer was received. A caller that is gone instead
/// owns nothing — the connection is closed, the still-uncommitted claim drops (its registration goes
/// with it), and the store root's lock is released last. The caller's own claim, taken on the same
/// identity before it publishes, is what carries the registration past this worker.
#[cfg(test)]
fn open_tenant_worker(
    tenant: &str,
    path: &Path,
    authorities: &TenantAuthorities,
    answer: &Answer<ConnectionHandle, TenantOpen>,
) -> Result<(), TenantOpen> {
    open_tenant_worker_with_mode(tenant, path, authorities, OpenMode::ReadWrite, answer)
}

fn open_tenant_worker_with_mode(
    tenant: &str,
    path: &Path,
    authorities: &TenantAuthorities,
    mode: OpenMode,
    answer: &Answer<ConnectionHandle, TenantOpen>,
) -> Result<(), TenantOpen> {
    let canonical = match canonical_database_path(path) {
        Ok(canonical) => canonical,
        Err(error) => return Err(TenantOpen::Failed(error)),
    };
    let (handle, claim, lock) = match mode {
        OpenMode::ReadWrite => {
            let open_lock = match OpenLock::acquire_from_canonical(&canonical) {
                Ok(lock) => lock,
                Err(error) => {
                    return Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(error))))
                }
            };
            // The file is created here, before the claim: the connection below writes to the file,
            // so a fresh leaf would otherwise be claimed only after SQLite's first statement had
            // already run on it. An existing leaf is judged by its type and never opened here, so a
            // FIFO or a device at this path cannot stall the open on a blocking write.
            if let SpokeResult::Reject(reject) = regular_file_leaf(&canonical) {
                return Err(TenantOpen::Refused(reject));
            }
            // Check cross-tenant identity aliasing first so a hard link between two tenants in the
            // same `TenantAuthorities` keeps its refusal naming both tenants and both paths. The
            // claim drops — and so releases the identity — on every path that fails before the
            // handle is published.
            let claim = match authorities.claim_leaf(tenant, &canonical) {
                SpokeResult::Ok(claim) => claim,
                SpokeResult::Reject(reject) => return Err(TenantOpen::Refused(reject)),
            };
            // Claim the unified process-wide database ownership authority before SQLite opens the
            // file, refusing any independent ReadWrite open from MindStore or another
            // TenantAuthorities.
            let owner = match OwnerToken::claim_canonical(&canonical) {
                Ok(owner) => owner,
                Err(error) => return Err(TenantOpen::Failed(error)),
            };
            if let Err(error) = check_database_leaf(&canonical) {
                return Err(TenantOpen::Failed(error));
            }
            if let Err(error) = owner.ensure_identity_free(&canonical) {
                return Err(TenantOpen::Failed(error));
            }
            let writer_lock = match WriterLock::try_acquire(&canonical) {
                Ok(lock) => lock,
                Err(error) => return Err(TenantOpen::Failed(error)),
            };
            #[cfg(test)]
            note_claim_at_connect(authorities, tenant, &canonical);
            let (connection, lock) =
                match futures_executor::block_on(initialize_locked(&canonical, open_lock)) {
                    Ok(served) => served,
                    Err(error) => return Err(TenantOpen::Failed(error)),
                };
            let owner = match owner.with_identity(&canonical) {
                Ok(owner) => owner,
                Err(error) => return Err(TenantOpen::Failed(error)),
            };
            let guard = OwnerGuard::new(owner, Some(writer_lock));
            let handle = match ConnectionHandle::adopt_mode(
                connection,
                ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
                AccessMode::ReadWrite,
                Some(guard),
            ) {
                Ok(handle) => handle,
                Err(error) => return Err(TenantOpen::Failed(error)),
            };
            (handle, claim, Some(lock))
        }
        OpenMode::ReadOnly => {
            match std::fs::symlink_metadata(&canonical) {
                Ok(meta) if meta.is_file() => {}
                Ok(_) => {
                    return Err(TenantOpen::Refused(
                        match unopenable(&canonical, "the storage path is not a regular file") {
                            SpokeResult::Reject(reject) => reject,
                            SpokeResult::Ok(()) => unreachable!(),
                        },
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(TenantOpen::Failed(StoreError::NotInitialized(canonical)));
                }
                Err(error) => {
                    return Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(error))));
                }
            }
            let claim = match authorities.claim_leaf(tenant, &canonical) {
                SpokeResult::Ok(claim) => claim,
                SpokeResult::Reject(reject) => return Err(TenantOpen::Refused(reject)),
            };
            let (connection, lock, guard) =
                match futures_executor::block_on(initialize_read_only(&canonical)) {
                    Ok(served) => served,
                    Err(error) => return Err(TenantOpen::Failed(error)),
                };
            let handle = match ConnectionHandle::adopt_mode(
                connection,
                ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
                AccessMode::ReadOnly,
                Some(guard),
            ) {
                Ok(handle) => handle,
                Err(error) => return Err(TenantOpen::Failed(error)),
            };
            (handle, claim, lock)
        }
        OpenMode::Auto => 'auto_mode: {
            match std::fs::symlink_metadata(&canonical) {
                Ok(meta) if meta.is_file() => {
                    let claim = match authorities.claim_leaf(tenant, &canonical) {
                        SpokeResult::Ok(claim) => claim,
                        SpokeResult::Reject(reject) => return Err(TenantOpen::Refused(reject)),
                    };
                    let (connection, lock, guard, access_mode) =
                        match futures_executor::block_on(initialize_auto(&canonical)) {
                            Ok(served) => served,
                            Err(error) => return Err(TenantOpen::Failed(error)),
                        };
                    let handle = match ConnectionHandle::adopt_mode(
                        connection,
                        ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
                        access_mode,
                        guard,
                    ) {
                        Ok(handle) => handle,
                        Err(error) => return Err(TenantOpen::Failed(error)),
                    };
                    (handle, claim, lock)
                }
                Ok(_) => {
                    return Err(TenantOpen::Refused(
                        match unopenable(&canonical, "the storage path is not a regular file") {
                            SpokeResult::Reject(reject) => reject,
                            SpokeResult::Ok(()) => unreachable!(),
                        },
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    // Match `OpenMode::ReadWrite`'s `OpenLock -> OwnerToken -> WriterLock` order.
                    // Acquiring `OpenLock` first serializes fresh-file creation against cooperating
                    // `ReadWrite`/`Auto` openers so we can re-check `symlink_metadata` directly
                    // without a polling loop.
                    let open_lock = match OpenLock::acquire_from_canonical(&canonical) {
                        Ok(lock) => lock,
                        Err(error) => {
                            return Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(
                                error,
                            ))))
                        }
                    };
                    match std::fs::symlink_metadata(&canonical) {
                        Ok(meta) if meta.is_file() => {
                            drop(open_lock);
                            break 'auto_mode open_auto_shared_sqlite(
                                tenant,
                                &canonical,
                                authorities,
                            )?;
                        }
                        Ok(_) => {
                            return Err(TenantOpen::Refused(
                                match unopenable(
                                    &canonical,
                                    "the storage path is not a regular file",
                                ) {
                                    SpokeResult::Reject(reject) => reject,
                                    SpokeResult::Ok(()) => unreachable!(),
                                },
                            ));
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(
                                error,
                            ))));
                        }
                    }
                    // Still absent under `OpenLock`: claim `OwnerToken` and `WriterLock` before
                    // creating the file so a losing opener never leaves an empty leaf on disk.
                    let owner = match OwnerToken::claim_canonical(&canonical) {
                        Ok(owner) => owner,
                        Err(StoreError::AlreadyOpen(_)) => {
                            drop(open_lock);
                            break 'auto_mode open_auto_shared_sqlite(
                                tenant,
                                &canonical,
                                authorities,
                            )?;
                        }
                        Err(error) => return Err(TenantOpen::Failed(error)),
                    };
                    let writer_lock = match WriterLock::try_acquire(&canonical) {
                        Ok(lock) => lock,
                        Err(StoreError::WriterLocked(_)) => {
                            drop(owner);
                            drop(open_lock);
                            break 'auto_mode open_auto_shared_sqlite(
                                tenant,
                                &canonical,
                                authorities,
                            )?;
                        }
                        Err(error) => return Err(TenantOpen::Failed(error)),
                    };
                    if let SpokeResult::Reject(reject) = regular_file_leaf(&canonical) {
                        return Err(TenantOpen::Refused(reject));
                    }
                    let claim = match authorities.claim_leaf(tenant, &canonical) {
                        SpokeResult::Ok(claim) => claim,
                        SpokeResult::Reject(reject) => return Err(TenantOpen::Refused(reject)),
                    };
                    if let Err(error) = check_database_leaf(&canonical) {
                        return Err(TenantOpen::Failed(error));
                    }
                    if let Err(error) = owner.ensure_identity_free(&canonical) {
                        return Err(TenantOpen::Failed(error));
                    }
                    #[cfg(test)]
                    note_claim_at_connect(authorities, tenant, &canonical);
                    let (connection, lock) = match futures_executor::block_on(initialize_locked(
                        &canonical, open_lock,
                    )) {
                        Ok(served) => served,
                        Err(error) => return Err(TenantOpen::Failed(error)),
                    };
                    let owner = match owner.with_identity(&canonical) {
                        Ok(owner) => owner,
                        Err(error) => return Err(TenantOpen::Failed(error)),
                    };
                    let guard = OwnerGuard::new(owner, Some(writer_lock));
                    let handle = match ConnectionHandle::adopt_mode(
                        connection,
                        ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
                        AccessMode::ReadWrite,
                        Some(guard),
                    ) {
                        Ok(handle) => handle,
                        Err(error) => return Err(TenantOpen::Failed(error)),
                    };
                    (handle, claim, Some(lock))
                }
                Err(error) => {
                    return Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(error))));
                }
            }
        }
    };
    // Publish the handle, then wait for the caller's ownership ack. A published value the caller
    // never takes is abandoned, so the worker keeps its own handle: it is what closes the connection
    // when the ack never comes.
    let handover = answer.handover(handle.clone());
    #[cfg(test)]
    if handover.queued() {
        delivery_order::record(path, "ready-queued");
    }
    if !(handover.queued() && handover.wait()) {
        let _ = futures_executor::block_on(handle.close());
        #[cfg(test)]
        delivery_order::record(path, "connection-closed");
    }
    drop(handle);
    drop(claim);
    drop(lock);
    #[cfg(test)]
    delivery_order::record(path, "lock-released");
    Ok(())
}

fn open_auto_shared_sqlite<'a>(
    tenant: &str,
    canonical: &Path,
    authorities: &'a TenantAuthorities,
) -> Result<(ConnectionHandle, LeafClaim<'a>, Option<OpenLock>), TenantOpen> {
    let open_lock = match OpenLock::acquire_shared_if_exists(canonical) {
        Ok(lock) => lock,
        Err(error) => {
            return Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(error))));
        }
    };
    drop(open_lock);
    match std::fs::symlink_metadata(canonical) {
        Ok(meta) if meta.is_file() => {
            let claim = match authorities.claim_leaf(tenant, canonical) {
                SpokeResult::Ok(claim) => claim,
                SpokeResult::Reject(reject) => return Err(TenantOpen::Refused(reject)),
            };
            let (connection, lock, guard) =
                match futures_executor::block_on(initialize_shared_sqlite(canonical)) {
                    Ok(served) => served,
                    Err(error) => return Err(TenantOpen::Failed(error)),
                };
            let handle = match ConnectionHandle::adopt_mode(
                connection,
                ConnectionHandle::DEFAULT_ACQUIRE_TIMEOUT,
                AccessMode::SharedSqlite,
                Some(guard),
            ) {
                Ok(handle) => handle,
                Err(error) => return Err(TenantOpen::Failed(error)),
            };
            Ok((handle, claim, lock))
        }
        Ok(_) => Err(TenantOpen::Refused(
            match unopenable(canonical, "the storage path is not a regular file") {
                SpokeResult::Reject(reject) => reject,
                SpokeResult::Ok(()) => unreachable!(),
            },
        )),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(TenantOpen::Failed(
            StoreError::NotInitialized(canonical.to_path_buf()),
        )),
        Err(error) => Err(TenantOpen::Failed(StoreError::Sqlx(sqlx::Error::Io(error)))),
    }
}

#[cfg(test)]
pub(crate) fn run_tenant_worker_unclaimed_for_test(
    tenant: &str,
    path: &Path,
    authorities: &TenantAuthorities,
) -> Result<(), &'static str> {
    let answer = Answer::unclaimed();
    open_tenant_worker(tenant, path, authorities, &answer).map_err(|_| "tenant worker failed")
}

/// A schema this build cannot serve is named in the rejection; typed storage errors carry their
/// structured `reason` and `retry_class`; every other open failure keeps the path's own
/// `INTERNAL_ERROR`.
fn open_failure<T>(path: &Path, error: StoreError) -> SpokeResult<T> {
    let details_with = |reason: &str, retry_class: &str| {
        serde_json::json!({
            "reason": reason,
            "retry_class": retry_class,
        })
        .as_object()
        .cloned()
    };
    match error {
        StoreError::Schema(refusal) => SpokeResult::Reject(refusal.into_spoke_reject()),
        StoreError::ReadOnly => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            details_with("READ_ONLY_SECONDARY", "retryable"),
        ),
        StoreError::WriterLocked(_) => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            details_with("WRITER_LOCKED", "retryable"),
        ),
        StoreError::NotInitialized(_) => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            details_with("NOT_INITIALIZED", "terminal"),
        ),
        StoreError::MigrationRequired {
            ref applied,
            ref embedded,
        } => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            serde_json::json!({
                "reason": "MIGRATION_REQUIRED",
                "retry_class": "terminal",
                "applied": applied,
                "embedded": embedded,
            })
            .as_object()
            .cloned(),
        ),
        StoreError::AcquireTimeout | StoreError::FenceTimeout => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            details_with("STORE_TIMEOUT", "retryable"),
        ),
        StoreError::AlreadyOpen(_) => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            details_with("STORE_ALREADY_OPEN", "terminal"),
        ),
        StoreError::HardLinkRefused(_) => spoke_reject(
            SpokeRejectCode::InternalError,
            error.to_string(),
            details_with("HARD_LINK_REFUSED", "terminal"),
        ),
        StoreError::Sqlx(error) => unopenable(path, &error.to_string()),
        StoreError::ConnectionClosed | StoreError::InvalidAcquireTimeout => {
            unopenable(path, &error.to_string())
        }
    }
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

/// Materialize the database leaf: an existing path must be a regular file, and an absent one is
/// created with `create_new`.
///
/// An existing leaf is never opened here: opening a FIFO or a device write-blocking would stall
/// the open before its pool or its timeout, so the type is judged from metadata instead. Only a
/// regular file is storage.
pub fn regular_file_leaf(path: &Path) -> SpokeResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(existing) if existing.is_file() => SpokeResult::Ok(()),
        Ok(_) => unopenable(path, "the storage path is not a regular file"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)
            {
                Ok(_) => SpokeResult::Ok(()),
                Err(error) => unopenable(path, &error.to_string()),
            }
        }
        Err(error) => unopenable(path, &error.to_string()),
    }
}

/// Materialize the repository leaf: an existing path must be a directory, and an absent one is
/// created.
pub fn directory_leaf(path: &Path) -> SpokeResult<()> {
    match std::fs::symlink_metadata(path) {
        Ok(existing) if existing.is_dir() => SpokeResult::Ok(()),
        Ok(_) => unopenable(path, "the storage path is not a directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            match std::fs::create_dir_all(path) {
                Ok(()) => SpokeResult::Ok(()),
                Err(error) => unopenable(path, &error.to_string()),
            }
        }
        Err(error) => unopenable(path, &error.to_string()),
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

#[cfg(test)]
mod tests {
    /// A waiter cancelled while the tenant-open gate is held leaves no waker behind: the gate's
    /// release has nothing stale to wake.
    #[test]
    fn a_cancelled_gate_waiter_leaves_no_registration() {
        use std::future::Future;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::task::{Context, Poll, Wake, Waker};

        struct CountingWaker(AtomicUsize);

        impl Wake for CountingWaker {
            fn wake(self: Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }

            fn wake_by_ref(self: &Arc<Self>) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }

        let gate = AsyncGate::default();
        let counter = Arc::new(CountingWaker(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&counter));

        let mut first = std::pin::pin!(gate.acquire());
        let guard = match first.as_mut().poll(&mut Context::from_waker(&waker)) {
            Poll::Ready(guard) => guard,
            Poll::Pending => panic!("the free gate admits its first caller"),
        };

        let mut second = Box::pin(gate.acquire());
        assert!(second
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending());
        assert_eq!(gate.state().waiters.len(), 1, "the waiter registered");

        drop(second);
        assert_eq!(
            gate.state().waiters.len(),
            0,
            "a cancelled tenant-open waiter left its waker behind"
        );
        drop(guard);
        assert_eq!(
            counter.0.load(Ordering::SeqCst),
            0,
            "the release woke nobody after the cancellation"
        );
    }

    use super::*;

    /// The pool's first statement writes to the file (the migration table, then WAL), so a fresh
    /// leaf has to exist and be claimed before the pool starts: the probe records the registry's
    /// state at the instant it does.
    #[tokio::test]
    async fn a_fresh_leaf_is_created_and_claimed_before_the_pool_starts() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(temp.path().join("root")).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let db = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("fresh tenant: {reject:?}"),
        };

        let database = db.directory.join("authority.sqlite3");
        assert!(database.is_file(), "the open created the leaf");
        assert_eq!(
            probe::observed(&database),
            Some(true),
            "the fresh leaf is created and claimed before the pool's first statement"
        );
    }

    /// One directory that is not a tenant is skipped, so the listing still answers every real
    /// tenant behind it. A stray entry under the root must not hide the rest of the pass.
    #[tokio::test]
    async fn the_listing_skips_a_directory_that_is_not_a_tenant() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let authorities = match TenantAuthorities::open(root.clone()).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        std::fs::create_dir_all(root.join(TENANTS).join("Not A Tenant"))
            .expect("a stray directory");
        std::fs::create_dir_all(root.join(TENANTS).join("lost+found")).expect("a stray directory");
        for name in ["acme", "globex"] {
            match authorities.for_tenant(name).await {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => panic!("tenant {name}: {reject:?}"),
            }
        }

        let listed = match authorities.tenant_names() {
            SpokeResult::Ok(names) => names,
            SpokeResult::Reject(reject) => panic!("the listing: {reject:?}"),
        };
        assert_eq!(
            listed,
            vec!["acme".to_string(), "globex".to_string()],
            "the stray directories are skipped, not fatal"
        );
    }

    /// The identity is released by every failure after the claim, so a later tenant that receives
    /// the same leaf is not refused by a claim no handle holds.
    #[tokio::test]
    async fn a_failed_open_releases_the_identity_it_claimed() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let authorities = match TenantAuthorities::open(root.clone()).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let broken = root.join(TENANTS).join("broken");
        std::fs::create_dir_all(&broken).expect("the broken tenant's directory");
        let database = broken.join("authority.sqlite3");
        std::fs::write(&database, b"a leaf SQLite cannot open").expect("a leaf the pool refuses");

        match authorities.for_tenant("broken").await {
            SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
            SpokeResult::Ok(_) => panic!("a leaf that is not a database cannot open"),
        }
        // The failed open kept no claim: the identity answers another tenant, and an unrelated
        // tenant still opens.
        match authorities.claim_leaf("other", &database) {
            SpokeResult::Ok(claim) => claim.commit(),
            SpokeResult::Reject(reject) => {
                panic!("the failed open left a claim behind: {reject:?}")
            }
        }
        match authorities.for_tenant("good").await {
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => {
                panic!("an unrelated tenant after the failure: {reject:?}")
            }
        }
    }

    /// A registration belongs to the opens that hold it: a second open of the same tenant takes a
    /// reference to the pending one, so the first open's failure leaves the identity held, and
    /// committing the second keeps it for the process's life.
    ///
    /// Unix only: [`storage_identity`] answers `None` elsewhere, so no registration is ever made.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_pending_registration_outlives_one_holder_and_commits_for_the_process() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let authorities = match TenantAuthorities::open(temp.path().join("root")).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let leaf = temp.path().join("authority.sqlite3");
        std::fs::write(&leaf, b"").expect("a leaf to claim");

        let first = match authorities.claim_leaf("acme", &leaf) {
            SpokeResult::Ok(claim) => claim,
            SpokeResult::Reject(reject) => panic!("the first claim: {reject:?}"),
        };
        let second = match authorities.claim_leaf("acme", &leaf) {
            SpokeResult::Ok(claim) => claim,
            SpokeResult::Reject(reject) => panic!("the second claim: {reject:?}"),
        };

        // The first open fails: its reference goes, the second's keeps the registration.
        drop(first);
        match authorities.claim_leaf("linked", &leaf) {
            SpokeResult::Reject(reject) => assert!(
                reject.message.contains("acme"),
                "the refusal names the holder: {}",
                reject.message
            ),
            SpokeResult::Ok(_) => panic!("a registration another open still holds must refuse"),
        }

        // Committing the second open promotes the shared registration: nothing releases it now.
        second.commit();
        match authorities.claim_leaf("linked", &leaf) {
            SpokeResult::Reject(reject) => assert!(
                reject.message.contains("acme"),
                "the refusal names the holder: {}",
                reject.message
            ),
            SpokeResult::Ok(_) => panic!("a committed identity is held for the process's life"),
        };
    }

    /// A leaf that is not a regular file is refused before anything opens it: a directory where
    /// the database belongs cannot be a database.
    #[tokio::test]
    async fn a_non_regular_database_leaf_is_refused() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let authorities = match TenantAuthorities::open(root.clone()).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        std::fs::create_dir_all(
            root.join(TENANTS)
                .join("notafile")
                .join("authority.sqlite3"),
        )
        .expect("a directory at the database leaf");

        match authorities.for_tenant("notafile").await {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InternalError);
                assert!(
                    reject.message.contains("not a regular file"),
                    "the refusal names the type: {}",
                    reject.message
                );
            }
            SpokeResult::Ok(_) => panic!("a directory cannot be a database"),
        }
    }

    /// A write-only open of a FIFO with no reader never returns, so the leaf is judged by its type
    /// and never opened: the refusal is bounded instead of stalling the open.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fifo_database_leaf_is_refused_without_blocking() {
        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let directory = root.join(TENANTS).join("fifo");
        std::fs::create_dir_all(&directory).expect("the tenant's directory");
        let leaf = directory.join("authority.sqlite3");
        if !matches!(
            std::process::Command::new("mkfifo").arg(&leaf).status(),
            Ok(status) if status.success()
        ) {
            // No `mkfifo` on this host: the directory case carries the type refusal.
            return;
        }

        // The open runs off this thread, so a blocking one fails the bounded wait rather than the
        // suite.
        let (sender, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("a runtime for the open");
            let refusal = runtime.block_on(async {
                match TenantAuthorities::open(root).await {
                    SpokeResult::Ok(authorities) => match authorities.for_tenant("fifo").await {
                        SpokeResult::Reject(reject) => Some(reject.message),
                        SpokeResult::Ok(_) => None,
                    },
                    SpokeResult::Reject(reject) => Some(reject.message),
                }
            });
            let _ = sender.send(refusal);
        });

        match answer.recv_timeout(std::time::Duration::from_secs(10)) {
            Ok(Some(message)) => assert!(
                message.contains("not a regular file"),
                "the refusal names the type: {message}"
            ),
            Ok(None) => panic!("a FIFO cannot be a database"),
            Err(_) => panic!("the open blocked on the FIFO instead of refusing it"),
        }
    }
}

#[cfg(test)]
mod delivery_tests {
    use super::*;

    /// Waits until `event` is recorded for `leaf`, yielding between checks so the worker's own
    /// thread can settle the delivery. Bounded, so a regression fails instead of hanging the test.
    async fn wait_for_event(leaf: &Path, event: &'static str) -> bool {
        for _ in 0..6_000 {
            if delivery_order::has(leaf, event) {
                return true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        false
    }

    /// The applied set the embedded migrator carries, ascending.
    fn embedded_versions() -> Vec<i64> {
        let mut embedded: Vec<i64> = crate::store::MIGRATOR
            .iter()
            .map(|migration| migration.version)
            .collect();
        embedded.sort_unstable();
        embedded
    }

    /// Q08-AC15: a delivery the caller never takes closes the pool and drops the still-uncommitted
    /// claim before the store root's lock is released, and the identity is free again afterwards.
    #[tokio::test]
    async fn cancelled_tenant_delivery_rolls_back_claim_and_closes_pool_before_unlock() {
        use crate::store::Answer;

        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let authorities = match TenantAuthorities::open(root.clone()).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        let path = root.join(TENANTS).join("acme").join(AUTHORITY_DB);
        std::fs::create_dir_all(path.parent().expect("the tenant directory"))
            .expect("the tenant directory");
        delivery_order::take(&path);

        // The caller is already gone, so this worker delivers nothing.
        let answer = Answer::unclaimed();
        match open_tenant_worker("acme", &path, &authorities, &answer) {
            Ok(()) => {}
            Err(TenantOpen::Refused(reject)) => {
                panic!("the worker refused: {}: {}", reject.code, reject.message)
            }
            Err(TenantOpen::Failed(error)) => panic!("the worker failed: {error:?}"),
        }

        assert_eq!(
            delivery_order::take(&path),
            vec!["connection-closed", "lock-released"],
            "the undelivered connection is closed before the store root's lock is released"
        );
        let identity = storage_identity(&path)
            .expect("the leaf's identity")
            .expect("a regular leaf");
        assert!(
            authorities.registry().get(&identity).is_none(),
            "the cancelled claim left no registration behind"
        );
        // The lock is free immediately, and the authority the worker migrated serves a later open.
        drop(OpenLock::acquire(&path).expect("the worker released the lock"));
        let db = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("the later open is served: {reject:?}"),
        };
        let mut embedded: Vec<i64> = crate::store::MIGRATOR
            .iter()
            .map(|migration| migration.version)
            .collect();
        embedded.sort_unstable();
        let mut lease = db
            .connection
            .acquire()
            .await
            .expect("the served connection");
        let applied: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&mut *lease)
                .await
                .expect("the applied set");
        drop(lease);
        assert_eq!(
            applied, embedded,
            "the cancelled worker still migrated the authority"
        );
        db.connection.close().await.expect("close the tenant");
    }

    /// Q08-AC15 (queued variant): the worker queues the handle and then waits for the ownership
    /// ack. A caller dropped before it takes the published value — the exact state a successful
    /// publication alone cannot rule out — makes the worker close the connection, drop the
    /// uncommitted claim and release the lock, leaving the identity free.
    ///
    /// The barrier is the worker's own recorded progress, polled without sleeping; the open future
    /// is polled exactly once (to start its worker) and then dropped, so the queued value is never
    /// received.
    #[tokio::test(flavor = "current_thread")]
    async fn a_queued_delivery_the_caller_never_takes_settles_before_the_unlock() {
        use std::future::Future;
        use std::task::{Context, Poll, Waker};

        let temp = tempfile::TempDir::new().expect("temporary root");
        let root = temp.path().join("root");
        let authorities = match TenantAuthorities::open(root.clone()).await {
            SpokeResult::Ok(authorities) => authorities,
            SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
        };
        // The worker sees the canonical tenant directory, so the probe is keyed the same way.
        let directory = root.join(TENANTS).join("acme");
        std::fs::create_dir_all(&directory).expect("the tenant directory");
        let path = std::fs::canonicalize(&directory)
            .expect("the canonical tenant directory")
            .join(AUTHORITY_DB);
        delivery_order::take(&path);

        let mut open = Box::pin(authorities.for_tenant("acme"));
        let mut context = Context::from_waker(Waker::noop());
        assert!(
            matches!(open.as_mut().poll(&mut context), Poll::Pending),
            "the open waits for its worker"
        );
        assert!(
            wait_for_event(&path, "ready-queued").await,
            "the worker queued the served handle"
        );

        // Dropping the caller is the cancellation: the queued value and the ack channel go with it.
        drop(open);
        assert!(
            wait_for_event(&path, "lock-released").await,
            "the worker settles the delivery and releases the lock"
        );
        assert_eq!(
            delivery_order::take(&path),
            vec!["ready-queued", "connection-closed", "lock-released"],
            "the queued connection is closed before the store root's lock is released"
        );
        let identity = storage_identity(&path)
            .expect("the leaf's identity")
            .expect("a regular leaf");
        assert!(
            authorities.registry().get(&identity).is_none(),
            "no registration survives the cancelled delivery"
        );
        drop(OpenLock::acquire(&path).expect("the worker released the lock"));

        // The authority the worker migrated serves a later open, which acknowledges normally.
        let db = match authorities.for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("the later open is served: {reject:?}"),
        };
        let mut lease = db
            .connection
            .acquire()
            .await
            .expect("the served connection");
        let applied: Vec<i64> =
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version")
                .fetch_all(&mut *lease)
                .await
                .expect("the applied set");
        drop(lease);
        assert_eq!(applied, embedded_versions(), "the later open is served");
        db.connection.close().await.expect("close the tenant");
    }

    #[test]
    fn by_handle_file_information_matches_win32_layout() {
        assert_eq!(std::mem::size_of::<FileTime>(), 8);
        assert_eq!(std::mem::size_of::<ByHandleFileInformation>(), 52);
        assert_eq!(std::mem::align_of::<ByHandleFileInformation>(), 4);
        assert_eq!(
            std::mem::offset_of!(ByHandleFileInformation, dw_volume_serial_number),
            28
        );
        assert_eq!(
            std::mem::offset_of!(ByHandleFileInformation, n_file_index_high),
            44
        );
        assert_eq!(
            std::mem::offset_of!(ByHandleFileInformation, n_file_index_low),
            48
        );
    }
}
