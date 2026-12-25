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
//! **Reads are not split here.** The §4 read decision belongs to `MindKnowledgePort` alone (D45):
//! this port only writes, and its `get` delegates to the wrapped face. An earlier revision repeated
//! the claim routing here, which made the same document reachable through two different readers.
//!
//! **A put never answers `unknown`.** `unknown` is the receipt-lookup state that says no durable
//! record proves this request published; it is not a put result, and the gate refuses it before
//! answering. A put that reaches this port either published, is in flight, or is refused.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{Duration, SecondsFormat, Utc};
use serde_json::{Map, Value};

use crate::spoke::served_knowledge::{storage_unavailable, ScopedKnowledgeBoundary};
use mindcore_sqlite::entry::{DOCUMENT_REF_MISMATCH, REQUEST_ID_REQUIRED};
use mindcore_sqlite::minds::registered_collection;
use mindcore_sqlite::{
    ScopedKnowledgePortInTx, ScopedPutGuard, TenantAuthorities, TenantDb, CALLER_NAMESPACE,
    SESSION_MEMBER, TENANT_MEMBER,
};
use spoke_operations::{
    spoke_reject, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::{ExtensionKey as EntryKey, SourceAnchor};
use spoke_schemas::{ExtensionKey, KnowledgeEntry, Scope};

use super::activation;
use super::batch::{BatchIdentity, BATCH_MECHANISM_MISMATCH};
use super::gate::{self, GateRequest};
use super::receipt::{Outcome, Receipt};
use super::TenantRepos;

/// The wire label that makes a write a document write (§3.2).
pub const DOCUMENT_TYPE: &str = mindcore_sqlite::DOCUMENT_ENTRY_TYPE;

/// The id prefix the reserved type travels with (§3.2).
pub const DOCUMENT_PREFIX: &str = "spec.";

/// `details.reason` of a labelled write whose id does not start with [`DOCUMENT_PREFIX`].
pub const DOCUMENT_LABEL_INVALID: &str = "DOCUMENT_LABEL_INVALID";

/// The host namespace the caller's write intent rides in.
pub(crate) const HOST_NAMESPACE: &str = "mindcore";

/// The member carrying the document's bytes. Absent is a tombstone, which is a delete (§3.1).
pub(crate) const DOCUMENT_MEMBER: &str = "document";

/// The member carrying the qualified target, when the write names one.
pub(crate) const DOCUMENT_REF_MEMBER: &str = "document_ref";

/// The member carrying the caller's request id, the intent key (§3.1).
pub(crate) const REQUEST_ID_MEMBER: &str = "request_id";

/// The member carrying the declared dependency fence (§3.1).
pub(crate) const DEPENDENCIES_MEMBER: &str = "dependencies";

/// The source-anchor member carrying a document's relative display path, when it declares one.
const PATH_MEMBER: &str = "path";

/// The response member the receipt travels in (§3.4).
pub(crate) const RECEIPT_MEMBER: &str = "write_receipt";

/// The calling surface's own name; not caller-supplied (§2.1 step 1).
const TOOL: &str = "knowledge-port";

pub use mindcore_sqlite::{document_in_transaction, DOCUMENT_IN_TRANSACTION};

/// The attempt lease a served write reserves: the sweeper's TTL, so a served write and a swept one
/// expire on the same clock.
const LEASE_SECONDS: i64 = 600;

pub(crate) fn host_key() -> EntryKey {
    EntryKey::try_from(HOST_NAMESPACE).expect("the host namespace matches the key pattern")
}

/// The caller's principal as the wire names it, for keys that only need to match concurrent
/// callers of one identity. Not an authority check — admission inside each boundary owns that.
pub(crate) fn caller_principal(scope: &Scope) -> Option<String> {
    scope
        .extensions
        .as_ref()
        .and_then(|extensions| extensions.0.get(&caller_key()))
        .and_then(|namespace| namespace.get("principal"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn caller_key() -> ExtensionKey {
    ExtensionKey::try_from(CALLER_NAMESPACE).expect("the caller namespace matches the key pattern")
}

/// The write split: the label decides, and a labelled write runs on the gate.
///
/// The legacy store is the storage port this face would serve without the split
/// (`RoutedKnowledgeStore` today); a write the label does not claim reaches it unchanged. The
/// document stores come from the process's one [`TenantRepos`], which the host warms at startup and
/// the sweeper reuses (`tenant-authority.md` §1.5): a first labelled write on a connection therefore
/// finds the tenant's recovered store already open instead of reopening and recovering the
/// repository under a bound socket.
pub struct SplitKnowledgePort {
    authorities: Arc<TenantAuthorities>,
    legacy: Arc<dyn ScopedKnowledgeBoundary>,
    /// The process's one document-store cache, or `None` when it was built over another authority
    /// set — a port whose two halves name different roots refuses every document write (QC1-R2-01).
    repos: Option<Arc<TenantRepos>>,
}

/// One document a batch writes, after the caller's own anchor and identity validation.
pub(crate) struct DocumentTarget<'a> {
    pub entry: &'a KnowledgeEntry,
    /// `document_ref.collection`, or `None` for the Mind's registered collection.
    pub collection: Option<&'a str>,
    /// The version the writer read; `None` for a create.
    pub expected_base: Option<u64>,
    /// The document bytes; `None` is a tombstone (a delete), as omission is today.
    pub bytes: Option<&'a [u8]>,
}

impl SplitKnowledgePort {
    /// One batch document write: the same addressing and the same gate as a single put, over the
    /// declared targets in declared order.
    ///
    /// Three values stay distinct: the receipt's `item_list_digest` names the declared list, the
    /// operation `request_digest` names the declared list **plus its dependencies fence**, and the
    /// gate request id (`b.` + JCS over the identity and an empty item id) is the intent and
    /// declaration lookup key. This call takes the operation digest, so the gate's own
    /// `REQUEST_DIGEST_MISMATCH` refusal is the batch identity conflict. The gate takes the
    /// decision point once for the whole list: a refusal on any target publishes nothing.
    ///
    /// The flag is the gate's own: `true` exactly when a terminal receipt already stood for this
    /// request when the call arrived, never inferred from the declaration or from a row count.
    pub(crate) async fn publish_documents(
        &self,
        scope: &Scope,
        request_id: &str,
        request_digest: &str,
        targets: &[DocumentTarget<'_>],
        dependencies: Option<&Value>,
    ) -> SpokeResult<(Receipt, bool)> {
        let Some(repos) = self.repos.as_ref() else {
            return unpaired();
        };
        let admitted = match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            activation::require_activated(&admitted.authority.connection).await
        {
            return SpokeResult::Reject(reject);
        }
        #[cfg(test)]
        connection_fault::close_armed(&admitted.tenant, &admitted.authority.connection).await;
        let registered = {
            // Only a missing registration is an authorization answer: a connection this caller
            // could not acquire is a storage refusal, exactly as the registered-collection read
            // reports it everywhere else.
            let mut lease = match admitted.authority.connection.acquire().await {
                Ok(lease) => lease,
                Err(_) => return storage_unavailable(),
            };
            match registered_collection(&mut *lease, &scope.scope_id).await {
                SpokeResult::Ok(Some(collection)) => collection,
                SpokeResult::Ok(None) => return not_authorized(),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let mut written = Vec::with_capacity(targets.len());
        let mut declared = Vec::new();
        for target in targets {
            let referenced = target
                .collection
                .map(|collection| (collection.to_string(), target.entry.entry_id.to_string()));
            let addressed = match addressed(referenced, &registered, target.entry.entry_id.as_str())
            {
                SpokeResult::Ok(addressed) => addressed,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let bytes = match target.bytes {
                // Omission is the only delete signal; present-but-empty content is refused so the
                // two mechanisms cannot disagree about the same bytes.
                None => Vec::new(),
                Some([]) => {
                    return reason(
                        crate::spoke::entry::batch::EMPTY_DOCUMENT,
                        "empty document bytes are not content; omit the bytes to delete",
                    )
                }
                Some(bytes) => bytes.to_vec(),
            };
            match path_anchor(target.entry) {
                SpokeResult::Ok(Some(anchor)) => declared.push(gate::DeclaredAnchor {
                    collection: addressed.collection.clone(),
                    entry_id: addressed.entry_id.clone(),
                    anchor,
                }),
                SpokeResult::Ok(None) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            written.push(gate::Target {
                collection: addressed.collection,
                entry_id: addressed.entry_id,
                base: target.expected_base,
                bytes,
            });
        }
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        let store = match repos.for_tenant(&admitted.tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let lease = (Utc::now() + Duration::seconds(LEASE_SECONDS))
            .to_rfc3339_opts(SecondsFormat::Nanos, true);
        let request = GateRequest {
            principal_id: &admitted.principal,
            session_id: &admitted.session,
            request_id,
            request_digest,
            tool: TOOL,
            targets: written,
            dependencies,
            lease_expires_at: &lease,
        };
        gate::write_declared_with_replay(
            &admitted.authority.connection,
            &store,
            &request,
            repos.services(),
            &declared,
        )
        .await
    }

    /// The digest `identity` is already bound to on this tenant, if any. It reads the same two
    /// records [`Self::declare_documents`] coordinates and takes the same admission, so a caller
    /// can compare a retained declaration with a re-encoding of its sources before it declares.
    pub async fn recorded_request_digest(
        &self,
        scope: &Scope,
        identity: &BatchIdentity,
    ) -> SpokeResult<Option<String>> {
        if self.repos.is_none() {
            return unpaired();
        }
        let admitted = match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            activation::require_activated(&admitted.authority.connection).await
        {
            return SpokeResult::Reject(reject);
        }
        let gate_request_id = match identity.request_id(scope.scope_id.as_str(), "") {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        mindcore_sqlite::batch::recorded_request_digest(
            &admitted.authority.connection,
            &mindcore_sqlite::batch::Declaration {
                principal_id: &admitted.principal,
                scope_id: &scope.scope_id,
                batch_id: &identity.batch_id,
                correction_round: i64::from(identity.correction_round),
                request_digest: "",
                mechanism: mindcore_sqlite::batch::GATE_MECHANISM,
                gate_request_id: &gate_request_id,
            },
        )
        .await
    }

    /// Bind a document batch's declaration, coordinated with the gate's own record of it.
    ///
    /// Both mechanisms — the gate run, before its decision point, and the sequential fallback,
    /// before its first item — bind the batch identity's declaration here: an equal digest is a
    /// replay and a different one is refused with the gate's own `IDEMPOTENCY_CONFLICT`, so one
    /// identity names one declared operation whichever mechanism runs it, and a reused identity
    /// writes nothing. Concurrent submissions serialize on the record's own immediate transaction:
    /// exactly one declaration per identity wins and the other caller refuses. `request_digest`
    /// covers the declared list and fence exactly as the gate request digest does.
    ///
    /// A batch that ran through the gate before this table existed declared through its write
    /// intent, so the record is coordinated with that intent in the same transaction: other bytes
    /// refuse without pinning the identity, equal bytes are adopted and keep reaching the gate's
    /// recorded receipt. The identity also runs on the mechanism that bound it — the other one
    /// refuses by name, because the record is an identity record, not a resume authority: no
    /// receipt or per-item outcome crosses mechanisms, and a second mechanism never rewrites what
    /// the first published. The record reserves nothing — no document claim, head or lease.
    pub(crate) async fn declare_documents(
        &self,
        scope: &Scope,
        identity: &BatchIdentity,
        request_digest: &str,
        mechanism: &str,
    ) -> SpokeResult<()> {
        if self.repos.is_none() {
            return unpaired();
        }
        let admitted = match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            activation::require_activated(&admitted.authority.connection).await
        {
            return SpokeResult::Reject(reject);
        }
        let gate_request_id = match identity.request_id(scope.scope_id.as_str(), "") {
            SpokeResult::Ok(request_id) => request_id,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let declaration = mindcore_sqlite::batch::Declaration {
            principal_id: &admitted.principal,
            scope_id: &scope.scope_id,
            batch_id: &identity.batch_id,
            correction_round: i64::from(identity.correction_round),
            request_digest,
            mechanism,
            gate_request_id: &gate_request_id,
        };
        match mindcore_sqlite::batch::declare_batch(&admitted.authority.connection, &declaration)
            .await
        {
            SpokeResult::Ok(
                mindcore_sqlite::batch::Declared::Fresh
                | mindcore_sqlite::batch::Declared::Replayed,
            ) => SpokeResult::Ok(()),
            SpokeResult::Ok(mindcore_sqlite::batch::Declared::Conflict) => {
                // The gate's own answer for a request that already names other bytes — in the
                // declaration record or in the gate intent an upgraded store carries: one batch
                // identity never names two declarations, and a refused submission never pins the
                // identity to the bytes it was refused for.
                SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::IdempotencyConflict,
                    message: "this batch identity declared another list".to_owned(),
                    details: Some(Map::from_iter([(
                        "reason".to_owned(),
                        Value::String(super::intent::REQUEST_DIGEST_MISMATCH.to_owned()),
                    )])),
                })
            }
            SpokeResult::Ok(mindcore_sqlite::batch::Declared::MechanismMismatch) => {
                // The identity already runs on the other mechanism. The declaration is an identity
                // record, not a resume authority: no receipt or per-item outcome crosses
                // mechanisms, so the caller resumes there or corrects under a new identity — and
                // the second mechanism never rewrites what the first published.
                SpokeResult::Reject(SpokeReject {
                    code: SpokeRejectCode::RevisionConflict,
                    message: "this batch identity already runs on the other document mechanism"
                        .to_owned(),
                    details: Some(Map::from_iter([(
                        "reason".to_owned(),
                        Value::String(BATCH_MECHANISM_MISMATCH.to_owned()),
                    )])),
                })
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}

impl SplitKnowledgePort {
    pub fn new(
        authorities: Arc<TenantAuthorities>,
        legacy: Arc<dyn ScopedKnowledgeBoundary>,
        repos: Arc<TenantRepos>,
    ) -> Self {
        // One root selects both halves of a write: the cache carries its own authority set, so a
        // caller handing a different one would authorize a claim in one tenant database and
        // publish its head in another tenant's repository. The pair is judged once, here; a
        // mismatch leaves no store to write through rather than two roots to write across.
        let repos = Arc::ptr_eq(&authorities, repos.authorities()).then_some(repos);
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

    /// The authority identity the scope resolves to, for the in-process execution guard.
    ///
    /// The tenant's own directory names one authority; two roots that share a tenant name resolve
    /// to different directories and therefore different guard keys.
    ///
    /// The unpaired refusal runs before `admitted`: a port the constructor rejected must refuse
    /// without opening the tenant, because `for_tenant` creates the tenant directory, database and
    /// migrations — a write for a composition this port can never serve.
    pub(crate) async fn authority_identity(&self, scope: &Scope) -> SpokeResult<String> {
        if self.repos.is_none() {
            return unpaired();
        }
        match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => {
                SpokeResult::Ok(admitted.authority.directory.display().to_string())
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Refuses with `READ_ONLY_SECONDARY` when the scope's tenant authority is not currently opened
    /// in [`mindcore_sqlite::AccessMode::ReadWrite`].
    async fn ensure_tenant_writable(&self, scope: &Scope) -> SpokeResult<()> {
        let Some(tenant) = scope
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.0.get(&caller_key()))
            .and_then(|namespace| namespace.get(TENANT_MEMBER))
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        else {
            return SpokeResult::Ok(());
        };
        let authority = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(authority) => authority,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        SpokeResult::Ok(())
    }

    /// One document write, answering the entry and whether this call replayed a persisted receipt.
    ///
    /// The label decides exactly as the typed port does: a labelled write runs on the gate, every
    /// other put keeps the legacy store unchanged, and that store's answer is never a replay. The
    /// flag is the gate's own, so a caller that reports it never infers it from a second lookup.
    pub async fn put_document(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<(KnowledgeEntry, bool)> {
        if entry.entry_type != DOCUMENT_TYPE {
            if let SpokeResult::Reject(reject) = self.ensure_tenant_writable(scope).await {
                return SpokeResult::Reject(reject);
            }
            return match self
                .put_scoped_knowledge_entry_guarded(
                    scope,
                    entry,
                    expected_base_revision,
                    &mut mindcore_sqlite::NoGuard,
                )
                .await
            {
                SpokeResult::Ok(entry) => SpokeResult::Ok((entry, false)),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            };
        }
        // §3.2: the reserved type and the reserved prefix travel together. A half-labelled write is
        // a caller mistake, never a silent demotion to the SQLite path. The rule is the gate's;
        // answering it here is what keeps the refusal from opening a tenant first.
        if let Some(reject) = gate::label_refusal(&entry.entry_id) {
            return SpokeResult::Reject(reject);
        }
        let namespace = entry
            .extensions
            .get(&host_key())
            .cloned()
            .unwrap_or_default();
        self.gated(scope, entry, expected_base_revision, &namespace)
            .await
    }

    /// One document write: §3.1's addressing, then the gate's seven steps, then its receipt.
    async fn gated(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base: Option<u64>,
        namespace: &Map<String, Value>,
    ) -> SpokeResult<(KnowledgeEntry, bool)> {
        // §3.1 before any state-changing call this face can control. `admitted` below *creates* the
        // tenant directory and opens its authority, so a mismatched ref answered after it would have
        // mutated the tenant for a request that can never be written. The ref's shape and its
        // `entry_id` comparison need nothing from the tenant, so they run first; the collection
        // comparison follows `registered`, which is a read it needs.
        let referenced = match reference(namespace, &entry.entry_id) {
            SpokeResult::Ok(referenced) => referenced,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The two halves of this write must name one root: a composition fault refuses before the
        // tenant is opened, so a request this call can never settle mutates nothing.
        let Some(repos) = self.repos.as_ref() else {
            return unpaired();
        };
        let admitted = match self.admitted(scope).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // §3.3 row 1 before any statement that opens a store: a cold tenant refuses without its
        // repository ever being created, and an initialization failure cannot mask the refusal.
        if let SpokeResult::Reject(reject) =
            activation::require_activated(&admitted.authority.connection).await
        {
            return SpokeResult::Reject(reject);
        }
        #[cfg(test)]
        connection_fault::close_armed(&admitted.tenant, &admitted.authority.connection).await;
        let registered = {
            // Only a missing registration is an authorization answer: a connection this caller
            // could not acquire is a storage refusal, exactly as the registered-collection read
            // reports it everywhere else.
            let mut lease = match admitted.authority.connection.acquire().await {
                Ok(lease) => lease,
                Err(_) => return storage_unavailable(),
            };
            match registered_collection(&mut *lease, &scope.scope_id).await {
                SpokeResult::Ok(Some(collection)) => collection,
                SpokeResult::Ok(None) => return not_authorized(),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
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
        let target = match addressed(referenced, &registered, &entry.entry_id) {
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
            expected_base,
        ) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if admitted.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        let store = match repos.for_tenant(&admitted.tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let lease = (Utc::now() + Duration::seconds(LEASE_SECONDS))
            .to_rfc3339_opts(SecondsFormat::Nanos, true);
        let mut declared = Vec::new();
        match path_anchor(&entry) {
            SpokeResult::Ok(Some(anchor)) => declared.push(gate::DeclaredAnchor {
                collection: target.collection.clone(),
                entry_id: target.entry_id.clone(),
                anchor,
            }),
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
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
        // §2.3 step 1b and §3.4: `unknown` is a receipt-lookup state, not a put result, and the gate
        // refuses it before answering — a put that published nothing never leaves here as `Ok`.
        let (receipt, replayed) = match gate::write_declared_with_replay(
            &admitted.authority.connection,
            &store,
            &request,
            repos.services(),
            &declared,
        )
        .await
        {
            SpokeResult::Ok(answer) => answer,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        answer(entry, &request_id, &digest, receipt, replayed)
    }
}

#[async_trait]
impl ScopedKnowledgePort for SplitKnowledgePort {
    /// A read is not the split's decision: §4 assigns it to the authorized face that wraps this
    /// port, and repeating the claim rule here would open and recover a repository and repair a
    /// claim on a snapshot the face may judge differently. The split routes writes; it passes
    /// reads through.
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        self.legacy
            .get_scoped_knowledge_entry(scope, entry_id)
            .await
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        match self
            .put_document(scope, entry, expected_base_revision)
            .await
        {
            SpokeResult::Ok((entry, _)) => SpokeResult::Ok(entry),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        self.legacy.list_scoped_knowledge_entries(scope).await
    }
}

#[async_trait]
impl ScopedKnowledgePortInTx for SplitKnowledgePort {
    /// The split's guarded put: the document label still decides, and everything else reaches the same
    /// legacy store — with the caller's guard — that the ordinary put reaches.
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        if entry.entry_type == DOCUMENT_TYPE {
            return document_in_transaction(&entry.entry_id);
        }
        self.legacy
            .put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, guard)
            .await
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
#[derive(Debug)]
struct Addressed {
    collection: String,
    entry_id: String,
}

/// §3.1's addressing, first half: the ref's shape and its `entry_id`, which need no tenant read.
///
/// Split from [`addressed`] so this half can run before the tenant is opened: a request whose ref
/// names another entry is refused before `admitted` creates a directory for a write that can never
/// happen.
fn reference(
    namespace: &Map<String, Value>,
    entry_id: &str,
) -> SpokeResult<Option<(String, String)>> {
    let Some(reference) = namespace.get(DOCUMENT_REF_MEMBER) else {
        return SpokeResult::Ok(None);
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
    SpokeResult::Ok(Some((collection, referenced)))
}

/// §3.1's addressing, second half: an unqualified request resolves inside `registered`, and a
/// qualified one must name it. A collection this face holds no grant for is not authorized, because
/// grants are keyed by the Mind's space.
fn addressed(
    referenced: Option<(String, String)>,
    registered: &str,
    entry_id: &str,
) -> SpokeResult<Addressed> {
    let Some((collection, entry_id)) = referenced else {
        return SpokeResult::Ok(Addressed {
            collection: registered.to_string(),
            entry_id: entry_id.to_string(),
        });
    };
    if collection != registered {
        return not_authorized();
    }
    SpokeResult::Ok(Addressed {
        collection,
        entry_id,
    })
}

/// The anchor a declaration carries when it names the new contract's display path, so a v1 or
/// pathless write keeps its metadata row exactly as an import before the path contract left it.
///
/// The member is the display path only when it is a string inside the public bound: a non-string
/// member or an invalid path is a caller mistake, never metadata written and silently unanswered.
pub(crate) fn path_anchor(entry: &KnowledgeEntry) -> SpokeResult<Option<SourceAnchor>> {
    let Some(anchor) = entry.source_anchor.as_ref() else {
        return SpokeResult::Ok(None);
    };
    let Some(namespace) = anchor.extensions.0.get(&host_key()) else {
        return SpokeResult::Ok(None);
    };
    let Some(member) = namespace.get(PATH_MEMBER) else {
        return SpokeResult::Ok(None);
    };
    let Some(path) = member.as_str() else {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "the source anchor path must be a string",
            None,
        );
    };
    if let Err(reason) = mindcore_base::knowledge::validate_display_path(path) {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!("the source anchor path is invalid: {reason}"),
            None,
        );
    }
    SpokeResult::Ok(Some(anchor.clone()))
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
/// included — the declared dependencies, and the caller's own fence (`expected_base_revision`):
/// the same request id aimed at the same document over a different baseline is a changed
/// operation, and must conflict rather than answer the earlier receipt. The minted session and the
/// caller binding are excluded: they change on reconnect and name no part of the write.
pub fn request_digest(
    scope_id: &str,
    collection: &str,
    entry_id: &str,
    entry: &KnowledgeEntry,
    dependencies: Option<&Value>,
    expected_base: Option<u64>,
) -> SpokeResult<String> {
    let submission = serde_json::json!({
        "scope_id": scope_id,
        "target": { "collection": collection, "entry_id": entry_id },
        "entry": entry,
        "dependencies": dependencies,
        "expected_base_revision": expected_base,
    });
    match crate::spoke::policy::digest(&submission) {
        Ok(digest) => SpokeResult::Ok(digest),
        Err(reject) => SpokeResult::Reject(reject.into_spoke()),
    }
}

/// The put response: the published version when there is one, and the receipt (§3.4).
///
/// `unknown` is refused rather than answered: it names a write that published nothing, not a put
/// result. The gate already refuses it, so this arm is the boundary's own guarantee restated where
/// the response is built rather than a panic nobody can reach.
///
/// The caller's intent members never travel back — they are request data, not entry extensions —
/// so the whole host namespace is dropped and the receipt is the only thing written into it.
fn answer(
    mut entry: KnowledgeEntry,
    request_id: &str,
    digest: &str,
    receipt: Receipt,
    replayed: bool,
) -> SpokeResult<(KnowledgeEntry, bool)> {
    entry.extensions.remove(&host_key());
    let (state, outcomes) = match receipt {
        Receipt::Committed(outcomes) => ("committed", outcomes),
        Receipt::Incomplete(outcomes) => ("incomplete", outcomes),
        Receipt::InFlight => ("in_flight", Vec::new()),
        Receipt::Unknown => return gate::unsettled(),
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
    SpokeResult::Ok((entry, replayed))
}

fn not_authorized<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotAuthorized,
        "knowledge scope not authorized",
        None,
    )
}

/// The one acquisition the split owns, opened to a unit test.
///
/// A tenant armed here has its connection closed after activation has answered and before the
/// registration read acquires it, so a test observes this block's own refusal instead of the
/// activation read's. Keyed by tenant so parallel tests cannot consume each other's arm; production
/// builds carry nothing at all.
#[cfg(test)]
mod connection_fault {
    use mindcore_sqlite::ConnectionHandle;

    static ARMED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    pub(super) fn arm(tenant: &str) {
        ARMED
            .lock()
            .expect("the fault lock")
            .push(tenant.to_owned());
    }

    /// Closes the tenant's connection once, when that tenant is armed.
    pub(super) async fn close_armed(tenant: &str, connection: &ConnectionHandle) {
        let armed = {
            let mut armed = ARMED.lock().expect("the fault lock");
            match armed.iter().position(|armed| armed == tenant) {
                Some(position) => {
                    armed.remove(position);
                    true
                }
                None => false,
            }
        };
        if armed {
            let _ = connection.close().await;
        }
    }
}

/// A composition fault: this port's authority set and its document-store cache name two roots.
///
/// No wire member selects a tenant authority or a repository, so reaching this guard is a host
/// wiring mistake, not caller input: the refusal is `INTERNAL_ERROR` and names no path.
fn unpaired<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        "the write split was built over a document-store cache of another authority root",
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

#[cfg(test)]
mod tests {
    use super::*;

    const ENTRY: &str = "spec.policy";

    fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(value) => panic!("{context}: expected a refusal, got {value:?}"),
        }
    }

    fn reason(reject: &SpokeReject) -> Option<&str> {
        reject.details.as_ref()?.get("reason")?.as_str()
    }

    // QC1-04: the ref's shape and its `entry_id` comparison are the half that needs no tenant, and
    // `gated` calls it before `admitted` — which creates the tenant directory and opens its
    // authority. So a mismatched ref mutates nothing this face can control; what still mutates is
    // the serving face's own pre-read, above this port.
    #[test]
    fn a_mismatched_ref_is_refused_without_any_tenant_read() {
        let mut namespace = Map::new();
        namespace.insert(
            DOCUMENT_REF_MEMBER.to_string(),
            serde_json::json!({"collection": "mind_wren", "entry_id": "spec.other"}),
        );
        let reject = expect_reject(reference(&namespace, ENTRY), "a ref naming another entry");
        assert_eq!(reason(&reject), Some(DOCUMENT_REF_MISMATCH));

        // The same half answers the two admissible shapes, and neither touches a tenant.
        let _ = namespace.insert(
            DOCUMENT_REF_MEMBER.to_string(),
            serde_json::json!({"collection": "mind_wren", "entry_id": ENTRY}),
        );
        let matched = match reference(&namespace, ENTRY) {
            SpokeResult::Ok(referenced) => referenced,
            SpokeResult::Reject(reject) => panic!("a matching ref was refused: {reject:?}"),
        };
        assert_eq!(
            matched,
            Some(("mind_wren".to_string(), ENTRY.to_string())),
            "a matching ref names its collection and entry"
        );
        let absent = match reference(&Map::new(), ENTRY) {
            SpokeResult::Ok(referenced) => referenced,
            SpokeResult::Reject(reject) => panic!("an absent ref was refused: {reject:?}"),
        };
        assert!(absent.is_none(), "an absent ref names nothing");
    }

    // A ref whose collection is not the Mind's registered one is not authorized: grants are keyed
    // by the Mind's space, so this face holds none for another collection.
    #[test]
    fn a_ref_into_another_collection_is_not_authorized() {
        let reject = expect_reject(
            addressed(
                Some(("mind_other".to_string(), ENTRY.to_string())),
                "mind_wren",
                ENTRY,
            ),
            "a ref into a foreign collection",
        );
        assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
    }

    /// QC1-R2-01: the split authorizes and selects claims in its authority set, so the document
    /// stores it publishes into must be that same set's. Two independently opened roots both serve
    /// tenant `acme`, so a matching tenant name proves nothing: the pair is judged by identity, and
    /// a port built across two roots refuses every labelled write before it opens a tenant.
    ///
    /// The refusal is the assertion, but so is the state it leaves: no tenant directory is created,
    /// because the guard runs before `admitted` and a mismatched composition must not mutate either
    /// root for a write that can never settle.
    #[tokio::test]
    async fn a_port_over_two_roots_refuses_before_it_opens_a_tenant() {
        struct Unused;
        #[async_trait]
        impl ScopedKnowledgePort for Unused {
            async fn get_scoped_knowledge_entry(
                &self,
                _scope: &spoke_schemas::Scope,
                _entry_id: &str,
            ) -> SpokeResult<KnowledgeEntry> {
                not_authorized()
            }
            async fn put_scoped_knowledge_entry(
                &self,
                _scope: &spoke_schemas::Scope,
                _entry: KnowledgeEntry,
                _expected_base: Option<u64>,
            ) -> SpokeResult<KnowledgeEntry> {
                not_authorized()
            }
            async fn list_scoped_knowledge_entries(
                &self,
                _scope: &spoke_schemas::Scope,
            ) -> SpokeResult<Vec<KnowledgeEntry>> {
                not_authorized()
            }
        }
        #[async_trait]
        impl ScopedKnowledgePortInTx for Unused {
            async fn put_scoped_knowledge_entry_guarded(
                &self,
                _scope: &spoke_schemas::Scope,
                _entry: KnowledgeEntry,
                _expected_base: Option<u64>,
                _guard: &mut dyn ScopedPutGuard,
            ) -> SpokeResult<KnowledgeEntry> {
                not_authorized()
            }
        }

        let left = tempfile::TempDir::new().expect("the first root's parent");
        let right = tempfile::TempDir::new().expect("the second root's parent");
        let authorities = match TenantAuthorities::open(left.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("the first authority root: {reject:?}"),
        };
        let foreign = match TenantAuthorities::open(right.path().join("root")).await {
            SpokeResult::Ok(authorities) => Arc::new(authorities),
            SpokeResult::Reject(reject) => panic!("the second authority root: {reject:?}"),
        };
        // The cache is warmed over the second root: its tenant `acme` is a real store, so only the
        // pairing check stands between this port and a head written across the two roots.
        let repos = Arc::new(TenantRepos::new(Arc::clone(&foreign)));
        let split = SplitKnowledgePort::new(
            Arc::clone(&authorities),
            Arc::new(Unused),
            Arc::clone(&repos),
        );

        let mut scope: spoke_schemas::Scope =
            serde_json::from_value(serde_json::json!({"scope_id": "spc_wren"}))
                .expect("scope JSON matches the schema");
        mindcore_sqlite::bind_caller(&mut scope, "p_writer", "acme", "1733020800000000000-1");
        let mut namespace = Map::new();
        namespace.insert(
            REQUEST_ID_MEMBER.to_string(),
            Value::String("req-cross-root".to_string()),
        );
        let entry = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": ENTRY,
            "entry_type": DOCUMENT_TYPE,
            "canonical_name": "policy",
            "status": "confirmed",
            "body": {},
            "extensions": {},
        }))
        .expect("entry JSON matches the schema");

        let reject = expect_reject(
            split.gated(&scope, entry, None, &namespace).await,
            "a write split over two authority roots",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "a mismatched composition is this host's fault: {reject:?}"
        );
        assert!(
            !left.path().join("root/tenants/acme").exists()
                && !right.path().join("root/tenants/acme").exists(),
            "neither root was opened for a write that could never settle"
        );
    }

    const MIND: &str = "spc_wren";
    const WRITER: &str = "p_writer";
    const SESSION: &str = "1733020800000000000-1";

    /// One activated tenant with the production write split. `register_mind` decides whether the
    /// Mind's collection registration exists, which is the one authorization answer this block owns.
    struct Tenants {
        _dir: tempfile::TempDir,
        split: SplitKnowledgePort,
    }

    async fn tenants(name: &str, register_mind: bool) -> Tenants {
        let dir = tempfile::TempDir::new().expect("a temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(dir.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("the authority root: {reject:?}"),
            },
        );
        let db = match authorities.for_tenant(name).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => panic!("the tenant: {reject:?}"),
        };
        if register_mind {
            let mut lease = db.connection.acquire().await.expect("a connection");
            let mut tx = lease.transaction().await.expect("begin");
            if let SpokeResult::Reject(reject) = mindcore_sqlite::minds::create(
                &mut tx,
                &mindcore_sqlite::minds::CreateMind {
                    mind_id: Some(mindcore_base::ids::MindId::new(MIND)),
                    display_name: None,
                    owner: mindcore_base::boundary::CallerId::new(WRITER),
                },
            )
            .await
            {
                panic!("the Mind: {reject:?}");
            }
            tx.commit().await.expect("commit the Mind");
        }
        if let SpokeResult::Reject(reject) = activation::activate(&db.connection).await {
            panic!("the activation: {reject:?}");
        }
        let legacy: Arc<dyn ScopedKnowledgeBoundary> = Arc::new(
            mindcore_sqlite::RoutedKnowledgeStore::new(Arc::clone(&authorities)),
        );
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        Tenants {
            _dir: dir,
            split: SplitKnowledgePort::new(authorities, legacy, repos),
        }
    }

    fn bound(name: &str) -> Scope {
        let mut scope: Scope = serde_json::from_value(serde_json::json!({ "scope_id": MIND }))
            .expect("scope JSON matches the schema");
        mindcore_sqlite::bind_caller(&mut scope, WRITER, name, SESSION);
        scope
    }

    fn document(request_id: &str) -> KnowledgeEntry {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": ENTRY,
            "entry_type": DOCUMENT_TYPE,
            "canonical_name": "policy",
            "status": "confirmed",
            "body": {},
            "extensions": { "mindcore": { "request_id": request_id } },
        }))
        .expect("entry JSON matches the schema")
    }

    /// The storage text this block answers a connection it could not take, and the activation read
    /// does not: asserting it proves the refusal came from the registration block itself.
    const STORAGE: &str = "knowledge storage is unavailable";

    /// Activation has already answered, so only this block's own acquisition can refuse: a
    /// connection it cannot take is a storage refusal, never the authorization an absent
    /// registration is.
    #[tokio::test]
    async fn a_document_put_that_cannot_acquire_the_connection_is_a_storage_refusal() {
        let tenant = "acme_put_refusal";
        let fixture = tenants(tenant, true).await;
        super::connection_fault::arm(tenant);
        let reject = expect_reject(
            fixture
                .split
                .put_scoped_knowledge_entry(&bound(tenant), document("req-put"), None)
                .await,
            "a put whose connection is closed",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "a connection is storage, not authority: {reject:?}"
        );
        assert_eq!(reject.message, STORAGE);
    }

    /// The batch path takes the same decision point and owns its own acquisition: it answers the same
    /// storage refusal, not an authorization one.
    #[tokio::test]
    async fn a_document_batch_that_cannot_acquire_the_connection_is_a_storage_refusal() {
        let tenant = "acme_batch_refusal";
        let fixture = tenants(tenant, true).await;
        super::connection_fault::arm(tenant);
        let entry = document("req-batch");
        let targets = [DocumentTarget {
            entry: &entry,
            collection: None,
            expected_base: None,
            bytes: Some(b"---\ncanonical_path: docs/spec.policy\nsummary: Batch\n---\n\n# Batch\n"),
        }];
        let reject = expect_reject(
            fixture
                .split
                .publish_documents(&bound(tenant), "req-batch", "digest", &targets, None)
                .await,
            "a batch whose connection is closed",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "a connection is storage, not authority: {reject:?}"
        );
        assert_eq!(reject.message, STORAGE);
    }

    /// The distinction the refusal must preserve: a Mind this tenant never registered is the one
    /// authorization answer here.
    #[tokio::test]
    async fn an_absent_registration_is_not_authorized() {
        let tenant = "acme_unregistered";
        let fixture = tenants(tenant, false).await;
        let reject = expect_reject(
            fixture
                .split
                .put_scoped_knowledge_entry(&bound(tenant), document("req-absent"), None)
                .await,
            "a put for a Mind this tenant never registered",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::NotAuthorized,
            "an absent registration is the authorization answer: {reject:?}"
        );
    }
}
