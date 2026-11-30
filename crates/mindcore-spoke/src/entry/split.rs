//! The wire write split: every put is a gate write, a legacy write, or a named refusal
//! (`tenant-authority.md` §3).
//!
//! The label decides, and it is total. A put whose `entry_type` is [`DOCUMENT_TYPE`] is a document
//! write and runs on the gate; every other put keeps the SQLite path unchanged. There is no third
//! outcome between them: a labelled write whose id breaks the prefix rule is refused with a named
//! reason rather than silently demoted to the other path, and the SQLite path itself refuses an
//! unlabelled create under the reserved prefix (the guard in `RoutedKnowledgeStore::served_put`,
//! which owns that transaction).
//!
//! Caller intent travels in the entry's own `extensions` bag under [`HOST_NAMESPACE`], the channel
//! the dual-store ADR sanctions for `document_ref`: `document_ref` (a qualified collection and
//! entry id), `request_id` (the intent key), `dependencies` (the declared version fence) and
//! `document` (the bytes to store; absent is a tombstone). None of them is persisted as an entry
//! extension — the response drops the whole namespace and writes back only the receipt.
//!
//! **The receipt answers a replay.** A document write whose `(principal, request_id)` already has
//! an intent row does not stage; the gate's decider answers it, and the answer travels as
//! `entry.extensions.mindcore.write_receipt` on the put response (§3.4). `unknown` produces no
//! receipt member at all, because `unknown` is what *not* finding an intent row means.
//!
//! Reads are split by the same rule (§4): a `spec.` id is routed by its claim — head first, claim
//! second — so the pre-read a serving face performs before its own write gate decides by the route
//! this port decides, and a document's update, delete and replay pass it.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Map, Value};

