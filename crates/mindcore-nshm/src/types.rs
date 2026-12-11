//! The client, its Mind handles and the data they exchange with JS.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use nsh_core::element::{class, Instance, JsError, JsObject, PropEnum};

use crate::error::{unwired, RefusalProbe};

/// How the host opens an owning client: one authority root, one tenant and the
/// caller identity every call of that client runs under.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct OpenClientOptions {
    /// The host-owned authority root directory.
    pub authority_root: String,
    /// The non-empty tenant token, resolved under `<authorityRoot>/tenants/<tenant>/`.
    pub tenant: String,
    /// The non-empty authenticated caller identity, fixed for the client's lifetime.
    pub principal_id: String,
    /// The host-owned durable journal root the staged writes need; the module never creates it.
    pub journal_dir: Option<String>,
}

/// How the host asks for one new Mind.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct CreateMindOptions {
    /// The Mind id to use; absent mints a fresh one.
    pub mind_id: Option<String>,
    /// The display label to give it.
    pub display_name: Option<String>,
}

/// The lifecycle status of one Mind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum MindStatusKind {
    /// The Mind accepts writes.
    Active,
    /// The Mind refuses writes.
    Frozen,
}

/// One Mind as the authority holds it.
#[derive(Debug, Clone, JsObject)]
pub struct MindInfo {
    /// The Mind id.
    pub id: String,
    /// The display label the host gave it, when it has one.
    pub display_name: Option<String>,
    /// Its lifecycle status.
    pub status: MindStatusKind,
    /// The Knowledge collection that holds its carrier entry.
    pub knowledge_collection: String,
    /// The Knowledge entry that carries its cognition.
    pub carrier_entry_id: String,
    /// The RFC 3339 timestamp the authority created it at.
    pub created_at: String,
}

/// An owning client: one authority database, one tenant and one fixed
/// authenticated principal, shared by every Mind handle it opens.
#[class]
pub struct MindcoreClient {
    principal_id: String,
    tenant: String,
    closed: Arc<AtomicBool>,
}

#[class]
impl MindcoreClient {
    /// Opens one owning client over `options`.
    ///
    /// The options are validated before any file is touched. One client owns
    /// one physical authority database per process: a second open against the
    /// same database is refused.
    pub async fn open(options: OpenClientOptions) -> Result<MindcoreClient, JsError> {
        let _ = options;
        Err(unwired("open"))
    }

    /// Reads a structured refusal out of a thrown value.
    ///
    /// Answers `null` for any throw that is not a Mindcore refusal.
    pub fn parse_refusal(error: RefusalProbe) -> Option<crate::error::MindcoreRefusal> {
        let _ = error;
        None
    }

    /// The authenticated principal every call of this client runs under.
    #[getter]
    pub fn principal_id(&self) -> String {
        self.principal_id.clone()
    }

    /// The tenant this client's authority root resolves minds under.
    #[getter]
    pub fn tenant(&self) -> String {
        self.tenant.clone()
    }

    /// Whether `close` released this client's authority connection.
    #[getter]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::SeqCst)
    }

    /// Creates one Mind under this client's tenant.
    pub async fn create_mind(
        this: Instance<Self>,
        options: Option<CreateMindOptions>,
    ) -> Result<MindInfo, JsError> {
        let _ = (this, options);
        Err(unwired("createMind"))
    }

    /// Lists the Minds this client's principal may see.
    pub async fn list_minds(this: Instance<Self>) -> Result<Vec<MindInfo>, JsError> {
        let _ = this;
        Err(unwired("listMinds"))
    }

    /// Reads one Mind's current info.
    pub async fn get_mind(this: Instance<Self>, mind_id: String) -> Result<MindInfo, JsError> {
        let _ = (this, mind_id);
        Err(unwired("getMind"))
    }

    /// Opens an independent handle on `mind_id`.
    pub async fn open_mind(
        this: Instance<Self>,
        mind_id: String,
    ) -> Result<MindHandle, JsError> {
        let _ = (this, mind_id);
        Err(unwired("openMind"))
    }

    /// Closes this client and the handles it opened.
    ///
    /// Idempotent: once closed, every later call refuses, and a cold reopen of
    /// the same authority database in this process succeeds.
    pub async fn close(this: Instance<Self>) -> Result<(), JsError> {
        let _ = this;
        Err(unwired("close"))
    }
}

/// One Mind's handle: bound to one Mind and one fixed authenticated principal,
/// and independent of every sibling handle over the same client.
#[class]
pub struct MindHandle {
    mind_id: String,
    principal_id: String,
    carrier_entry_id: String,
    closed: bool,
}

#[class]
impl MindHandle {
    /// The Mind this handle is bound to.
    #[getter]
    pub fn mind_id(&self) -> String {
        self.mind_id.clone()
    }

    /// The authenticated principal every call of this handle runs under.
    #[getter]
    pub fn principal_id(&self) -> String {
        self.principal_id.clone()
    }

    /// The Knowledge entry that carries this Mind's cognition.
    #[getter]
    pub fn carrier_entry_id(&self) -> String {
        self.carrier_entry_id.clone()
    }

    /// Whether this handle was closed or its client was.
    #[getter]
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// This Mind's current info.
    pub fn info(&self) -> Result<MindInfo, JsError> {
        Err(unwired("mind.info"))
    }

    /// Closes only this handle: sibling handles and the client stay usable.
    pub fn close(&mut self) {
        self.closed = true;
    }
}