use mindcore_sqlite::entry::{read_claim, ClaimState, DOCUMENT_REF_MISMATCH, REQUEST_ID_REQUIRED};
use mindcore_sqlite::minds::registered_collection;
use mindcore_sqlite::{
    TenantAuthorities, TenantDb, CALLER_NAMESPACE, SESSION_MEMBER, TENANT_MEMBER,
};
use spoke_operations::{
    spoke_reject, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::ExtensionKey as EntryKey;
use spoke_schemas::{ExtensionKey, KnowledgeEntry, Scope};

use mindcore_spi::knowledge::{DocumentRef, DocumentStore, KnowledgeError};

use super::activation;
use super::gate::{self, GateRequest};
use super::receipt::{Outcome, Receipt};
use super::TenantRepos;

/// The wire label that makes a write a document write (§3.2).
pub const DOCUMENT_TYPE: &str = "spec";

/// The id prefix the reserved type travels with (§3.2).
pub const DOCUMENT_PREFIX: &str = "spec.";

/// `details.reason` of a labelled write whose id does not start with [`DOCUMENT_PREFIX`].
pub const DOCUMENT_LABEL_INVALID: &str = "DOCUMENT_LABEL_INVALID";

/// The host namespace the caller's write intent rides in.
const HOST_NAMESPACE: &str = "mindcore";

/// The member carrying the document's bytes. Absent is a tombstone, which is a delete (§3.1).
const DOCUMENT_MEMBER: &str = "document";

/// The member carrying the qualified target, when the write names one.
const DOCUMENT_REF_MEMBER: &str = "document_ref";

/// The member carrying the caller's request id, the intent key (§3.1).
const REQUEST_ID_MEMBER: &str = "request_id";

/// The member carrying the declared dependency fence (§3.1).
const DEPENDENCIES_MEMBER: &str = "dependencies";

/// The response member the receipt travels in (§3.4).
const RECEIPT_MEMBER: &str = "write_receipt";

/// The calling surface's own name; not caller-supplied (§2.1 step 1).
const TOOL: &str = "knowledge-port";

/// The attempt lease a served write reserves: the sweeper's TTL, so a served write and a swept one
/// expire on the same clock.
const LEASE_SECONDS: i64 = 600;

fn host_key() -> EntryKey {
    EntryKey::try_from(HOST_NAMESPACE).expect("the host namespace matches the key pattern")
}

fn caller_key() -> ExtensionKey {
    ExtensionKey::try_from(CALLER_NAMESPACE).expect("the caller namespace matches the key pattern")
}

/// The write split: the label decides, and a labelled write runs on the gate.
///
/// The legacy store is the storage port this face would serve without the split
/// (`RoutedKnowledgeStore` today); a write the label does not claim reaches it unchanged. The
/// document stores are composed from the same tenant cache, so the gate writes into the tenant the
/// binding selected and no caller value can name another.
pub struct SplitKnowledgePort {
    authorities: Arc<TenantAuthorities>,
    legacy: Arc<dyn ScopedKnowledgePort + Send + Sync>,
    repos: Arc<TenantRepos>,
}

impl SplitKnowledgePort {
    pub fn new(
        authorities: Arc<TenantAuthorities>,
        legacy: Arc<dyn ScopedKnowledgePort + Send + Sync>,
    ) -> Self {
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        Self {
            authorities,
            legacy,
            repos,
        }
    }

    /// The admitted caller, its tenant and that tenant's authority.
    ///
    /// The composed face has already applied the shape rule and the grant; the split re-derives
    /// the binding because a document write must name its principal, its session and its tenant,
    /// and a port installed without the face must refuse rather than invent one.
    async fn admitted(&self, scope: &Scope) -> SpokeResult<Admitted> {
        let Some(namespace) = scope
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.0.get(&caller_key()))
        else {
            return not_authorized();
        };
        let member = |name: &str| match namespace.get(name).and_then(Value::as_str) {
            Some(value) if !value.is_empty() => Some(value.to_string()),
            _ => None,
        };
        let (Some(principal), Some(tenant), Some(session)) = (
            member("principal"),
            member(TENANT_MEMBER),
            member(SESSION_MEMBER),
        ) else {
            return not_authorized();
        };
        match self.authorities.for_tenant(&tenant).await {
            SpokeResult::Ok(authority) => SpokeResult::Ok(Admitted {
                principal,
                tenant,
                session,
                authority,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// One document write: §3.1's addressing, then the gate's seven steps, then its receipt.
    async fn gated(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base: Option<u64>,
        namespace: &Map<String, Value>,
    ) -> SpokeResult<KnowledgeEntry> {
        let admitted = match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // §3.3 row 1 before any statement that opens a store: a cold tenant refuses without its
        // repository ever being created, and an initialization failure cannot mask the refusal.
        if let SpokeResult::Reject(reject) =
            activation::require_activated(&admitted.authority.pool).await
        {
            return SpokeResult::Reject(reject);
        }
        let registered =
            match registered_collection(&admitted.authority.pool, &scope.scope_id).await {
                SpokeResult::Ok(Some(collection)) => collection,
                SpokeResult::Ok(None) => return not_authorized(),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        let request_id = match namespace.get(REQUEST_ID_MEMBER).and_then(Value::as_str) {
            Some(id) if !id.is_empty() && id.len() <= 128 => id.to_string(),
            _ => {
                return reason(
                    REQUEST_ID_REQUIRED,
                    "the write names no request id in 1 to 128 bytes",
                )
            }
        };
        let target = match target(namespace, &registered, &entry.entry_id) {
            SpokeResult::Ok(target) => target,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let bytes = match document_bytes(namespace) {
            SpokeResult::Ok(bytes) => bytes,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let dependencies = namespace.get(DEPENDENCIES_MEMBER);
        let digest = match request_digest(
            scope.scope_id.as_str(),
            target.collection.as_str(),
            target.entry_id.as_str(),
            &entry,
            dependencies,
        ) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let store = match self.repos.for_tenant(&admitted.tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let lease = (Utc::now() + Duration::seconds(LEASE_SECONDS))
            .to_rfc3339_opts(SecondsFormat::Nanos, true);
        let request = GateRequest {
            principal_id: &admitted.principal,
            session_id: &admitted.session,
            request_id: &request_id,
            request_digest: &digest,
            tool: TOOL,
            targets: vec![gate::Target {
                collection: target.collection,
                entry_id: target.entry_id,
                base: expected_base,
                bytes,
            }],
            dependencies,
            lease_expires_at: &lease,
        };
        let receipt = match gate::write(&admitted.authority.pool, &store, &request).await {
            SpokeResult::Ok(receipt) => receipt,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(answer(entry, &request_id, &digest, receipt))
    }
    /// The claim-routed by-id read (§4), repeated at this boundary so the pre-read a serving face
    /// performs before its own write gate decides by the same route.
    async fn routed_get(&self, scope: &Scope, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        if !entry_id.starts_with(DOCUMENT_PREFIX) {
            return self
                .legacy
                .get_scoped_knowledge_entry(scope, entry_id)
                .await;
        }
        let admitted = match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let registered =
            match registered_collection(&admitted.authority.pool, &scope.scope_id).await {
                SpokeResult::Ok(Some(collection)) => collection,
                SpokeResult::Ok(None) => return not_authorized(),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        let claim = match read_claim(&admitted.authority.pool, &registered, entry_id).await {
            SpokeResult::Ok(claim) => claim,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match claim.as_ref().map(|claim| claim.state) {
            Some(ClaimState::Published) | Some(ClaimState::Reserved) => {}
            _ => {
                return self
                    .legacy
                    .get_scoped_knowledge_entry(scope, entry_id)
                    .await
            }
        }
        let store = match self.repos.for_tenant(&admitted.tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let document = DocumentRef {
            collection: registered,
            entry_id: entry_id.to_string(),
        };
        let head = match store.head(&document).await {
            Ok(head) => head,
            Err(error) => return store_unavailable(error),
        };
        let Some(head) = head else {
            // §4: a reservation with no head routes no read to the file store and answers absent.
            return not_found(entry_id);
        };
        // Head first, claim second: a head under a `reserved` claim is a publication its claim
        // update never recorded, and the repair is best effort — the read is not failed for it.
        if claim
            .as_ref()
            .is_some_and(|claim| claim.state == ClaimState::Reserved)
        {
            if let (Some(principal), Some(request)) = (
                claim
                    .as_ref()
                    .and_then(|claim| claim.principal_id.as_deref()),
                claim.as_ref().and_then(|claim| claim.request_id.as_deref()),
            ) {
                let claim_target = mindcore_sqlite::entry::ClaimTarget {
                    collection: document.collection.as_str(),
                    entry_id,
                };
                let _ = mindcore_sqlite::entry::publish_claim(
                    &admitted.authority.pool,
                    principal,
                    request,
                    &claim_target,
                )
                .await;
            }
        }
        if head.deleted {
            // A tombstone names nothing to serve; it answers absent like a missing id (§4).
            return not_found(entry_id);
        }
        let version = mindcore_spi::knowledge::DocumentVersion {
            document: document.clone(),
            version: head.version,
        };
        let bytes = match store.blob(&version).await {
            Ok(bytes) => bytes,
            Err(error) => return store_unavailable(error),
        };
        let compilation = mindcore_knowledge::compiler::compile(&bytes);
        let card = compilation.metadata;
        let name = card
            .as_ref()
            .map(|card| card.canonical_path.clone())
            .unwrap_or_else(|| entry_id.to_string());
        let served = KnowledgeEntry {
            adoption_anchor: None,
            body: spoke_schemas::knowledge_entry::KnowledgeEntryBody {
                summary: card.as_ref().map(|card| card.summary.clone()),
                tags: card
                    .as_ref()
                    .map(|card| card.tags.clone())
                    .unwrap_or_default(),
                ..Default::default()
            },
            canonical_name:
                match spoke_schemas::knowledge_entry::KnowledgeEntryCanonicalName::try_from(name) {
                    Ok(name) => name,
                    Err(_) => {
                        return store_unavailable(KnowledgeError::InvalidDocument(
                            "the compiled name is not a wire name".to_string(),
                        ))
                    }
                },
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_string(),
            entry_type: DOCUMENT_TYPE.to_string(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: Some(head.version),
            schema_version: std::num::NonZeroU64::new(1).expect("non-zero wire baseline"),
            source_anchor: None,
            status: "confirmed".to_string(),
            updated_at: None,
        };
        SpokeResult::Ok(served)
    }
}

#[async_trait]
impl ScopedKnowledgePort for SplitKnowledgePort {
    /// A read is claim-routed like its put: the pre-read a serving face performs before its own
    /// write gate must decide by the same route (§4), or a document update, delete and replay
    /// never pass it.
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        self.routed_get(scope, entry_id).await
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        if entry.entry_type != DOCUMENT_TYPE {
            return self
                .legacy
                .put_scoped_knowledge_entry(scope, entry, expected_base_revision)
                .await;
        }
        // §3.2: the reserved type and the reserved prefix travel together. A half-labelled write is
        // a caller mistake, never a silent demotion to the SQLite path.
        if !entry.entry_id.starts_with(DOCUMENT_PREFIX) {
            return reason(
                DOCUMENT_LABEL_INVALID,
                format!("a {DOCUMENT_TYPE} entry id must start with {DOCUMENT_PREFIX}"),
            );
        }
        let namespace = entry
            .extensions
            .get(&host_key())
            .cloned()
            .unwrap_or_default();
        self.gated(scope, entry, expected_base_revision, &namespace)
            .await
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        self.legacy.list_scoped_knowledge_entries(scope).await
    }
}

/// What an admitted split call carries forward.
struct Admitted {
    principal: String,
    tenant: String,
    session: String,
    authority: Arc<TenantDb>,
}

/// The resolved write target: the qualified ref when the caller named one, the Mind's own
/// collection otherwise (§3.1).
struct Addressed {
    collection: String,
    entry_id: String,
}

/// §3.1's addressing: `document_ref` is authoritative when present, and its `entry_id` must be the
/// submitted entry's own id before any statement.
///
/// A ref naming a collection that is not the Mind's registered one is refused: grants are keyed by
/// the Mind's space, so this face holds no grant for another collection, and accepting the name
/// would let a caller write a collection it was never admitted to.
fn target(
    namespace: &Map<String, Value>,
    registered: &str,
    entry_id: &str,
) -> SpokeResult<Addressed> {
    let Some(reference) = namespace.get(DOCUMENT_REF_MEMBER) else {
        return SpokeResult::Ok(Addressed {
            collection: registered.to_string(),
            entry_id: entry_id.to_string(),
        });
    };
    let field = |name: &str| {
        reference
            .get(name)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
    };
    let (Some(collection), Some(referenced)) = (field("collection"), field("entry_id")) else {
        return mismatch("the document ref names no collection and entry id");
    };
    if referenced != entry_id {
        return mismatch(format!(
            "the document ref names {referenced} but the entry is {entry_id}"
        ));
    }
    if collection != registered {
        return not_authorized();
    }
    SpokeResult::Ok(Addressed {
        collection,
        entry_id: referenced,
    })
}

/// Omission is the only delete signal: the gate turns the empty candidate into the canonical empty
/// compilation and a delete of the named base version.
fn document_bytes(namespace: &Map<String, Value>) -> SpokeResult<Vec<u8>> {
    match namespace.get(DOCUMENT_MEMBER) {
        None => SpokeResult::Ok(Vec::new()),
        // A present empty string is a submission with no content; it must not be mistaken for the
        // tombstone and silently delete the document.
        Some(Value::String(bytes)) if bytes.is_empty() => spoke_reject(
            SpokeRejectCode::InvalidInput,
            "the document member carries no bytes; omit it to delete the document",
            None,
        ),
        Some(Value::String(bytes)) => SpokeResult::Ok(bytes.clone().into_bytes()),
        Some(_) => spoke_reject(
            SpokeRejectCode::InvalidInput,
            "the document member must be the document's bytes as a string",
            None,
        ),
    }
}

/// The request digest (§1.3): the canonical identity of one logical document write.
///
/// The typed port drops the original request envelope, so the identity is rebuilt from what the
/// write names: the Mind (`scope_id` — two Minds in one tenant are two subjects), the resolved
/// target (`document_ref` must never alias another address), the submitted entry — content
/// included — and the declared dependencies. The caller's fence (`expected_base_revision`) is
/// deliberately absent: the serving face's CAS refuses a replayed put that names an occupied id or
/// a stale base, so the only replay that reaches this port re-reads the served document and
/// resubmits at the served base — the same logical write, and it must hash as one. The minted
/// session and the caller binding are excluded for the same reason: they change on reconnect.
pub fn request_digest(
    scope_id: &str,
    collection: &str,
    entry_id: &str,
    entry: &KnowledgeEntry,
    dependencies: Option<&Value>,
) -> SpokeResult<String> {
    let submission = serde_json::json!({
        "scope_id": scope_id,
        "target": { "collection": collection, "entry_id": entry_id },
        "entry": entry,
        "dependencies": dependencies,
    });
    match crate::policy::digest(&submission) {
        Ok(digest) => SpokeResult::Ok(digest),
        Err(reject) => SpokeResult::Reject(reject.into_spoke()),
    }
}

/// The put response: the published version when there is one, and the receipt unless the state is
/// `unknown` (§3.4).
///
/// The caller's intent members never travel back — they are request data, not entry extensions —
/// so the whole host namespace is dropped and the receipt is the only thing written into it.
fn answer(
    mut entry: KnowledgeEntry,
    request_id: &str,
    digest: &str,
    receipt: Receipt,
) -> KnowledgeEntry {
    entry.extensions.remove(&host_key());
    let (state, outcomes) = match receipt {
        Receipt::Committed(outcomes) => ("committed", outcomes),
        Receipt::Incomplete(outcomes) => ("incomplete", outcomes),
        Receipt::InFlight => ("in_flight", Vec::new()),
        Receipt::Unknown => return entry,
    };
    let published: Option<&Outcome> = outcomes
        .iter()
        .find(|outcome| outcome.published && outcome.entry_id == entry.entry_id);
    if let Some(version) = published.and_then(|outcome| outcome.version) {
        entry.revision = Some(version);
    }
    let mut member = Map::new();
    member.insert(
        REQUEST_ID_MEMBER.to_string(),
        Value::String(request_id.to_string()),
    );
    member.insert("digest".to_string(), Value::String(digest.to_string()));
    member.insert("state".to_string(), Value::String(state.to_string()));
    member.insert(
        "outcomes".to_string(),
        serde_json::to_value(&outcomes).unwrap_or(Value::Array(Vec::new())),
    );
    let mut namespace = Map::new();
    namespace.insert(RECEIPT_MEMBER.to_string(), Value::Object(member));
    entry.extensions.insert(host_key(), namespace);
    entry
}

fn not_found<T>(entry_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::KnowledgeEntryNotFound,
        format!("no knowledge entry {entry_id} in the admitted scope"),
        None,
    )
}

fn store_unavailable<T>(error: KnowledgeError) -> SpokeResult<T> {
    let _ = error;
    spoke_reject(
        SpokeRejectCode::InternalError,
        "knowledge storage is unavailable",
        None,
    )
}

fn not_authorized<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotAuthorized,
        "knowledge scope not authorized",
        None,
    )
}

fn mismatch<T>(message: impl Into<String>) -> SpokeResult<T> {
    reason(DOCUMENT_REF_MISMATCH, message)
}

fn reason<T>(reason: &str, message: impl Into<String>) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("reason".to_string(), Value::String(reason.to_string()));
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: message.into(),
        details: Some(details),
    })
}
