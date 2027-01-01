//! `KnowledgeEntryPort` adapter: a fixed-collection local port and the registry-routed served
//! face, over the store's shared connection.

use async_trait::async_trait;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use sqlx::{Executor, QueryBuilder, Sqlite, SqliteConnection, Transaction};

use crate::connection::{ConnectionHandle, TransactionGuard};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::future::poll_fn;
use std::sync::Arc;

use mindcore_base::cognition::carrier_record_violation;
use mindcore_base::knowledge::{
    adoption_anchor_introduced, adoption_anchor_parts, adoption_anchor_reserved,
    fact_put_needs_anchor, source_anchor_required, AdoptionWritePort, KnowledgeScope,
};
use mindcore_base::tokenize::{is_cjk_ideograph, is_single_cjk_term, query_terms, tokenize};
use spoke_operations::{
    assert_adoption_anchor_preserved, decode_history_cursor, diff_json_values,
    encode_history_cursor, filter_knowledge_entries_by_scope, knowledge_entry_visible_to_viewpoint,
    spoke_reject, validate_cognition_module, validate_cognition_record, HistoryCursorBinding,
    HistoryPort, HistoryPruneResult, HistoryRevisionDiff, HistoryRevisionEntry,
    HistoryRevisionList, KnowledgeEntryPort, RetirementChainEntry, ScopedKnowledgePort,
    SpokeReject, SpokeRejectCode, SpokeResult, RETIREMENT_CHAIN_MAX_EDGES,
};
use spoke_schemas::data::revision_snapshot::{RevisionSnapshotSnapshot, Shared2};
use spoke_schemas::knowledge_entry::{
    KnowledgeEntryModulesKey, KnowledgeEntryModulesValue, SourceAnchor,
};
use spoke_schemas::{ExtensionKey, KnowledgeEntry, Principal, RevisionSnapshot, Scope};

use crate::cognition::{
    gap_is_dedicated_appends, insert_record, read_append_prior_shape, read_records,
    read_records_through,
};
use crate::store::{MindStore, SnapshotSeam};
use crate::tenants::{TenantAuthorities, TenantDb};

/// Hard bound on one list of a stored collection.
///
/// Every list decodes the collection's live rows before any disclosure predicate filters them,
/// so the collection is bounded at the query boundary instead of growing memory and work with its
/// live size. An over-bound collection refuses the list; it never truncates.
pub const SERVED_KNOWLEDGE_LIST_LIMIT: usize = 512;

/// The extensions namespace the host's admission callback binds the authenticated caller into.
///
/// The generated `ExtensionKey` pattern `^[a-z][a-z0-9_-]*$` admits this name, and its value is a
/// JSON object holding the three members below. No other namespace is served.
pub const CALLER_NAMESPACE: &str = "mindcore_caller";

/// The member of [`CALLER_NAMESPACE`] that carries the caller's principal id.
pub const CALLER_MEMBER: &str = "principal";

/// The member of [`CALLER_NAMESPACE`] that names the tenant whose authority database the caller's
/// operations run on.
pub const TENANT_MEMBER: &str = "tenant";

/// The member of [`CALLER_NAMESPACE`] that carries the host session the connection minted.
pub const SESSION_MEMBER: &str = "session";

/// The `Principal.extensions` namespace the host attaches the caller's tenant to, so the faces
/// that receive a `Principal` from Connect (history, adoption) select the same authority the
/// scope binding names.
pub const PRINCIPAL_NAMESPACE: &str = "mindcore";

/// The one product namespace a request scope may carry beside the caller binding: the read
/// carriers (`view_levels`, `span_handles`, `document_ref`) ride here.
///
/// It is the same namespace the write path carries its intent in on the entry extensions. The
/// namespace is admitted here as a *shape* only; the protocol adapter decodes the members and
/// refuses a layer or member it does not serve by name.
pub const CARRIER_NAMESPACE: &str = "mindcore";

/// The members the carrier namespace accepts. A closed set: a second product's selector beside
/// these has no home here.
const CARRIER_MEMBERS: [&str; 4] = [
    "document_ref",
    "outline_cursor",
    "span_handles",
    "view_levels",
];

fn caller_key() -> ExtensionKey {
    ExtensionKey::try_from(CALLER_NAMESPACE)
        .expect("the caller namespace matches the extension-key pattern")
}

/// Write the authenticated caller, its tenant and the connection's session into the scope's
/// [`CALLER_NAMESPACE`].
///
/// This is the admission side of the served knowledge face: the callback that resolved the peer
/// to a `Principal` and the selector to a Mind calls this on the `Scope` it returns, so the served
/// port can read the caller and select the tenant's authority back per operation. All three are
/// written together, so no reader ever sees a document write with a principal and no tenant. The
/// value is plain data and changes no visibility decision: SPOKE's knowledge predicate ignores
/// extensions.
pub fn bind_caller(scope: &mut Scope, principal_id: &str, tenant: &str, session: &str) {
    let mut namespace = Map::new();
    for (member, value) in [
        (CALLER_MEMBER, principal_id),
        (TENANT_MEMBER, tenant),
        (SESSION_MEMBER, session),
    ] {
        namespace.insert(member.to_string(), Value::String(value.to_string()));
    }
    let mut extensions = scope
        .extensions
        .take()
        .unwrap_or_else(|| HashMap::new().into());
    extensions.0.insert(caller_key(), namespace);
    scope.extensions = Some(extensions);
}

/// The caller the admission bound into `scope`, or `None` for a scope it never bound.
///
/// A present but empty id is no binding: an unbound scope and a blank one refuse alike.
pub fn bound_caller(scope: &Scope) -> Option<&str> {
    bound_member(scope, CALLER_MEMBER)
}

/// The tenant the admission bound into `scope`: the authority the operation must run on.
///
/// Absent, blank and unbound answer alike, and every caller refuses before it names a pool. The
/// value is never read from a caller-declared namespace: the shape rule below admits no other
/// namespace, and Connect's scope merge replaces a declared [`CALLER_NAMESPACE`] with the admitted
/// one.
pub fn bound_tenant(scope: &Scope) -> Option<&str> {
    bound_member(scope, TENANT_MEMBER)
}

/// One member of the bound caller namespace, read as a non-empty plain string.
fn principal_namespace_key() -> spoke_schemas::principal::ExtensionKey {
    spoke_schemas::principal::ExtensionKey::try_from(PRINCIPAL_NAMESPACE)
        .expect("the principal namespace matches the extension-key pattern")
}

fn bound_member<'a>(scope: &'a Scope, member: &str) -> Option<&'a str> {
    let namespace = scope.extensions.as_ref()?.0.get(&caller_key())?;
    match namespace.get(member)?.as_str()? {
        "" => None,
        value => Some(value),
    }
}

/// The tenant the host attached to `principal`, or `None` for a principal its mapping left bare.
///
/// The faces that receive a `Principal` from Connect rather than a bound scope (history, adoption)
/// select their authority from here. A principal with no tenant is `NOT_AUTHORIZED`: it names no
/// authority, and inventing one would run the caller's statements on another tenant's database.
pub fn principal_tenant(principal: &Principal) -> Option<&str> {
    let namespace = principal.extensions.get(&principal_namespace_key())?;
    match namespace.get(TENANT_MEMBER)?.as_str()? {
        "" => None,
        tenant => Some(tenant),
    }
}

/// Refuse a scope carrying a selection the knowledge face does not serve.
///
/// The host admission callback applies this to the scope it returns, before Connect merges it with
/// a list request: that merge keeps only the request's cognition selection, so a cognition
/// selection admitted but never validated would be dropped from the list scope while `get`/`put`
/// still see it. The routed store applies the same rule to every caller-declared scope.
///
/// Absent `extensions` is admitted; a present one must be the caller binding plus, optionally, the
/// one product namespace [`CARRIER_NAMESPACE`] with its closed member set. Every other namespace,
/// every extra member of [`CALLER_NAMESPACE`], a `principal` that is not a non-empty string, and
/// the cognition, timeline and fork selections are refused.
pub fn validate_admission_scope(scope: &Scope) -> SpokeResult<()> {
    if scope.cognition.is_some()
        || scope.timeline_event_ids.is_some()
        || scope.timeline_scale.is_some()
        || scope.fork_id.is_some()
        || !is_admitted_selection(scope)
    {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            "the knowledge face serves no cognition, timeline, fork or extension selection",
            None,
        );
    }
    SpokeResult::Ok(())
}

/// Whether `scope` carries the caller binding [`bind_caller`] writes and no selection beyond it and
/// the carrier namespace. Read as a shape rather than through [`bound_caller`] so an extra
/// namespace or member cannot ride along with a readable binding — a smuggled `mindcore_tenant`
/// beside the binding is refused here, before any statement.
fn is_admitted_selection(scope: &Scope) -> bool {
    let Some(extensions) = scope.extensions.as_ref() else {
        return true;
    };
    let mut bound = false;
    for (namespace, value) in &extensions.0 {
        if namespace == &caller_key() {
            if bound || !is_binding(value) {
                return false;
            }
            bound = true;
        } else if namespace == &carrier_key() {
            if !is_carrier(value) {
                return false;
            }
        } else {
            return false;
        }
    }
    bound
}

/// The caller binding: exactly the three members, each a non-empty plain string.
fn is_binding(namespace: &Map<String, Value>) -> bool {
    if namespace.len() != BINDING_MEMBERS.len() {
        return false;
    }
    BINDING_MEMBERS.iter().all(|member| {
        namespace
            .get(*member)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty())
    })
}

/// The carrier namespace: the closed member set, each member of the shape the protocol adapter
/// decodes. Values are checked only as far as the shape rules of the namespace go — a layer name,
/// a handle's fields and a document reference are the adapter's to refuse by name.
fn is_carrier(namespace: &Map<String, Value>) -> bool {
    namespace.iter().all(|(member, value)| {
        if !CARRIER_MEMBERS.contains(&member.as_str()) {
            return false;
        }
        match member.as_str() {
            "view_levels" => value
                .as_array()
                .is_some_and(|layers| layers.iter().all(Value::is_string)),
            "span_handles" => value
                .as_array()
                .is_some_and(|handles| handles.iter().all(Value::is_object)),
            "outline_cursor" => value.as_object().is_some_and(|cursor| {
                cursor.len() == 3
                    && cursor.get("after").and_then(Value::as_u64).is_some()
                    && cursor.get("version").and_then(Value::as_u64).is_some()
                    && cursor.get("document_ref").is_some_and(|reference| {
                        reference.as_object().is_some_and(|reference| {
                            reference.len() == 2
                                && reference
                                    .get("collection")
                                    .and_then(Value::as_str)
                                    .is_some_and(|value| !value.is_empty())
                                && reference
                                    .get("entry_id")
                                    .and_then(Value::as_str)
                                    .is_some_and(|value| !value.is_empty())
                        })
                    })
            }),
            "document_ref" => value.as_object().is_some_and(|reference| {
                reference.len() == 2
                    && reference
                        .get("collection")
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.is_empty())
                    && reference
                        .get("entry_id")
                        .and_then(Value::as_str)
                        .is_some_and(|value| !value.is_empty())
            }),
            _ => false,
        }
    })
}

fn carrier_key() -> ExtensionKey {
    ExtensionKey::try_from(CARRIER_NAMESPACE)
        .expect("the carrier namespace matches the extension-key pattern")
}

/// The members [`bind_caller`] writes and [`is_binding`] requires, all of them.
const BINDING_MEMBERS: [&str; 3] = [CALLER_MEMBER, TENANT_MEMBER, SESSION_MEMBER];

/// The id prefix the document claim inventory reserves (`tenant-authority.md` §3.3).
pub const DOCUMENT_PREFIX: &str = "spec.";

/// The document entry label: a document is not a row, so the row writer refuses it.
pub const DOCUMENT_ENTRY_TYPE: &str = "spec";

/// `details.reason` of a document put asked to run inside a caller's transaction.
pub const DOCUMENT_IN_TRANSACTION: &str = "DOCUMENT_IN_TRANSACTION";

/// The refusal a document put answers when a caller's transaction owns it: the write gate is the
/// only document writer and it cannot join somebody else's transaction.
pub fn document_in_transaction<T>(entry_id: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert(
        "reason".to_owned(),
        Value::String(DOCUMENT_IN_TRANSACTION.to_owned()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        format!(
            "document {entry_id} is written through the gate, not inside a caller's transaction"
        ),
        Some(details),
    )
}

/// `details.reason` of an unlabelled create under the reserved prefix on an activated tenant.
pub const DOCUMENT_NAMESPACE_RESERVED: &str = "DOCUMENT_NAMESPACE_RESERVED";

/// One stored entry together with the liveness markers its row carries: `superseded_by` names the
/// same-collection entry that replaced it, `revoked_at` marks a withdrawal without a successor, and
/// both stay absent while the entry is live.
#[derive(Debug)]
pub struct KnowledgeEntryLifecycle {
    pub entry: KnowledgeEntry,
    /// The same-collection successor when the row is retired, none while it is live.
    pub superseded_by: Option<String>,
    /// When the row was revoked, none while it is live. A revoked row has no successor.
    pub revoked_at: Option<String>,
}

/// What one explicit history prune did: the checkpoints it deleted for good and the earliest
/// revision the entry can still answer, or `{ deleted: 0, floor: None }` when it deleted nothing
/// and left the stored floor alone.
#[derive(Debug)]
pub struct PruneReport {
    pub deleted: u64,
    pub floor: Option<u64>,
}

/// A knowledge port bound to one collection.
///
/// The scope is fixed at construction and never changes: every statement filters on it, so the port
/// cannot read or write another collection's entries. `owner` and extension metadata travel inside
/// the payload and never select rows.
///
/// `put` persists the submitted payload unchanged except for the assigned `revision` (`1` on create,
/// stored + 1 on update) and, on update, the stored row's `created_at`, which the payload repeats so
/// payload and column agree; the SQL timestamp columns carry the store's own write bookkeeping.
/// Cognition records are the exception to "unchanged": they are stored as their own rows and the
/// payload keeps the module envelope without the inline array. A present `modules.cognition` is
/// gated here, so no caller can commit a module that the next derivation would reject.
pub struct ScopedKnowledgeStore {
    connection: ConnectionHandle,
    scope: KnowledgeScope,
    seam: Arc<SnapshotSeam>,
}

impl ScopedKnowledgeStore {
    pub fn new(connection: ConnectionHandle, scope: KnowledgeScope) -> Self {
        Self {
            connection,
            scope,
            seam: Arc::new(SnapshotSeam::default()),
        }
    }

    pub fn scope(&self) -> &KnowledgeScope {
        &self.scope
    }

    /// Every entry of this collection, ordered by `entry_id` ASC and bounded by
    /// [`SERVED_KNOWLEDGE_LIST_LIMIT`].
    ///
    /// The projection runs inside one read transaction: SQLite pins the snapshot at
    /// the first statement, so an append committed by another connection between the
    /// carrier payloads and the record rows is invisible to both — the listing is
    /// one whole committed state, never a carrier revision paired with records it
    /// never had.
    pub async fn list_entries(&self) -> SpokeResult<Vec<KnowledgeEntry>> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(error) => {
                return internal(format!("knowledge entries could not be listed: {error}"))
            }
        };
        let listed = match entries(&mut tx, &self.scope.collection, &self.seam).await {
            SpokeResult::Ok(listed) => listed,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(listed),
            Err(error) => internal(format!("knowledge entries could not be listed: {error}")),
        }
    }

    /// One entry as it stood at `revision`: the payload and cognition head the store held then,
    /// projected from the records that existed at that revision.
    ///
    /// Checkpoint selection and record hydration share one read transaction, so the replay is a
    /// whole committed state. Revision `0`, a revision the entry never held and a missing entry
    /// answer the same generic `KnowledgeEntryNotFound`; a revision below the entry's persisted
    /// floor answers `HistoryTruncated` with `details.floor_revision`. A
    /// superseded entry still replays from its own history.
    pub async fn get_entry_at_revision(
        &self,
        entry_id: &str,
        revision: u64,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(error) => {
                return internal(format!(
                    "knowledge entry revision could not be read: {error}"
                ))
            }
        };
        let entry =
            match read_entry_at_revision(&mut tx, &self.scope.collection, entry_id, revision).await
            {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(entry),
            Err(error) => internal(format!(
                "knowledge entry revision could not be read: {error}"
            )),
        }
    }

    /// Mark `entry_id` superseded by another live entry of this collection, at
    /// `expected_base_revision`, and return the source's new revision.
    ///
    /// One `BEGIN IMMEDIATE` reservation covers both reads and the single update: the source must
    /// be live at the expected revision, the target a different live entry of the same collection,
    /// so a cycle cannot close on write. The source keeps its head, payload fields and history —
    /// only its marker, revision, DTO revision and store `updated_at` advance, and the revision
    /// trigger saves the displaced preimage as part of that update.
    pub async fn supersede_entry(
        &self,
        entry_id: &str,
        expected_base_revision: u64,
        superseding_entry_id: &str,
    ) -> SpokeResult<u64> {
        if entry_id == superseding_entry_id {
            return invalid_input("a knowledge entry cannot be superseded by itself");
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => return internal(format!("knowledge supersede could not begin: {error}")),
        };
        let next = match supersede_entry_in(
            &mut transaction,
            &self.scope.collection,
            entry_id,
            expected_base_revision,
            superseding_entry_id,
        )
        .await
        {
            SpokeResult::Ok(next) => next,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = transaction.commit().await {
            return internal(format!("knowledge supersede could not commit: {error}"));
        }
        SpokeResult::Ok(next)
    }

    /// One carrier write on the create path: this store's own `write_entry`, never the Fact put
    /// seam. Mind create and the adoption destination write the same way, so an anchor-less
    /// carrier is created here by design.
    ///
    /// An adoption anchor is reserved to the adoption seam, so this public path refuses one and
    /// stores nothing; only the adoption seam's own inner write may mint it.
    pub async fn write_carrier_entry(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        self.write_carrier_entry_inner(entry, expected_base_revision, false)
            .await
    }

    /// The shared carrier write behind the public create path and the adoption destination.
    ///
    /// `allow_adoption_anchor` is the seam's only difference: the adoption copy is the one row
    /// allowed to carry an anchor no stored row has, and every other caller must go without.
    async fn write_carrier_entry_inner(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        allow_adoption_anchor: bool,
    ) -> SpokeResult<KnowledgeEntry> {
        if !allow_adoption_anchor && entry.adoption_anchor.is_some() {
            return adoption_anchor_reserved(&entry.entry_id);
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => return internal(format!("carrier write could not begin: {error}")),
        };
        let written = match write_entry(
            &mut transaction,
            &self.scope.collection,
            entry,
            expected_base_revision,
        )
        .await
        {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = transaction.commit().await {
            return internal(format!("carrier write could not commit: {error}"));
        }
        SpokeResult::Ok(written)
    }

    /// Withdraw this entry without naming a successor and return its new revision.
    ///
    /// One `BEGIN IMMEDIATE` reservation covers the carrier check, the row read and the single
    /// update. The revision advance moves the store-level `knowledge_rev` counter, so a watermark
    /// taken before the revocation cannot reproduce the entry afterwards; the row, its payload
    /// history and its `revoked_at` stay readable at their pinned versions.
    pub async fn revoke_entry(&self, entry_id: &str) -> SpokeResult<u64> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return internal(format!("knowledge revocation could not begin: {error}"))
            }
        };
        let next = match revoke_entry(&mut transaction, &self.scope.collection, entry_id).await {
            SpokeResult::Ok(next) => next,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = transaction.commit().await {
            return internal(format!("knowledge revocation could not commit: {error}"));
        }
        SpokeResult::Ok(next)
    }

    /// Delete this entry's checkpoints older than its `keep` newest and move the entry's floor to
    /// the earliest revision it can still answer: the revision just above the newest deleted
    /// checkpoint. That floor need not be a stored checkpoint — a dedicated append advances the
    /// revision without writing a preimage, so a revision between surviving checkpoints is still
    /// replayed from the next one.
    ///
    /// `keep` counts checkpoints, newest first; the live row is not one. The read, the delete and
    /// the floor update share one `BEGIN IMMEDIATE` reservation, so no write can append or capture
    /// history between the count and the cut. The deletion is permanent: the removed preimages are
    /// not archived and can never be replayed. Only `history_floor_revision` is written on the
    /// entry row, so the `BEFORE UPDATE OF revision` trigger saves no checkpoint of this update.
    /// A prune that removes nothing reports `deleted: 0, floor: None` and leaves the stored floor
    /// and every checkpoint alone.
    pub async fn prune_history(&self, entry_id: &str, keep: u64) -> SpokeResult<PruneReport> {
        if keep == 0 {
            return invalid_input("a history prune keeps at least one checkpoint");
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => return internal(format!("history prune could not begin: {error}")),
        };
        let report =
            match prune_entry_history(&mut transaction, &self.scope.collection, entry_id, keep)
                .await
            {
                SpokeResult::Ok(report) => report,
                SpokeResult::Reject(reject) => {
                    let _ = transaction.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
        if let Err(error) = transaction.commit().await {
            return internal(format!("history prune could not commit: {error}"));
        }
        SpokeResult::Ok(report)
    }

    /// One entry of this collection whether or not it is superseded: the payload (with its
    /// cognition records projected) and the marker the row carries.
    ///
    /// [`KnowledgeEntryPort::get_knowledge_entry`] serves live rows only; this is the explicit
    /// local request that still returns a superseded entry, and it never follows the marker.
    pub async fn get_entry_including_superseded(
        &self,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntryLifecycle> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(error) => return internal(format!("knowledge entry could not be read: {error}")),
        };
        let mut lifecycle = match read_lifecycle(&mut tx, &self.scope.collection, entry_id).await {
            SpokeResult::Ok(lifecycle) => lifecycle,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let SpokeResult::Reject(reject) = hydrate_cognition_records(
            &mut tx,
            &self.scope.collection,
            std::slice::from_mut(&mut lifecycle.entry),
            &self.seam,
        )
        .await
        {
            let _ = tx.rollback().await;
            return SpokeResult::Reject(reject);
        }
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(lifecycle),
            Err(error) => internal(format!("knowledge entry could not be read: {error}")),
        }
    }

    /// The live entry an adoption anchor resolves to: the anchor's source entry id, then each
    /// same-collection marker until the first live entry.
    ///
    /// One read transaction pins the whole chain to one snapshot. Every hop passes the
    /// viewpoint-free disclosure predicate before its successor is read, so a missing or hidden
    /// hop answers with the one absence keyed to the id the anchor names, never a partial chain.
    /// Ids are tracked, so a cycle in stored markers is a storage failure instead.
    pub async fn resolve_adoption_anchor(&self, adopted: &KnowledgeEntry) -> SpokeResult<String> {
        let Some((_, source_id, _)) = adoption_anchor_parts(adopted) else {
            return invalid_input(format!(
                "knowledge entry {} carries no adoption anchor",
                adopted.entry_id
            ));
        };
        let source_id = source_id.to_string();
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(error) => {
                return internal(format!(
                    "adoption anchor {source_id} could not be resolved: {error}"
                ))
            }
        };
        let mut current = source_id.clone();
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(current.clone()) {
                let _ = tx.rollback().await;
                return internal(format!(
                    "adoption anchor {source_id} resolves through a cycle at knowledge entry \
                     {current}"
                ));
            }
            let lifecycle = match read_lifecycle(&mut tx, &self.scope.collection, &current).await {
                SpokeResult::Ok(lifecycle) => lifecycle,
                SpokeResult::Reject(reject)
                    if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                {
                    let _ = tx.rollback().await;
                    return entry_not_found(&self.scope.collection, &source_id);
                }
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
            if !knowledge_entry_visible_to_viewpoint(&lifecycle.entry, None)
                || lifecycle.revoked_at.is_some()
            {
                let _ = tx.rollback().await;
                return entry_not_found(&self.scope.collection, &source_id);
            }
            match lifecycle.superseded_by {
                None => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Ok(current);
                }
                Some(successor) => current = successor,
            }
        }
    }
}

/// Every entry of `collection`, ordered by `entry_id` ASC, read through the
/// caller's transaction so a workflow reads one whole snapshot at one point.
///
/// Bounded by [`SERVED_KNOWLEDGE_LIST_LIMIT`] like the served list: the remote
/// workflow's knowledge slot must not read and decode a collection of any size.
pub async fn list_entries_in(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
) -> SpokeResult<Vec<KnowledgeEntry>> {
    entries(&mut *tx, collection, &SnapshotSeam::default()).await
}

/// The live non-spec row predicate shared by the bounded list and the internal keyset page.
///
/// A document's metadata row is the reserved `spec` entry type: it is the disclosure record
/// review admission reads, not a knowledge row, so it never lists nor consumes a bound.
const LIVE_NON_SPEC_PREDICATE: &str = "superseded_by IS NULL AND revoked_at IS NULL \
     AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec'";

/// The live rows of `collection`, ordered by `entry_id` ASC, bounded at the query
/// boundary: at most [`SERVED_KNOWLEDGE_LIST_LIMIT`] live rows are decoded, and an
/// over-bound live set refuses the list instead of growing memory and work with its
/// size. The live predicate rides in the one payload statement, so hiding a retired
/// row costs a predicate and no additional statement — the bound counts live rows,
/// so retirement frees budget rather than consuming it.
///
/// The record rows of every carrying live entry are one page-shaped statement, not
/// one statement per entry: the page's holders travel as a `json_each` list.
async fn entries(
    connection: &mut SqliteConnection,
    collection: &str,
    seam: &SnapshotSeam,
) -> SpokeResult<Vec<KnowledgeEntry>> {
    let limit = SERVED_KNOWLEDGE_LIST_LIMIT as i64;
    let rows: Result<Vec<String>, sqlx::Error> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT payload FROM knowledge_entries \
         WHERE collection = ? AND {LIVE_NON_SPEC_PREDICATE} \
         ORDER BY entry_id ASC LIMIT ?"
    )))
    .bind(collection)
    .bind(limit + 1)
    .fetch_all(&mut *connection)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return internal(format!("knowledge entries could not be listed: {error}")),
    };
    if rows.len() as i64 > limit {
        return over_bound();
    }
    let mut stored = Vec::with_capacity(rows.len());
    for payload in &rows {
        match decode(payload) {
            SpokeResult::Ok(entry) => stored.push(entry),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    if let SpokeResult::Reject(reject) =
        hydrate_cognition_records(connection, collection, &mut stored, seam).await
    {
        return SpokeResult::Reject(reject);
    }
    SpokeResult::Ok(stored)
}

/// One page of the internal keyset enumeration of a collection's live non-spec entries.
pub struct InternalKnowledgePage {
    pub entries: Vec<KnowledgeEntry>,
    pub next_cursor: Option<String>,
}

/// One keyset page of the live non-spec entries of `collection`, ordered by `entry_id` ASC,
/// for internal whole-collection enumeration past [`SERVED_KNOWLEDGE_LIST_LIMIT`].
///
/// `after_entry_id` is the exclusive lower bound in `entry_id` order; `next_cursor` names the
/// last returned entry when more rows remain, and `None` on the final page. `limit` is
/// `1..=SERVED_KNOWLEDGE_LIST_LIMIT`.
pub async fn list_entries_page_internal(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    after_entry_id: Option<&str>,
    limit: usize,
) -> SpokeResult<InternalKnowledgePage> {
    if limit == 0 || limit > SERVED_KNOWLEDGE_LIST_LIMIT {
        return invalid_input(format!(
            "a page limit is 1 to {SERVED_KNOWLEDGE_LIST_LIMIT} rows"
        ));
    }
    let fetch = limit as i64 + 1;
    let rows: Result<Vec<String>, sqlx::Error> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT payload FROM knowledge_entries \
         WHERE collection = ?1 AND {LIVE_NON_SPEC_PREDICATE} \
           AND (?2 IS NULL OR entry_id > ?2) \
         ORDER BY entry_id ASC LIMIT ?3"
    )))
    .bind(collection)
    .bind(after_entry_id)
    .bind(fetch)
    .fetch_all(&mut **tx)
    .await;
    let mut rows = match rows {
        Ok(rows) => rows,
        Err(error) => return internal(format!("knowledge entries could not be listed: {error}")),
    };
    let has_more = rows.len() as i64 > limit as i64;
    if has_more {
        rows.truncate(limit);
    }
    let mut stored = Vec::with_capacity(rows.len());
    for payload in &rows {
        match decode(payload) {
            SpokeResult::Ok(entry) => stored.push(entry),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    let next_cursor = if has_more {
        stored.last().map(|entry| entry.entry_id.clone())
    } else {
        None
    };
    if let SpokeResult::Reject(reject) =
        hydrate_cognition_records(tx, collection, &mut stored, &SnapshotSeam::default()).await
    {
        return SpokeResult::Reject(reject);
    }
    SpokeResult::Ok(InternalKnowledgePage {
        entries: stored,
        next_cursor,
    })
}

impl MindStore {
    /// A port for `scope`, sharing this store's single connection and its read-projection seam.
    pub fn knowledge(&self, scope: KnowledgeScope) -> ScopedKnowledgeStore {
        ScopedKnowledgeStore {
            connection: self.connection(),
            scope,
            seam: Arc::clone(&self.seam),
        }
    }
}

/// The routed **storage** adapter behind the served knowledge face, over per-tenant authority
/// databases.
///
/// **Storage only — not a Connect face.** The type resolves routes, reads and writes entries, and
/// evaluates SPOKE's disclosure predicate; it does **not** evaluate grants. `ScopedKnowledgePort`
/// carries no principal, so this adapter cannot tell whose grant an operation should be
/// authorized on, and a host that installs it as a face answers every caller the route admits,
/// whatever that caller may do. The caller-authorizing face is
/// `MindKnowledgePort` (in `mindcore-runtime`), which wraps this adapter and reads the admission
/// binding (`bound_caller`) back out of the scope; the runtime composes that wrapper.
///
/// The same holds for the `HistoryPort` methods this type implements: replay and prune receive
/// the caller's `Principal` from Connect but do not evaluate it, so a history face composed over
/// this adapter directly would serve any peer the route admits.
///
/// **Every op selects before it reads.** No op holds a pool: it holds the tenant cache, and the
/// binding's tenant names the authority whose pool the op then runs on. The scope's shape is
/// validated and its tenant read before a pool is even named, so no statement of any face — route,
/// grant, claim, receipt, projection or history — can run before selection. A scope that names no
/// tenant, and a tenant the cache cannot open, never reach an entry statement.
///
/// What it does do, per call: the admitted `Scope`'s `scope_id` names a Mind, and that Mind's
/// registered collection is the one the op reads and writes. A `scope_id` with no registry row is
/// `NotAuthorized` before any entry statement — no peer, payload or fallback names a collection —
/// and the route and the op's own statements share one transaction, so a route resolved on a
/// stale snapshot cannot serve another Mind's entries.
///
/// Every op applies the admitted refinements and SPOKE's disclosure predicate, so an entry hidden
/// from the peer answers like a missing one. `put` judges the submitted entry, and the existing row
/// in the same `BEGIN IMMEDIATE` transaction, before the common store can reveal a revision; a
/// hidden existing row is `NotAuthorized` and never overwritten.
pub struct RoutedKnowledgeStore {
    authorities: Arc<TenantAuthorities>,
}

impl RoutedKnowledgeStore {
    /// The adapter over a tenant cache: every op selects its tenant's pool from the bound scope.
    pub fn new(authorities: Arc<TenantAuthorities>) -> Self {
        Self { authorities }
    }

    /// The authority the binding selected, on the tenant's own pool.
    ///
    /// This is the one place a served op names a pool, and every op calls it first: a scope whose
    /// shape this face does not serve, a scope with no bound tenant, and a tenant that cannot be
    /// opened all refuse here, before the caller's first statement.
    async fn selected(&self, scope: &Scope) -> SpokeResult<Arc<TenantDb>> {
        if let SpokeResult::Reject(reject) = validate_admission_scope(scope) {
            return SpokeResult::Reject(reject);
        }
        let Some(tenant) = bound_tenant(scope) else {
            return not_authorized();
        };
        self.selected_tenant(tenant).await
    }

    /// The authority `tenant` names, opened on its own pool.
    ///
    /// The history face's scope carries no binding — Connect compares a request scope with the
    /// admitted one byte for byte — so those ops name their tenant from the `Principal` the
    /// caller's admission attached it to, and this is the same selection either way.
    async fn selected_tenant(&self, tenant: &str) -> SpokeResult<Arc<TenantDb>> {
        match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => SpokeResult::Ok(db),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// The admission every op starts with, on the transaction the op's statement runs on: the
    /// tenant's authority (already selected), a selection this face does not serve is refused, and
    /// a Mind the registry does not name is the same target-free refusal an unknown one gives.
    async fn admit(&self, tx: &mut Transaction<'_, Sqlite>, scope: &Scope) -> SpokeResult<String> {
        match crate::minds::registered_collection(&mut **tx, &scope.scope_id).await {
            SpokeResult::Ok(Some(collection)) => SpokeResult::Ok(collection),
            SpokeResult::Ok(None) => not_authorized(),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// One served read: the registered route, the caller's admission, and the disclosure
    /// predicate all apply before the entry leaves the store. The route is read on the read's own
    /// snapshot, so the collection statement and the entry statement cannot disagree.
    async fn served_get(&self, scope: &Scope, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        let selected = match self.selected(scope).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let collection = match self.admit(&mut tx, scope).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let entry = match read_entry(&mut tx, &collection, entry_id).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                let _ = tx.rollback().await;
                return not_found(entry_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match visible(&entry, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                let _ = tx.rollback().await;
                return not_found(entry_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(entry),
            Err(_) => storage_unavailable(),
        }
    }

    /// One served write, with the caller's guard inside its transaction: the registered route is
    /// resolved inside the write, and the submitted entry and the existing row are judged before the
    /// store can reveal a revision. The guard's `before` runs before the row is written and its
    /// `after` before the commit; a refusal from either rolls the whole write back. This is the one
    /// scoped-put body: the ordinary put is it with [`NoGuard`].
    async fn served_put_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        let selected = match self.selected(scope).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let mut entry = entry;
        if let SpokeResult::Reject(reject) = guard.before(&mut transaction, &mut entry).await {
            let _ = transaction.rollback().await;
            return SpokeResult::Reject(reject);
        }
        let stored = match write_served_entry(
            &mut transaction,
            scope,
            entry,
            expected_base_revision,
        )
        .await
        {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let SpokeResult::Reject(reject) = guard.after(&mut transaction, &stored).await {
            let _ = transaction.rollback().await;
            return SpokeResult::Reject(reject);
        }
        if transaction.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(stored)
    }

    /// The served list: the registered collection's live rows, bounded by
    /// [`SERVED_KNOWLEDGE_LIST_LIMIT`] — an over-bound live set refuses the list instead of growing
    /// memory and work with its size — filtered by the caller's disclosure predicate. The
    /// projection and the route run inside one read transaction, so the carrier payloads and the
    /// record rows project from one whole committed state.
    async fn served_list(&self, scope: &Scope) -> SpokeResult<Vec<KnowledgeEntry>> {
        let selected = match self.selected(scope).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let collection = match self.admit(&mut tx, scope).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let entries = match entries(&mut tx, &collection, &SnapshotSeam::default()).await {
            SpokeResult::Ok(entries) => entries,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let visible = match filter_knowledge_entries_by_scope(&entries, scope) {
            SpokeResult::Ok(visible) => visible.into_iter().cloned().collect::<Vec<_>>(),
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(visible),
            Err(_) => storage_unavailable(),
        }
    }

    /// One served revocation: the registered route is resolved inside the write transaction, then
    /// the collection is admitted and the Fact withdrawn. A document id owns no row here, so it
    /// answers the store's not-found.
    async fn served_revoke(&self, scope: &Scope, entry_id: &str) -> SpokeResult<u64> {
        let selected = match self.selected(scope).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let collection = match self.admit(&mut transaction, scope).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        // The same concealment as `served_put`: a missing, retired or revoked id and an entry the
        // caller's admitted selection hides answer one `NOT_AUTHORIZED`, so a narrow scope can
        // neither withdraw nor probe an out-of-scope entry by guessing its id.
        let stored = match read_stored_row(&mut transaction, &collection, entry_id, false).await {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                let _ = transaction.rollback().await;
                return not_authorized();
            }
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if stored.superseded_by.is_some() || stored.revoked_at.is_some() {
            let _ = transaction.rollback().await;
            return not_authorized();
        }
        let stored_entry = match decode(&stored.payload) {
            SpokeResult::Ok(stored_entry) => stored_entry,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match visible(&stored_entry, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                let _ = transaction.rollback().await;
                return not_authorized();
            }
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let next = match revoke_entry(&mut transaction, &collection, entry_id).await {
            SpokeResult::Ok(next) => next,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if transaction.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(next)
    }
}

/// Every op reports a failed statement as [`storage_unavailable`]: the store's shared helpers
/// build their message for the local port, and it names local tables and columns.
#[async_trait]
impl ScopedKnowledgePort for RoutedKnowledgeStore {
    async fn get_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeEntry> {
        served(self.served_get(scope, entry_id).await)
    }

    async fn put_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        // The same fixed refusal as this adapter's get and list: a direct routed caller must not
        // receive the local store's table and column names from a failed statement.
        served(
            self.put_scoped_knowledge_entry_guarded(
                scope,
                entry,
                expected_base_revision,
                &mut NoGuard,
            )
            .await,
        )
    }

    async fn list_scoped_knowledge_entries(
        &self,
        scope: &Scope,
    ) -> SpokeResult<Vec<KnowledgeEntry>> {
        served(self.served_list(scope).await)
    }
}

/// The revocation seam beside the three-method `ScopedKnowledgePort`: SPOKE's scoped port keeps
/// exactly three methods, so the served face reaches withdrawal through this one.
#[async_trait]
impl mindcore_base::knowledge::KnowledgeRevocation for RoutedKnowledgeStore {
    async fn revoke_scoped_knowledge_entry(
        &self,
        scope: &Scope,
        entry_id: &str,
    ) -> SpokeResult<u64> {
        served(self.served_revoke(scope, entry_id).await)
    }
}

/// The served history ops: the knowledge face's route, admission, disclosure and write
/// permission, over the entry's own revision history.
///
/// The replayed entry is projected onto the released [`RevisionSnapshot`]: `entity_kind` is
/// `knowledge_entry`, `schema_version` is `1`, `extensions` is empty and the entry travels as
/// entity data. A failed projection is internal, never `Ok`.
#[async_trait]
impl HistoryPort for RoutedKnowledgeStore {
    async fn get_history_snapshot(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        revision: u64,
    ) -> SpokeResult<RevisionSnapshot> {
        let Some(tenant) = principal_tenant(principal) else {
            return not_authorized();
        };
        served(
            self.served_history_get(tenant, scope, entity_kind, entity_id, revision)
                .await,
        )
    }

    async fn prune_history(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        keep: u64,
    ) -> SpokeResult<HistoryPruneResult> {
        let Some(tenant) = principal_tenant(principal) else {
            return not_authorized();
        };
        served(
            self.served_history_prune(tenant, scope, entity_kind, entity_id, keep)
                .await,
        )
    }

    async fn list_history_revisions(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        limit: u64,
        cursor: Option<&str>,
    ) -> SpokeResult<HistoryRevisionList> {
        let Some(tenant) = principal_tenant(principal) else {
            return not_authorized();
        };
        served(
            self.served_history_list(tenant, scope, entity_kind, entity_id, limit, cursor)
                .await,
        )
    }

    async fn diff_history_revisions(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        from_revision: u64,
        to_revision: u64,
    ) -> SpokeResult<HistoryRevisionDiff> {
        let Some(tenant) = principal_tenant(principal) else {
            return not_authorized();
        };
        served(
            self.served_history_diff(
                tenant,
                scope,
                entity_kind,
                entity_id,
                from_revision,
                to_revision,
            )
            .await,
        )
    }
}

impl RoutedKnowledgeStore {
    /// One served history read: a missing, retired or hidden row answers `NOT_FOUND` like the
    /// knowledge face's get, and the replay keeps its own `HistoryTruncated` refusal. The route is
    /// resolved on the read's own snapshot.
    async fn served_history_get(
        &self,
        tenant: &str,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        revision: u64,
    ) -> SpokeResult<RevisionSnapshot> {
        let selected = match self.selected_tenant(tenant).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let collection = match self.admit_history(&mut tx, scope, entity_kind).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let stored = match read_stored_row(&mut tx, &collection, entity_id, false).await {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                let _ = tx.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if stored.superseded_by.is_some() || stored.revoked_at.is_some() {
            let _ = tx.rollback().await;
            return history_not_found(entity_id);
        }
        let entry = match decode(&stored.payload) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match visible(&entry, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                let _ = tx.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let entity = match read_entity_at_revision(&mut tx, &collection, entity_id, revision).await
        {
            SpokeResult::Ok(entity) => entity,
            SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::HistoryTruncated => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                let _ = tx.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let entry = match decode_entity(&entity) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match visible(&entry, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                let _ = tx.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let snapshot = match history_snapshot(entity, entity_id, revision) {
            SpokeResult::Ok(snapshot) => snapshot,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(snapshot),
            Err(_) => storage_unavailable(),
        }
    }

    /// One served prune: a missing, a retired and a peer-hidden row are the one absence, so the
    /// answer never tells a peer admitted to the collection which of the three it asked for. The
    /// route, the row read and the cut share one `BEGIN IMMEDIATE`.
    async fn served_history_prune(
        &self,
        tenant: &str,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        keep: u64,
    ) -> SpokeResult<HistoryPruneResult> {
        let selected = match self.selected_tenant(tenant).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let collection = match self
            .admit_history(&mut transaction, scope, entity_kind)
            .await
        {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if keep == 0 {
            let _ = transaction.rollback().await;
            return invalid_input("a history prune keeps at least one checkpoint");
        }
        let stored = match read_stored_row(&mut transaction, &collection, entity_id, false).await {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                let _ = transaction.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if stored.superseded_by.is_some() || stored.revoked_at.is_some() {
            let _ = transaction.rollback().await;
            return history_not_found(entity_id);
        }
        let entry = match decode(&stored.payload) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        match visible(&entry, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                let _ = transaction.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let report = match prune_entry_history(&mut transaction, &collection, entity_id, keep).await
        {
            SpokeResult::Ok(report) => report,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                let _ = transaction.rollback().await;
                return history_not_found(entity_id);
            }
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if transaction.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(HistoryPruneResult {
            deleted: report.deleted,
            floor_revision: report.floor,
        })
    }

    /// One served list: the same admission and disclosure rules as a replay, over the revisions
    /// the entry still answers — its persisted floor through the live revision. A revision is
    /// listed only while the checkpoint that supplies it passes the same disclosure predicate a
    /// replay applies, so a hidden historical revision is skipped and a later visible one is
    /// still listed. Each listed revision carries the stored entity's own `created_at`, and a
    /// page that fills before the live revision names the cursor that continues it from its last
    /// listed revision. Continuation resumes at the later of the cursor's next revision and the
    /// floor read for this call, so a prune between pages is never listed across.
    async fn served_history_list(
        &self,
        tenant: &str,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        limit: u64,
        cursor: Option<&str>,
    ) -> SpokeResult<HistoryRevisionList> {
        let selected = match self.selected_tenant(tenant).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let (collection, stored) = match self
            .admit_history_row(&mut tx, scope, entity_kind, entity_id)
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let floor: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
            "SELECT history_floor_revision FROM knowledge_entries \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(&collection)
        .bind(entity_id)
        .fetch_optional(&mut **tx)
        .await;
        let floor = match floor {
            Ok(Some(floor)) => floor,
            Ok(None) => {
                let _ = tx.rollback().await;
                return history_not_found(entity_id);
            }
            Err(error) => {
                let _ = tx.rollback().await;
                return internal(format!(
                    "knowledge history floor could not be read: {error}"
                ));
            }
        };
        let (Ok(floor), Ok(live)) = (u64::try_from(floor), u64::try_from(stored.revision)) else {
            let _ = tx.rollback().await;
            return internal("knowledge entry revision is not a positive integer");
        };
        let binding = HistoryCursorBinding {
            scope: scope.clone(),
            entity_kind: entity_kind.to_string(),
            entity_id: entity_id.to_string(),
            limit,
        };
        let start = match cursor {
            Some(cursor) => match decode_history_cursor(cursor, &binding) {
                SpokeResult::Ok(after) => after.saturating_add(1).max(floor),
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            },
            None => floor,
        };
        let live_created_at = match payload_created_at(&stored.payload) {
            SpokeResult::Ok(stamp) => stamp,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        // The page steps one revision at a time and each step is covered by the first saved
        // checkpoint at or above it. A checkpoint the disclosure predicate hides conceals the
        // revisions it covers, so the scan continues until the page fills or passes the live
        // revision. Checkpoints arrive in page-sized batches, keyed by revision, and a batch's
        // payload is decoded only when its coverage reaches the scan.
        let mut revisions = Vec::new();
        let mut revision = start;
        let mut fetched_through = i64::try_from(start).unwrap_or(i64::MAX);
        let mut exhausted = false;
        let mut covering: VecDeque<CheckpointCoverage> = VecDeque::new();
        while revision <= live && (revisions.len() as u64) < limit {
            while covering
                .front()
                .is_some_and(|(at, _, _)| (*at as u64) < revision)
            {
                covering.pop_front();
            }
            if covering.is_empty() && !exhausted {
                let batch: Result<Vec<(i64, String)>, sqlx::Error> = sqlx::query_as(
                    "SELECT revision, payload FROM knowledge_entry_revisions \
                     WHERE collection = ? AND entry_id = ? AND revision >= ? \
                     ORDER BY revision ASC LIMIT ?",
                )
                .bind(&collection)
                .bind(entity_id)
                .bind(fetched_through)
                .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                .fetch_all(&mut **tx)
                .await;
                let batch = match batch {
                    Ok(batch) => batch,
                    Err(error) => {
                        let _ = tx.rollback().await;
                        return internal(format!(
                            "knowledge history checkpoints could not be read: {error}"
                        ));
                    }
                };
                exhausted = (batch.len() as u64) < limit;
                if let Some((last, _)) = batch.last() {
                    fetched_through = last.saturating_add(1);
                }
                for (at, payload) in batch {
                    covering.push_back((at, payload, None));
                }
                continue;
            }
            let Some((_, payload, metadata)) = covering.front_mut() else {
                // No saved checkpoint at or above this revision: the live row covers it, and
                // admission already kept that row visible to this caller.
                revisions.push(HistoryRevisionEntry {
                    revision,
                    created_at: live_created_at.clone(),
                });
                revision += 1;
                continue;
            };
            if metadata.is_none() {
                let decoded = match checkpoint_metadata(payload, scope) {
                    SpokeResult::Ok(decoded) => decoded,
                    SpokeResult::Reject(reject) => {
                        let _ = tx.rollback().await;
                        return SpokeResult::Reject(reject);
                    }
                };
                *metadata = Some(decoded);
            }
            let (created_at, shown) = metadata
                .as_ref()
                .expect("the covering checkpoint was just decoded");
            if *shown {
                revisions.push(HistoryRevisionEntry {
                    revision,
                    created_at: created_at.clone(),
                });
            }
            revision += 1;
        }
        let next_cursor = match revisions.last() {
            Some(last) if (revisions.len() as u64) == limit && revision <= live => {
                match encode_history_cursor(&binding, last.revision) {
                    SpokeResult::Ok(cursor) => Some(cursor),
                    SpokeResult::Reject(reject) => {
                        let _ = tx.rollback().await;
                        return SpokeResult::Reject(reject);
                    }
                }
            }
            _ => None,
        };
        if tx.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(HistoryRevisionList {
            revisions,
            floor_revision: floor,
            next_cursor,
        })
    }

    /// One served diff between two retained revisions of the entry: both endpoints pass the
    /// admission, the disclosure record and their own replay rules before either is compared, so
    /// a hidden or missing side is never disclosed beside a visible one. The endpoints are the
    /// raw replayed entities, the same JSON `served_history_get` serves, so the patch closes on
    /// the served snapshots; each is decoded only for the disclosure predicate. Equal endpoints
    /// take one replay and answer an empty patch; the generator admits only `add`, `remove` and
    /// `replace`.
    async fn served_history_diff(
        &self,
        tenant: &str,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        from_revision: u64,
        to_revision: u64,
    ) -> SpokeResult<HistoryRevisionDiff> {
        let selected = match self.selected_tenant(tenant).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let (collection, _stored) = match self
            .admit_history_row(&mut tx, scope, entity_kind, entity_id)
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if from_revision > to_revision {
            let _ = tx.rollback().await;
            return invalid_input("a history diff names from_revision <= to_revision");
        }
        let mut endpoints = Vec::with_capacity(2);
        // Equal endpoints need one replay: the patch from a value to itself is empty.
        let requested: &[u64] = if from_revision == to_revision {
            &[from_revision]
        } else {
            &[from_revision, to_revision]
        };
        for &revision in requested {
            let entity = match read_entity_at_revision(&mut tx, &collection, entity_id, revision)
                .await
            {
                SpokeResult::Ok(entity) => entity,
                SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::HistoryTruncated => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
                SpokeResult::Reject(reject)
                    if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
                {
                    let _ = tx.rollback().await;
                    return history_not_found(entity_id);
                }
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
            let entry = match decode_entity(&entity) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
            match visible(&entry, scope) {
                SpokeResult::Ok(true) => {}
                SpokeResult::Ok(false) => {
                    let _ = tx.rollback().await;
                    return history_not_found(entity_id);
                }
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            }
            endpoints.push(entity);
        }
        let operations = if endpoints.len() == 2 {
            diff_json_values(&endpoints[0], &endpoints[1])
        } else {
            Vec::new()
        };
        if tx.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(HistoryRevisionDiff {
            from_revision,
            to_revision,
            operations,
        })
    }

    /// The list and diff prelude: the knowledge face's admission and registered route, then the
    /// live row, its retirement markers and its disclosure record. A missing, retired or hidden
    /// row is the one absence, so neither op tells a peer which of the three it asked for.
    async fn admit_history_row(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
    ) -> SpokeResult<(String, StoredRow)> {
        let collection = match self.admit_history(tx, scope, entity_kind).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let stored = match read_stored_row(tx, &collection, entity_id, false).await {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                return history_not_found(entity_id)
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if stored.superseded_by.is_some() || stored.revoked_at.is_some() {
            return history_not_found(entity_id);
        }
        let entry = match decode(&stored.payload) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match visible(&entry, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => return history_not_found(entity_id),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        SpokeResult::Ok((collection, stored))
    }

    /// Both history ops start here: the knowledge face's admission and registered route on the
    /// caller's transaction, then the kind this store serves.
    async fn admit_history(
        &self,
        tx: &mut Transaction<'_, Sqlite>,
        scope: &Scope,
        entity_kind: &str,
    ) -> SpokeResult<String> {
        let collection = match self.admit(tx, scope).await {
            SpokeResult::Ok(collection) => collection,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if entity_kind != KNOWLEDGE_ENTRY_KIND {
            let mut details = Map::new();
            details.insert(
                "entity_kind".to_string(),
                Value::String(entity_kind.to_string()),
            );
            return spoke_reject(
                SpokeRejectCode::HistoryEntityUnsupported,
                format!("this store serves no {entity_kind} revision history"),
                Some(details),
            );
        }
        SpokeResult::Ok(collection)
    }
}

/// The one entity kind this store keeps revision history for.
const KNOWLEDGE_ENTRY_KIND: &str = "knowledge_entry";

/// The stored entity's own `created_at` at one revision, copied verbatim from the payload that
/// carries it; absent when the payload has none.
fn payload_created_at(payload: &str) -> SpokeResult<Option<String>> {
    let stored: Value = match serde_json::from_str(payload) {
        Ok(stored) => stored,
        Err(error) => {
            return internal(format!(
                "knowledge entry history payload could not be read: {error}"
            ))
        }
    };
    SpokeResult::Ok(entity_created_at(&stored))
}

/// The stored entity's own `created_at`, copied verbatim from the payload that carries it.
fn entity_created_at(stored: &Value) -> Option<String> {
    stored
        .get("created_at")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// One checkpoint's disclosure metadata: its stored `created_at` and whether the existing
/// predicate keeps the entry it carries.
type CheckpointMetadata = (Option<String>, bool);

/// One batched checkpoint on the list's scan queue: its revision, stored payload and the
/// metadata decoded once its coverage reaches the scan.
type CheckpointCoverage = (i64, String, Option<CheckpointMetadata>);

/// One checkpoint as the list reads it: the payload's own `created_at` and whether the existing
/// disclosure predicate keeps the entry the payload carries.
fn checkpoint_metadata(payload: &str, scope: &Scope) -> SpokeResult<CheckpointMetadata> {
    let stored: Value = match serde_json::from_str(payload) {
        Ok(stored) => stored,
        Err(error) => {
            return internal(format!(
                "knowledge entry history payload could not be read: {error}"
            ))
        }
    };
    let entry = match decode_entity(&stored) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match visible(&entry, scope) {
        SpokeResult::Ok(shown) => SpokeResult::Ok((entity_created_at(&stored), shown)),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Project one replayed entity onto the released [`RevisionSnapshot`]: the entity travels as its
/// own JSON, so its stored timestamps and member presence keep their spelling.
fn history_snapshot(
    entity: Value,
    entity_id: &str,
    revision: u64,
) -> SpokeResult<RevisionSnapshot> {
    let snapshot = match serde_json::from_value::<RevisionSnapshotSnapshot>(entity) {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return internal(format!(
                "knowledge entry snapshot could not project: {error}"
            ))
        }
    };
    let envelope = RevisionSnapshot::try_from(
        RevisionSnapshot::builder()
            .entity_id(entity_id)
            .entity_kind(KNOWLEDGE_ENTRY_KIND)
            .extensions(Shared2::from(HashMap::new()))
            .revision(revision)
            .schema_version(1u64)
            .snapshot(snapshot),
    );
    match envelope {
        Ok(snapshot) => SpokeResult::Ok(snapshot),
        Err(error) => internal(format!("history snapshot could not project: {error}")),
    }
}

fn not_authorized<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotAuthorized,
        "knowledge scope not authorized",
        None,
    )
}

/// One entry is visible when SPOKE's scope predicate keeps it.
fn visible(entry: &KnowledgeEntry, scope: &Scope) -> SpokeResult<bool> {
    match filter_knowledge_entries_by_scope(std::slice::from_ref(entry), scope) {
        SpokeResult::Ok(visible) => SpokeResult::Ok(!visible.is_empty()),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

fn not_found<T>(entry_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::KnowledgeEntryNotFound,
        format!("no knowledge entry {entry_id} in the admitted scope"),
        None,
    )
}

fn history_not_found<T>(entity_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotFound,
        format!("no history entity {entity_id} in the admitted scope"),
        None,
    )
}

fn revision_not_found<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::KnowledgeEntryNotFound,
        "knowledge entry revision not found",
        None,
    )
}

fn revision_pruned<T>(floor: i64) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("floor_revision".to_string(), Value::from(floor));
    spoke_reject(
        SpokeRejectCode::HistoryTruncated,
        "knowledge entry revision was pruned",
        Some(details),
    )
}

pub(crate) fn internal<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InternalError, message, None)
}

fn invalid_input<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

/// An unlabelled create under the reserved prefix on an activated tenant (§3.3).
fn reserved<T>(entry_id: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert(
        "reason".to_string(),
        Value::String(DOCUMENT_NAMESPACE_RESERVED.to_string()),
    );
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        format!("{entry_id} is reserved for documents on this tenant"),
        Some(details),
    )
}

/// The activation marker, read through the caller's own transaction.
///
/// The tenant's pool holds one connection and this call already owns it, so the marker is read on
/// the transaction rather than on the pool: a pool read here would wait for a connection that
/// cannot be returned until this transaction ends.
async fn activation_marker<'e, E>(executor: E) -> SpokeResult<bool>
where
    E: Executor<'e, Database = Sqlite>,
{
    let marker: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
            .bind(crate::entry::ACTIVATION_KEY)
            .fetch_optional(executor)
            .await;
    match marker {
        Ok(Some(value)) => SpokeResult::Ok(value == crate::entry::ACTIVATION_ACTIVE),
        Ok(None) => SpokeResult::Ok(false),
        Err(_) => storage_unavailable(),
    }
}

/// The one answer a failed statement gives on the served face: a `sqlx::Error::Database` names
/// local tables and columns, and this face forwards its message to an admitted peer. The local
/// port keeps the detailed message for the host's own logs.
fn storage_unavailable<T>() -> SpokeResult<T> {
    internal("knowledge storage is unavailable")
}

/// Replace every internal refusal a served op produced with [`storage_unavailable`], including
/// the ones the shared store helpers build for the local port. The over-bound list refusal is the
/// exception: it is about the peer's own collection, names no local schema and carries its
/// capacity class, so it is forwarded unchanged.
pub fn served<T>(result: SpokeResult<T>) -> SpokeResult<T> {
    match result {
        SpokeResult::Reject(reject)
            if reject.code == SpokeRejectCode::InternalError && !over_capacity(&reject) =>
        {
            storage_unavailable()
        }
        other => other,
    }
}

/// The capacity class an over-bound list refusal carries: both faces answer it, so a caller tells
/// a collection that is over the bound from a storage fault.
const OVER_CAPACITY_REASON: &str = "COLLECTION_OVER_CAPACITY";

/// The over-bound list refusal. It names the bound it crossed and its own class, and nothing
/// local: the served list forwards exactly this refusal to a peer.
fn over_bound<T>() -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert(
        "reason".to_string(),
        Value::String(OVER_CAPACITY_REASON.to_string()),
    );
    details.insert(
        "limit".to_string(),
        Value::from(SERVED_KNOWLEDGE_LIST_LIMIT),
    );
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "the collection holds more than {SERVED_KNOWLEDGE_LIST_LIMIT} live entries; \
             the list is bounded"
        ),
        Some(details),
    )
}

/// Whether a refusal is the over-bound list refusal, which the served face must forward intact.
fn over_capacity(reject: &SpokeReject) -> bool {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
        == Some(OVER_CAPACITY_REASON)
}

fn entry_not_found<T>(collection: &str, entry_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::KnowledgeEntryNotFound,
        format!("no knowledge entry {entry_id} in collection {collection}"),
        None,
    )
}

fn decode(payload: &str) -> SpokeResult<KnowledgeEntry> {
    match serde_json::from_str(payload) {
        Ok(entry) => SpokeResult::Ok(entry),
        Err(error) => internal(format!("stored knowledge payload is not an entry: {error}")),
    }
}

/// The typed entry of a stored entity, decoded for the admission and disclosure predicates
/// alone: the replay itself projects the entity's own JSON.
fn decode_entity(entity: &Value) -> SpokeResult<KnowledgeEntry> {
    match KnowledgeEntry::deserialize(entity) {
        Ok(entry) => SpokeResult::Ok(entry),
        Err(error) => internal(format!("stored knowledge payload is not an entry: {error}")),
    }
}

fn encode(entry: &KnowledgeEntry) -> SpokeResult<String> {
    match serde_json::to_string(entry) {
        Ok(payload) => SpokeResult::Ok(payload),
        Err(error) => internal(format!("knowledge entry could not be serialized: {error}")),
    }
}

fn encode_timestamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn module_key() -> KnowledgeEntryModulesKey {
    "cognition".parse().expect("valid module namespace")
}

fn cognition_module(entry: &KnowledgeEntry) -> Option<Value> {
    match entry.modules.get(&module_key())? {
        KnowledgeEntryModulesValue::Object(module) => Some(Value::Object(module.clone())),
        KnowledgeEntryModulesValue::Array(items) => Some(Value::Array(items.clone())),
    }
}

/// What the append finds in the stored envelope, as a replay of the revision before it must
/// reconstruct it: `0` when the cognition module already carries `records`, `2` when it is
/// present without one (or as an array), `1` when there is no cognition module and no `modules`
/// member, and `3` when there is no cognition module but `modules` is present.
///
/// The shape is read from the stored JSON rather than the typed entry: the typed `modules` map
/// cannot tell an absent member from a present empty one, and only that difference decides
/// whether the replay keeps an emptied `modules` member.
fn append_prior_shape(entity: &Value) -> i64 {
    let Some(modules) = entity.get("modules").and_then(Value::as_object) else {
        return 1;
    };
    match modules.get(COGNITION_MODULE) {
        None => 3,
        Some(Value::Object(module)) if module.contains_key("records") => 0,
        Some(_) => 2,
    }
}

/// Give the stored envelope the cognition module an append requires, adding a member only where
/// it is missing: an existing module keeps its other members, and an array module stays one.
fn prepare_cognition_append(entity: &mut Map<String, Value>) -> SpokeResult<()> {
    let Some(modules) = entity
        .entry("modules".to_string())
        .or_insert_with(|| Value::Object(Map::new()))
        .as_object_mut()
    else {
        return internal("stored knowledge payload modules is not an object");
    };
    let module = modules
        .entry(COGNITION_MODULE.to_string())
        .or_insert_with(|| {
            Value::Object(Map::from_iter([
                ("records".to_string(), Value::Array(Vec::new())),
                ("world_facts".to_string(), Value::Array(Vec::new())),
                ("extensions".to_string(), Value::Object(Map::new())),
            ]))
        });
    if let Value::Object(module) = module {
        module.insert("records".to_string(), Value::Array(Vec::new()));
    }
    SpokeResult::Ok(())
}

fn stale<T>(entry_id: &str, expected: Option<u64>, stored: Option<u64>) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("expected_base_revision".to_string(), Value::from(expected));
    details.insert("stored_revision".to_string(), Value::from(stored));
    spoke_reject(
        SpokeRejectCode::StoredRevisionStale,
        format!("knowledge entry {entry_id} does not hold the expected revision"),
        Some(details),
    )
}

/// The caller's own work inside one guarded scoped put.
///
/// `before` runs on the boundary's transaction before the row is written (and may change the entry or
/// refuse); `after` runs once the row is written and before the commit. What either writes commits
/// with the put, and a refusal from either rolls the whole put back. Object-safe: the boundary takes
/// one `&mut dyn ScopedPutGuard`, never a generic parameter.
#[async_trait]
pub trait ScopedPutGuard: Send {
    async fn before(
        &mut self,
        transaction: &mut Transaction<'_, Sqlite>,
        entry: &mut KnowledgeEntry,
    ) -> SpokeResult<()>;

    async fn after(
        &mut self,
        transaction: &mut Transaction<'_, Sqlite>,
        stored: &KnowledgeEntry,
    ) -> SpokeResult<()>;
}

/// The guard an ordinary put runs: it changes nothing and writes nothing.
pub struct NoGuard;

#[async_trait]
impl ScopedPutGuard for NoGuard {
    async fn before(
        &mut self,
        _transaction: &mut Transaction<'_, Sqlite>,
        _entry: &mut KnowledgeEntry,
    ) -> SpokeResult<()> {
        SpokeResult::Ok(())
    }

    async fn after(
        &mut self,
        _transaction: &mut Transaction<'_, Sqlite>,
        _stored: &KnowledgeEntry,
    ) -> SpokeResult<()> {
        SpokeResult::Ok(())
    }
}

/// The scoped put's one boundary, beside the three-method [`ScopedKnowledgePort`]: the configured
/// store owns the transaction, runs the row write and its rules, and hands the caller the one guard
/// seam inside it.
///
/// The ordinary put is this method with [`NoGuard`], so a store that wraps another (or audits itself)
/// implements one method and both the ordinary write and a guarded one reach it.
#[async_trait]
pub trait ScopedKnowledgePortInTx: Send + Sync {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry>;
}

#[async_trait]
impl ScopedKnowledgePortInTx for RoutedKnowledgeStore {
    async fn put_scoped_knowledge_entry_guarded(
        &self,
        scope: &Scope,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
        guard: &mut dyn ScopedPutGuard,
    ) -> SpokeResult<KnowledgeEntry> {
        // The in-transaction boundary every configured port reaches: sanitized here, so an adapter
        // that composes this store cannot forward the driver's text to its own caller.
        served(
            self.served_put_guarded(scope, entry, expected_base_revision, guard)
                .await,
        )
    }
}

/// One served row write inside the boundary's transaction: the registered route, the disclosure
/// predicate and the anchor rules are judged before the store can reveal a revision.
async fn write_served_entry(
    transaction: &mut Transaction<'_, Sqlite>,
    scope: &Scope,
    entry: KnowledgeEntry,
    expected_base_revision: Option<u64>,
) -> SpokeResult<KnowledgeEntry> {
    // The document exception is enforced at the row write itself, after any guard transformation: a
    // guarded transaction never writes a document, whatever the store's adapter checked earlier.
    if entry.entry_type == DOCUMENT_ENTRY_TYPE {
        return document_in_transaction(&entry.entry_id);
    }
    let collection =
        match crate::minds::registered_collection(&mut **transaction, &scope.scope_id).await {
            SpokeResult::Ok(Some(collection)) => collection,
            SpokeResult::Ok(None) => return not_authorized(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
    match visible(&entry, scope) {
        SpokeResult::Ok(true) => {}
        SpokeResult::Ok(false) => return not_authorized(),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let existing = read_stored_row(transaction, &collection, &entry.entry_id, false).await;
    let existing = match existing {
        SpokeResult::Ok(existing) => Some(existing),
        SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::KnowledgeEntryNotFound => {
            None
        }
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut stored_entry = None;
    if let Some(existing) = existing {
        if existing.superseded_by.is_some() || existing.revoked_at.is_some() {
            return not_authorized();
        }
        let existing = match decode(&existing.payload) {
            SpokeResult::Ok(existing) => existing,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match visible(&existing, scope) {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => return not_authorized(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        stored_entry = Some(existing);
    }
    if adoption_anchor_introduced(&entry, stored_entry.as_ref()) {
        return adoption_anchor_reserved(&entry.entry_id);
    }
    if fact_put_needs_anchor(&entry, stored_entry.as_ref()) {
        return source_anchor_required(&entry.entry_id);
    }
    write_entry(transaction, &collection, entry, expected_base_revision).await
}

/// One live entry of `collection`, read through the caller's transaction: the scoped
/// port and the workflow binding share this read, and a settlement reads it at
/// the same point as the write it guards. The cognition module's records are
/// projected from the holder's record rows in append order. Taking the
/// transaction pins the payload and the record rows to one snapshot — the same
/// whole read `list_entries_in` makes. A superseded row answers like an absent
/// one; explicit replay and [`ScopedKnowledgeStore::get_entry_including_superseded`]
/// stay the paths that still see it.
pub async fn read_entry(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<KnowledgeEntry> {
    read_entry_seeded(tx, collection, entry_id, &SnapshotSeam::default()).await
}

/// [`read_entry`] with the caller's store seam, so a unit test can hold the read
/// between its payload and record statements. Callers outside a store pass a
/// fresh seam, which nothing can install.
async fn read_entry_seeded(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    seam: &SnapshotSeam,
) -> SpokeResult<KnowledgeEntry> {
    let stored = match read_stored_row(tx, collection, entry_id, true).await {
        SpokeResult::Ok(stored) => stored,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut entry = match decode(&stored.payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if let SpokeResult::Reject(reject) =
        hydrate_cognition_records(&mut *tx, collection, std::slice::from_mut(&mut entry), seam)
            .await
    {
        return SpokeResult::Reject(reject);
    }
    SpokeResult::Ok(entry)
}

/// One stored row of `collection`, read through the caller's transaction.
///
/// `live_only` puts the live-row predicate in the query instead of checking the marker after the
/// payload is decoded: a retired row's payload may be unreadable and must still answer as an
/// absence on the current-entry paths. Only callers that must decide about a marked row read one —
/// the explicit read, the routed put preflight and the marking CAS. The revision column has two
/// readers, both CAS bases: [`write_entry`] and [`supersede_entry`]. Only the marking path compares
/// the column against the payload it also reads and refuses a disagreement; `write_entry` compares
/// the column against the caller's expected revision and never inspects the stored payload, so it
/// cannot detect that drift.
struct StoredRow {
    revision: i64,
    payload: String,
    superseded_by: Option<String>,
    revoked_at: Option<String>,
}

/// The `knowledge_entries` columns a lifecycle read selects: revision, payload and both markers.
type StoredRowColumns = (i64, String, Option<String>, Option<String>);

/// The `knowledge_entries` columns a lifecycle write preflight selects: payload and both markers.
type PayloadWithMarkers = (String, Option<String>, Option<String>);

async fn read_stored_row(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    live_only: bool,
) -> SpokeResult<StoredRow> {
    let sql = if live_only {
        "SELECT revision, payload, superseded_by, revoked_at FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ? AND superseded_by IS NULL AND revoked_at IS NULL"
    } else {
        "SELECT revision, payload, superseded_by, revoked_at FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?"
    };
    let stored: Result<Option<StoredRowColumns>, sqlx::Error> = sqlx::query_as(sql)
        .bind(collection)
        .bind(entry_id)
        .fetch_optional(&mut **tx)
        .await;
    match stored {
        Ok(Some((revision, payload, superseded_by, revoked_at))) => SpokeResult::Ok(StoredRow {
            revision,
            payload,
            superseded_by,
            revoked_at,
        }),
        Ok(None) => entry_not_found(collection, entry_id),
        Err(error) => internal(format!("knowledge entry could not be read: {error}")),
    }
}

/// One stored entry of `collection` and the marker its row carries, read through the caller's
/// transaction. The payload is returned as written — one statement selects the marker with it —
/// so a caller that re-encodes it keeps the same cognition envelope and never copies the record
/// rows back inline; [`read_entry`] projects those rows on top.
pub(crate) async fn read_lifecycle(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<KnowledgeEntryLifecycle> {
    let stored: Result<Option<PayloadWithMarkers>, sqlx::Error> = sqlx::query_as(
        "SELECT payload, superseded_by, revoked_at FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    match stored {
        Ok(Some((payload, superseded_by, revoked_at))) => match decode(&payload) {
            SpokeResult::Ok(entry) => SpokeResult::Ok(KnowledgeEntryLifecycle {
                entry,
                superseded_by,
                revoked_at,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        },
        Ok(None) => entry_not_found(collection, entry_id),
        Err(error) => internal(format!("knowledge entry could not be read: {error}")),
    }
}

/// `Ok(Some(..))` with the entry's successors: its `superseded_by` when the row is retired, none
/// while it is live. `Ok(None)` when the row is missing, which the chain resolver reports as an
/// ambiguous merge. A failed read is a storage fault, so it answers `InternalError` instead of
/// reading as absence.
pub async fn retirement_successors_of(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<Option<Vec<String>>> {
    let marker: Result<Option<Option<String>>, sqlx::Error> = sqlx::query_scalar(
        "SELECT superseded_by FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    match marker {
        Ok(Some(marker)) => SpokeResult::Ok(Some(marker.into_iter().collect())),
        Ok(None) => SpokeResult::Ok(None),
        Err(error) => internal(format!(
            "knowledge retirement marker could not be read: {error}"
        )),
    }
}

/// One retirement-chain node of `collection`, read through the caller's transaction.
///
/// `Ok(None)` when the row is missing or hidden from the viewpoint-free disclosure predicate, so a
/// hidden hop never enters the chain. A failed read or a stored payload that does not decode is a
/// storage fault, so it answers `InternalError` instead of reading as absence. `scope_id` is the
/// source scope the row is read under; `status` is `merged` while the row carries a marker and
/// `live` otherwise — the store never holds a `deleted` entry — and `revision` is the row's
/// revision column.
pub async fn load_retirement_entry(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    scope_id: &str,
    entry_id: &str,
) -> SpokeResult<Option<RetirementChainEntry>> {
    let stored: Result<Option<StoredRowColumns>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, payload, superseded_by, revoked_at FROM knowledge_entries \
             WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    let (revision, payload, superseded_by, revoked_at) = match stored {
        Ok(Some(stored)) => stored,
        Ok(None) => return SpokeResult::Ok(None),
        Err(error) => {
            return internal(format!(
                "knowledge retirement entry could not be read: {error}"
            ))
        }
    };
    let entry = match decode(&payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => {
            return internal(format!(
                "stored retirement entry does not decode: {}",
                reject.message
            ))
        }
    };
    if !knowledge_entry_visible_to_viewpoint(&entry, None) {
        return SpokeResult::Ok(None);
    }
    SpokeResult::Ok(Some(RetirementChainEntry {
        entry_id: entry_id.to_string(),
        scope_id: scope_id.to_string(),
        status: if superseded_by.is_some() {
            "merged"
        } else if revoked_at.is_some() {
            "revoked"
        } else {
            "live"
        }
        .to_string(),
        revision: u64::try_from(revision).ok(),
    }))
}

/// One entry-led replay selection: the stored floor, the chosen checkpoint's revision, its payload
/// and head, and the live revision.
type RevisionSelection = (i64, i64, String, Option<i64>, i64);

/// One prune of `entry_id`'s checkpoints inside the caller's `BEGIN IMMEDIATE` transaction.
///
/// Delete the entry's checkpoints older than its `keep` newest and move its floor to
/// `newest_deleted_checkpoint_revision + 1`. `keep` counts checkpoints, newest first, and the live
/// row is not one; a prune that removes nothing reports `deleted: 0, floor: None` and leaves the
/// stored floor and every checkpoint alone. Only `history_floor_revision` is written on the entry
/// row, so the `BEFORE UPDATE OF revision` trigger saves no checkpoint of this update. A superseded
/// or missing entry answers the same absence; the caller commits. A zero `keep` is refused: the
/// helper is public, so its own boundary keeps the input rule the scoped callers hold.
pub async fn prune_entry_history(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    keep: u64,
) -> SpokeResult<PruneReport> {
    if keep == 0 {
        return invalid_input("a history prune keeps at least one checkpoint");
    }
    let live: Result<Option<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT 1 FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ? AND superseded_by IS NULL AND revoked_at IS NULL",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    match live {
        Ok(Some(_)) => {}
        Ok(None) => return entry_not_found(collection, entry_id),
        Err(error) => return internal(format!("knowledge entry could not be read: {error}")),
    }
    let offset = i64::try_from(keep - 1).unwrap_or(i64::MAX);
    let checkpoints: Result<Vec<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? \
         ORDER BY revision DESC LIMIT 2 OFFSET ?",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(offset)
    .fetch_all(&mut **tx)
    .await;
    let checkpoints = match checkpoints {
        Ok(checkpoints) => checkpoints,
        Err(error) => return internal(format!("history checkpoints could not be read: {error}")),
    };
    if checkpoints.len() < 2 {
        return SpokeResult::Ok(PruneReport {
            deleted: 0,
            floor: None,
        });
    }
    let new_floor = checkpoints[1] + 1;
    let deleted = match sqlx::query(
        "DELETE FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? AND revision < ?",
    )
    .bind(collection)
    .bind(entry_id)
    .bind(new_floor)
    .execute(&mut **tx)
    .await
    {
        Ok(deleted) => deleted.rows_affected(),
        Err(error) => {
            return internal(format!("history checkpoints could not be deleted: {error}"))
        }
    };
    let updated = sqlx::query(
        "UPDATE knowledge_entries SET history_floor_revision = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(new_floor)
    .bind(collection)
    .bind(entry_id)
    .execute(&mut **tx)
    .await;
    if let Err(error) = updated {
        return internal(format!("history floor could not be written: {error}"));
    }
    SpokeResult::Ok(PruneReport {
        deleted,
        floor: Some(new_floor as u64),
    })
}

/// One entry of `collection` as it was stored at `revision`, read through the caller's
/// transaction so checkpoint selection and record hydration project one snapshot.
pub async fn read_entry_at_revision(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    revision: u64,
) -> SpokeResult<KnowledgeEntry> {
    match read_entity_at_revision(tx, collection, entry_id, revision).await {
        SpokeResult::Ok(entity) => decode_entity(&entity),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The stored entity as JSON at `revision`, read through the caller's transaction so checkpoint
/// selection and record hydration project one snapshot.
///
/// The entry row leads the read: it carries the live revision and the floor below which preimages
/// were pruned, and the first saved checkpoint at or above the request joins it. A request below
/// the floor is refused as pruned before the live fallback can answer it with current content.
/// The first saved checkpoint at or above the requested revision supplies the payload and head;
/// the live row stands in when no saved revision is that recent. The gap between them is advanced
/// by dedicated appends alone, so it subtracts from the checkpoint head and the records are read
/// only through that derived head — a later record never reaches an earlier replay.
///
/// The payload travels as its own JSON: only `revision` and the hydrated `records` are written,
/// so replay hands the stored member spelling and presence through untouched.
async fn read_entity_at_revision(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    revision: u64,
) -> SpokeResult<Value> {
    let Ok(assigned) = i64::try_from(revision) else {
        return revision_not_found();
    };
    if assigned < 1 {
        return revision_not_found();
    }
    let selected: Result<Option<RevisionSelection>, sqlx::Error> = sqlx::query_as(
        "SELECT k.history_floor_revision, COALESCE(r.revision, k.revision), \
                COALESCE(r.payload, k.payload), \
                CASE WHEN r.revision IS NULL THEN k.cognition_head_seq \
                     ELSE r.cognition_head_seq END, \
                k.revision \
         FROM knowledge_entries AS k \
         LEFT JOIN knowledge_entry_revisions AS r \
           ON r.collection = k.collection AND r.entry_id = k.entry_id \
          AND r.revision >= ? AND ? >= k.history_floor_revision AND ? <= k.revision \
         WHERE k.collection = ? AND k.entry_id = ? \
         ORDER BY r.revision ASC LIMIT 1",
    )
    .bind(assigned)
    .bind(assigned)
    .bind(assigned)
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    let (floor, checkpoint_revision, payload, head, live) = match selected {
        Ok(Some(selected)) => selected,
        Ok(None) => return revision_not_found(),
        Err(error) => {
            return internal(format!(
                "knowledge revision history could not be read: {error}"
            ))
        }
    };
    if assigned < floor {
        return revision_pruned(floor);
    }
    if assigned > live {
        return revision_not_found();
    }
    let gap = checkpoint_revision - assigned;
    let mut stored: Value = match serde_json::from_str(&payload) {
        Ok(stored) => stored,
        Err(error) => {
            return internal(format!("stored knowledge payload is not an entry: {error}"))
        }
    };
    let checkpoint_head = head;
    let head = match checkpoint_head {
        Some(head) => head - gap,
        None if gap == 0 => 0,
        None => {
            return internal(format!(
                "knowledge entry {entry_id} revision {revision} has an impossible history gap"
            ))
        }
    };
    if head < 0 {
        return internal(format!(
            "knowledge entry {entry_id} revision {revision} has an impossible cognition head"
        ));
    }
    let Some(entity) = stored.as_object_mut() else {
        return internal("stored knowledge payload is not an entry");
    };
    entity.insert("revision".to_string(), Value::from(revision));
    if gap > 0 {
        let dedicated =
            match gap_is_dedicated_appends(&mut **tx, collection, entry_id, head, gap).await {
                SpokeResult::Ok(dedicated) => dedicated,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        if !dedicated {
            return internal(format!(
                "knowledge entry {entry_id} revision {revision} has a contradicted history gap"
            ));
        }
    }
    if head > 0 {
        let records = match read_records_through(&mut **tx, collection, entry_id, head).await {
            SpokeResult::Ok(records) => records,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let Some(module) = cognition_object(entity) {
            module.insert("records".to_string(), Value::Array(records));
        }
    } else if gap > 0 {
        let shape = match read_append_prior_shape(&mut **tx, collection, entry_id, 1).await {
            SpokeResult::Ok(shape) => shape,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match shape {
            Some(1) => {
                let emptied = match entity.get_mut("modules").and_then(Value::as_object_mut) {
                    Some(modules) => {
                        modules.remove(COGNITION_MODULE);
                        modules.is_empty()
                    }
                    None => false,
                };
                if emptied {
                    entity.remove("modules");
                }
            }
            Some(3) => {
                if let Some(modules) = entity.get_mut("modules").and_then(Value::as_object_mut) {
                    modules.remove(COGNITION_MODULE);
                }
            }
            Some(2) => {
                if let Some(module) = cognition_object(entity) {
                    module.remove("records");
                }
            }
            Some(0) => {}
            Some(shape) => {
                return internal(format!(
                    "knowledge entry {entry_id} first append carries shape {shape}"
                ))
            }
            None => {
                return internal(format!(
                    "knowledge entry {entry_id} history has no first-append shape"
                ))
            }
        }
    }
    SpokeResult::Ok(stored)
}

/// The stored entity's `modules.cognition` object, the one shape the store hydrates.
fn cognition_object(entity: &mut Map<String, Value>) -> Option<&mut Map<String, Value>> {
    entity
        .get_mut("modules")?
        .as_object_mut()?
        .get_mut(COGNITION_MODULE)?
        .as_object_mut()
}

/// The stored entity's cognition module namespace inside `modules`.
const COGNITION_MODULE: &str = "cognition";

/// Projects `modules.cognition.records` of every `entries` member from the holder's record
/// rows: one statement for the whole list, keyed by the page's entries, and the rows grouped in
/// memory in `append_seq` order. A present `records` member stays present (empty while there are
/// no rows); an absent module or member stays absent.
async fn hydrate_cognition_records(
    connection: &mut SqliteConnection,
    collection: &str,
    entries: &mut [KnowledgeEntry],
    seam: &SnapshotSeam,
) -> SpokeResult<()> {
    let holders: Vec<&str> = entries
        .iter()
        .filter(|entry| carries_cognition_records(entry))
        .map(|entry| entry.entry_id.as_str())
        .collect();
    if holders.is_empty() {
        return SpokeResult::Ok(());
    }
    let holders = match serde_json::to_string(&holders) {
        Ok(holders) => holders,
        Err(error) => return internal(format!("cognition holders could not be rendered: {error}")),
    };
    seam.interleave().await;
    let rows: Result<Vec<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT entry_id, payload FROM cognition_records \
         WHERE collection = ? AND entry_id IN (SELECT value FROM json_each(?)) \
         ORDER BY entry_id ASC, append_seq ASC",
    )
    .bind(collection)
    .bind(holders)
    .fetch_all(&mut *connection)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return internal(format!("cognition records could not be listed: {error}")),
    };
    let mut grouped: HashMap<String, Vec<Value>> = HashMap::new();
    for (entry_id, payload) in rows {
        match serde_json::from_str(&payload) {
            Ok(record) => grouped.entry(entry_id).or_default().push(record),
            Err(error) => return internal(format!("stored cognition record is not JSON: {error}")),
        }
    }
    for entry in entries
        .iter_mut()
        .filter(|entry| carries_cognition_records(entry))
    {
        let records = grouped.remove(&entry.entry_id).unwrap_or_default();
        if let Some(KnowledgeEntryModulesValue::Object(module)) =
            entry.modules.get_mut(&module_key())
        {
            module.insert("records".to_string(), Value::Array(records));
        }
    }
    SpokeResult::Ok(())
}

/// Whether the entry's payload keeps a present `modules.cognition.records` member, the only shape
/// the storage authority hydrates.
fn carries_cognition_records(entry: &KnowledgeEntry) -> bool {
    matches!(
        entry.modules.get(&module_key()),
        Some(KnowledgeEntryModulesValue::Object(module)) if module.contains_key("records")
    )
}

/// One live holder's assigned revision and current-judgment pointer, read without hydrating its
/// payload or history. A superseded entry has no current judgment to extend, so the marker's
/// predicate rides in this statement and the row answers like an absent one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CarrierHeader {
    pub revision: u64,
    pub head_seq: Option<i64>,
}

/// One holder's header, read through the caller's executor: the append path compares the
/// revision and takes the next `append_seq` from here instead of reading the carrier history.
pub async fn read_carrier_header<'e, E>(
    executor: E,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<CarrierHeader>
where
    E: Executor<'e, Database = Sqlite>,
{
    let header: Result<Option<(i64, Option<i64>)>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, cognition_head_seq FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ? AND superseded_by IS NULL AND revoked_at IS NULL",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(executor)
    .await;
    match header {
        Ok(Some((revision, head_seq))) => SpokeResult::Ok(CarrierHeader {
            revision: revision as u64,
            head_seq,
        }),
        Ok(None) => spoke_reject(
            SpokeRejectCode::KnowledgeEntryNotFound,
            format!("no knowledge entry {entry_id} in collection {collection}"),
            None,
        ),
        Err(error) => internal(format!("carrier header could not be read: {error}")),
    }
}

/// A JSON round trip can spell an integral float as an integer (e.g. `1.0` as `1`).
/// Only compare across representations inside the exact, unambiguous JS integer range.
fn same_cognition_value(stored: &Value, submitted: &Value) -> bool {
    match (stored, submitted) {
        (Value::Number(a), Value::Number(b)) if a.is_f64() != b.is_f64() => {
            let (integer, float) = if a.is_f64() { (b, a) } else { (a, b) };
            integer.as_i64().is_some_and(|n| {
                n.unsigned_abs() < (1_u64 << 53) && float.as_f64() == Some(n as f64)
            })
        }
        (Value::Object(a), Value::Object(b)) => {
            a.len() == b.len()
                && a.iter().all(|(key, value)| {
                    b.get(key)
                        .is_some_and(|other| same_cognition_value(value, other))
                })
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| same_cognition_value(a, b))
        }
        _ => stored == submitted,
    }
}

/// The stored row `write_entry` reads: revision, creation instant, liveness markers and the
/// payload whose anchor the put must preserve.
type StoredEntryRow = (i64, String, Option<String>, Option<String>, String);

/// Write one entry of `collection` against `expected_base_revision` through the
/// caller's transaction, assigning `1` on create and `stored + 1` on update.
///
/// The submitted cognition records are stored as their own rows: on create all of them, on
/// update only the suffix behind the immutable committed prefix — dropping, reordering or
/// rewriting a committed record is invalid input. The stored payload keeps the module
/// envelope without the inline array.
///
/// An update also restores the stored row's `created_at` into the payload: the
/// SQL column keeps the original creation instant across an update, so the
/// payload must not carry a fresher one.
///
/// The caller holds the write reservation, so the revision comparison and the
/// write cannot interleave with another handle on the same file.
/// The stored payload carries the `adoption_anchor` the put must preserve, so the
/// statement this read issues is the gate's only read.
pub async fn write_entry(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry: KnowledgeEntry,
    expected_base_revision: Option<u64>,
) -> SpokeResult<KnowledgeEntry> {
    write_entry_in(tx, collection, entry, expected_base_revision).await
}

/// [`write_entry`] on a connection already inside its transaction.
///
/// Transaction I2 writes a published document's metadata row with its receipt, in the same
/// `BEGIN IMMEDIATE` that makes the receipt terminal, so a crash after the receipt can never lose
/// the declaration the publication committed. The invariants are `write_entry`'s own.
pub(crate) async fn write_entry_in(
    conn: &mut SqliteConnection,
    collection: &str,
    mut entry: KnowledgeEntry,
    expected_base_revision: Option<u64>,
) -> SpokeResult<KnowledgeEntry> {
    if let Some(module) = cognition_module(&entry) {
        if let SpokeResult::Reject(reject) = validate_cognition_module(&module) {
            return SpokeResult::Reject(reject);
        }
        if let Some(records) = module.get("records").and_then(Value::as_array) {
            for record in records {
                if let Some(violation) = carrier_record_violation(record, &entry.entry_id) {
                    return spoke_reject(SpokeRejectCode::InvalidInput, violation, None);
                }
            }
        }
    }

    // The reserved prefix is the claim inventory's, so an activated tenant admits no new dynamic
    // row under it — from this writer, which every row creator shares (the served put, the local
    // port, the Mind carrier and the adoption destination): a create there would put an id outside
    // the inventory, and a later document could shadow it. Two rows are the exception, and neither
    // writes a claim or a head: the row whose own `legacy_occupied` claim says the id is a seeded
    // citation, and the document's own metadata row — the reserved `spec` type under an id the gate
    // has published — which is what carries the disclosure record review admission reads
    // (`tenant-authority.md` §3.3).
    if entry.entry_id.starts_with(DOCUMENT_PREFIX) {
        let activated = match activation_marker(&mut *conn).await {
            SpokeResult::Ok(activated) => activated,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if activated {
            let claim = crate::entry::read_claim_row(&mut *conn, collection, &entry.entry_id).await;
            let admissible = match claim {
                SpokeResult::Ok(Some(claim))
                    if claim.state == crate::entry::ClaimState::LegacyOccupied =>
                {
                    true
                }
                SpokeResult::Ok(Some(claim))
                    if claim.state == crate::entry::ClaimState::Published
                        && entry.entry_type == DOCUMENT_ENTRY_TYPE =>
                {
                    true
                }
                SpokeResult::Ok(_) => false,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if !admissible {
                return reserved(&entry.entry_id);
            }
        }
    }
    let stored: Result<Option<StoredEntryRow>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, created_at, superseded_by, revoked_at, payload FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(&entry.entry_id)
    .fetch_optional(&mut *conn)
    .await;
    let stored = match stored {
        Ok(stored) => stored,
        Err(error) => return internal(format!("stored revision could not be read: {error}")),
    };
    let (stored, stored_created_at, stored_payload) = match stored {
        Some((revision, created_at, superseded_by, revoked_at, payload)) => {
            if superseded_by.is_some() || revoked_at.is_some() {
                let mut details = Map::new();
                details.insert(
                    "superseded_by".to_string(),
                    Value::Bool(superseded_by.is_some()),
                );
                details.insert("revoked_at".to_string(), Value::Bool(revoked_at.is_some()));
                return spoke_reject(
                    SpokeRejectCode::InvalidInput,
                    format!("knowledge entry {} is retired", entry.entry_id),
                    Some(details),
                );
            }
            (Some(revision as u64), Some(created_at), Some(payload))
        }
        None => (None, None, None),
    };
    let mut submitted_records: Vec<Value> = match entry.modules.get_mut(&module_key()) {
        Some(KnowledgeEntryModulesValue::Object(module)) => match module.get_mut("records") {
            Some(records) => match std::mem::replace(records, Value::Array(Vec::new())) {
                Value::Array(records) => records,
                _ => {
                    return spoke_reject(
                        SpokeRejectCode::InvalidInput,
                        format!(
                            "knowledge entry {} cognition records must be an array",
                            entry.entry_id
                        ),
                        None,
                    )
                }
            },
            None => Vec::new(),
        },
        _ => Vec::new(),
    };

    let next = match expected_base_revision {
        None => match stored {
            None => 1,
            Some(_) => {
                return spoke_reject(
                    SpokeRejectCode::KnowledgeEntryAlreadyExists,
                    format!("knowledge entry {} already exists", entry.entry_id),
                    None,
                )
            }
        },
        Some(expected) => match stored {
            Some(stored) if stored == expected => expected + 1,
            stored => return stale(&entry.entry_id, Some(expected), stored),
        },
    };
    let Ok(revision) = i64::try_from(next) else {
        return internal(format!(
            "knowledge entry {} revision is exhausted",
            entry.entry_id
        ));
    };

    let stored_entry = match stored_payload {
        Some(payload) => match decode(&payload) {
            SpokeResult::Ok(stored) => Some(stored),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        None => None,
    };
    if let SpokeResult::Reject(reject) =
        assert_adoption_anchor_preserved(&entry, stored_entry.as_ref())
    {
        return SpokeResult::Reject(reject);
    }

    // The registered cognition carrier is one row with a storage-bound shape: it stays unanchored
    // and keeps its stored `entry_type`. Enforced here — the one transaction every row write passes
    // — so no generic Fact put can anchor or relabel it; the dedicated carrier update and the
    // registration that creates it both satisfy the rule.
    let registered: Result<i64, sqlx::Error> = sqlx::query_scalar(
        "SELECT COUNT(*) FROM minds WHERE knowledge_collection = ? AND carrier_entry_id = ?",
    )
    .bind(collection)
    .bind(&entry.entry_id)
    .fetch_one(&mut *conn)
    .await;
    let registered = match registered {
        Ok(registered) => registered,
        Err(error) => {
            return internal(format!(
                "the carrier registration could not be read: {error}"
            ))
        }
    };
    if registered > 0
        && (entry.source_anchor.is_some()
            || stored_entry
                .as_ref()
                .is_some_and(|stored| stored.entry_type != entry.entry_type))
    {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!(
                "knowledge entry {} is a registered carrier: it keeps no source anchor and its \
                 stored entry_type",
                entry.entry_id
            ),
            None,
        );
    }

    let now = Utc::now();
    entry.revision = Some(next);
    if let Some(stored_created_at) = stored_created_at {
        let created_at = match DateTime::parse_from_rfc3339(&stored_created_at) {
            Ok(created_at) => created_at.with_timezone(&Utc),
            Err(error) => {
                return internal(format!(
                    "stored created_at of knowledge entry {} is not RFC 3339: {error}",
                    entry.entry_id
                ))
            }
        };
        entry.created_at = Some(created_at);
    }

    let committed = match stored {
        Some(_) => match read_records(&mut *conn, collection, &entry.entry_id).await {
            SpokeResult::Ok(records) => records,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        None => Vec::new(),
    };
    let prefix_len = committed.len();
    if submitted_records.len() < prefix_len {
        return spoke_reject(
            SpokeRejectCode::InvalidInput,
            format!(
                "knowledge entry {} drops {} committed cognition record(s)",
                entry.entry_id,
                prefix_len - submitted_records.len()
            ),
            None,
        );
    }
    for (index, (committed_record, submitted)) in committed
        .into_iter()
        .zip(&mut submitted_records)
        .enumerate()
    {
        if !same_cognition_value(&committed_record, submitted) {
            return spoke_reject(
                SpokeRejectCode::InvalidInput,
                format!(
                    "knowledge entry {} rewrites committed cognition record at position {index}",
                    entry.entry_id
                ),
                None,
            );
        }
        // Return the durable representation, including in the receipt used for replay.
        *submitted = committed_record;
    }

    let payload = match encode(&entry) {
        SpokeResult::Ok(payload) => payload,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let created_at = encode_timestamp(entry.created_at.unwrap_or(now));
    let updated_at = encode_timestamp(now);
    let head = (!submitted_records.is_empty()).then_some(submitted_records.len() as i64);
    let suffix = &submitted_records[prefix_len..];

    if stored.is_none() {
        let written = sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, cognition_head_seq, payload, created_at, updated_at)
             VALUES (?, ?, ?, NULL, ?, ?, ?)",
        )
        .bind(collection)
        .bind(&entry.entry_id)
        .bind(revision)
        .bind(&payload)
        .bind(&created_at)
        .bind(&updated_at)
        .execute(&mut *conn)
        .await;
        if let Err(error) = written {
            return internal(format!("knowledge entry could not be written: {error}"));
        }
    }
    for (offset, record) in suffix.iter().enumerate() {
        if let SpokeResult::Reject(reject) = crate::cognition::insert_record_in(
            &mut *conn,
            collection,
            &entry.entry_id,
            prefix_len as i64 + offset as i64 + 1,
            record,
            None,
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
    }
    let written: Result<(), sqlx::Error> = match stored {
        Some(_) => sqlx::query(
            "UPDATE knowledge_entries \
             SET revision = ?, cognition_head_seq = ?, payload = ?, updated_at = ? \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(revision)
        .bind(head)
        .bind(&payload)
        .bind(&updated_at)
        .bind(collection)
        .bind(&entry.entry_id)
        .execute(&mut *conn)
        .await
        .map(|_| ()),
        None => match head {
            None => Ok(()),
            Some(head) => sqlx::query(
                "UPDATE knowledge_entries SET cognition_head_seq = ? \
                 WHERE collection = ? AND entry_id = ?",
            )
            .bind(head)
            .bind(collection)
            .bind(&entry.entry_id)
            .execute(conn)
            .await
            .map(|_| ()),
        },
    };
    if let Err(error) = written {
        return internal(format!("knowledge entry could not be written: {error}"));
    }
    if let Some(KnowledgeEntryModulesValue::Object(module)) = entry.modules.get_mut(&module_key()) {
        if let Some(records) = module.get_mut("records") {
            *records = Value::Array(std::mem::take(&mut submitted_records));
        }
    }
    SpokeResult::Ok(entry)
}

/// Write one published document's metadata row, transaction I2's and step 8's shared writer.
///
/// The row is the durable record the declaration's display path lives on. A settlement that cannot
/// land it answers a refusal, so a caller is never told an import succeeded whose path has no
/// durable evidence; step 8's caller decides whether a reconciliation refusal is the caller's
/// answer. A row that is already there is this document's earlier record — a declaration carrying
/// an anchor fills a row that has none, and a row that already carries a path keeps the first
/// admitted declaration.
pub async fn write_document_metadata_row_in(
    conn: &mut SqliteConnection,
    collection: &str,
    entry: KnowledgeEntry,
) -> SpokeResult<()> {
    let entry_id = entry.entry_id.clone();
    let declared = entry.source_anchor.clone();
    // Test seam: the next row write for this id answers a storage failure, so a regression can
    // prove the settlement refuses instead of acknowledging an import whose path was not written.
    #[cfg(any(test, feature = "test-gates"))]
    if faults::fires(&entry_id) {
        return internal(format!(
            "knowledge entry {entry_id} could not be written: the test's armed failure"
        ));
    }
    match write_entry_in(conn, collection, entry, None).await {
        SpokeResult::Ok(_) => SpokeResult::Ok(()),
        SpokeResult::Reject(reject)
            if reject.code == SpokeRejectCode::KnowledgeEntryAlreadyExists =>
        {
            match declared {
                Some(source_anchor) => {
                    match fill_source_anchor_in(conn, collection, &entry_id, source_anchor).await {
                        SpokeResult::Ok(_) => SpokeResult::Ok(()),
                        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                    }
                }
                None => SpokeResult::Ok(()),
            }
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Fill a declared source anchor onto an entry that exists without one.
///
/// The row's own revision is the compare-and-swap base: a row that moved under the read answers
/// stale instead of overwriting the fields that moved with it. `false` answers a row that already
/// carries an anchor — the first admitted declaration is the one the document keeps.
pub(crate) async fn fill_source_anchor_in(
    conn: &mut SqliteConnection,
    collection: &str,
    entry_id: &str,
    source_anchor: SourceAnchor,
) -> SpokeResult<bool> {
    let stored: Result<Option<(i64, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, payload FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ? AND superseded_by IS NULL AND revoked_at IS NULL",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
    .await;
    let (revision, payload) = match stored {
        Ok(Some(stored)) => stored,
        Ok(None) => return entry_not_found(collection, entry_id),
        Err(error) => return internal(format!("knowledge entry could not be read: {error}")),
    };
    let mut entry = match decode(&payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if entry.source_anchor.is_some() {
        return SpokeResult::Ok(false);
    }
    entry.source_anchor = Some(source_anchor);
    match write_entry_in(conn, collection, entry, Some(revision as u64)).await {
        SpokeResult::Ok(_) => SpokeResult::Ok(true),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Test seam: fail the next I2 metadata row write for `entry_id`.
#[cfg(any(test, feature = "test-gates"))]
#[doc(hidden)]
pub fn fail_document_metadata_write_for(entry_id: &str) {
    faults::arm(entry_id);
}

#[cfg(any(test, feature = "test-gates"))]
mod faults {
    use std::sync::{LazyLock, Mutex};

    static ARMED: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

    /// Arm one failure at `key`; the next [`fires`] for it answers `true` and no later one does.
    pub(super) fn arm(key: &str) {
        ARMED
            .lock()
            .expect("metadata write faults")
            .push(key.to_string());
    }

    /// Whether `key` is armed, consuming the arm.
    pub(super) fn fires(key: &str) -> bool {
        let mut armed = ARMED.lock().expect("metadata write faults");
        match armed.iter().position(|armed| armed == key) {
            Some(index) => {
                armed.remove(index);
                true
            }
            None => false,
        }
    }
}

/// Mark `entry_id` superseded by another live entry of `collection` at
/// `expected_base_revision` inside the caller's transaction, and return the source's new revision.
///
/// Self-supersede, a registered cognition carrier, a missing or already retired source, a revision
/// mismatch (`StoredRevisionStale`), a payload/column revision disagreement, and a missing or
/// already retired target are each refused without writing.
pub async fn supersede_entry_in(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    expected_base_revision: u64,
    superseding_entry_id: &str,
) -> SpokeResult<u64> {
    if entry_id == superseding_entry_id {
        return invalid_input("a knowledge entry cannot be superseded by itself");
    }
    // see .agents/adr/implemented/architecture/2026-11-28-registered-carrier-cannot-be-superseded.md
    let registered = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM minds WHERE knowledge_collection = ? AND carrier_entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut **tx)
    .await;
    match registered {
        Ok(0) => {}
        Ok(_) => return crate::minds::carrier_cannot_be_superseded(entry_id),
        Err(error) => {
            return internal(format!(
                "the carrier registration could not be read: {error}"
            ))
        }
    }
    let source = match read_stored_row(tx, collection, entry_id, false).await {
        SpokeResult::Ok(source) => source,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let Ok(stored) = u64::try_from(source.revision) else {
        return internal(format!(
            "knowledge entry {entry_id} revision column is not a valid revision"
        ));
    };
    if source.superseded_by.is_some() || source.revoked_at.is_some() {
        return invalid_input(format!("knowledge entry {entry_id} is already superseded"));
    }
    let mut marked = match decode(&source.payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if marked.revision != Some(stored) {
        return internal(format!(
            "knowledge entry {entry_id} revision column and payload disagree"
        ));
    }
    if stored != expected_base_revision {
        return stale(entry_id, Some(expected_base_revision), Some(stored));
    }
    let target = match read_stored_row(tx, collection, superseding_entry_id, false).await {
        SpokeResult::Ok(target) => target,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if target.superseded_by.is_some() || target.revoked_at.is_some() {
        return invalid_input(format!(
            "knowledge entry {superseding_entry_id} is already superseded"
        ));
    }
    let Some(next) = stored.checked_add(1) else {
        return internal(format!("knowledge entry {entry_id} revision is exhausted"));
    };
    let Ok(revision) = i64::try_from(next) else {
        return internal(format!("knowledge entry {entry_id} revision is exhausted"));
    };
    marked.revision = Some(next);
    let payload = match encode(&marked) {
        SpokeResult::Ok(payload) => payload,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let written = sqlx::query(
        "UPDATE knowledge_entries \
         SET superseded_by = ?, revision = ?, payload = ?, updated_at = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(superseding_entry_id)
    .bind(revision)
    .bind(&payload)
    .bind(encode_timestamp(Utc::now()))
    .bind(collection)
    .bind(entry_id)
    .execute(&mut **tx)
    .await;
    if let Err(error) = written {
        return internal(format!("knowledge supersede could not be written: {error}"));
    }
    if let SpokeResult::Reject(reject) =
        crate::vectors::delete_knowledge_entry_vectors(&mut **tx, collection, entry_id).await
    {
        return SpokeResult::Reject(reject);
    }
    SpokeResult::Ok(next)
}

/// Withdraw `entry_id` without naming a successor through the caller's transaction: set the
/// storage-owned `revoked_at`, advance the revision — which advances the store-level `knowledge_rev`
/// — and return the new revision.
///
/// A registered cognition carrier, a missing entry, a superseded entry and an already revoked entry
/// are each refused, and nothing is written. `revoked_at` is not payload-settable: only this
/// operation writes it.
pub(crate) async fn revoke_entry(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
) -> SpokeResult<u64> {
    revoke_entry_in(tx, collection, entry_id, None).await
}

/// Withdraw `entry_id` without naming a successor through the caller's transaction, optionally
/// fencing the stored revision with `expected_base_revision`.
///
/// A registered cognition carrier, a missing entry, a superseded entry, an already revoked entry,
/// a payload/column revision disagreement, and a stale `expected_base_revision`
/// (`StoredRevisionStale`) are each refused without writing. `revoked_at` is not payload-settable:
/// only this operation writes it.
pub async fn revoke_entry_in(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    expected_base_revision: Option<u64>,
) -> SpokeResult<u64> {
    let registered = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM minds WHERE knowledge_collection = ? AND carrier_entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut **tx)
    .await;
    match registered {
        Ok(0) => {}
        Ok(_) => return crate::minds::carrier_cannot_be_revoked(entry_id),
        Err(error) => {
            return internal(format!(
                "the carrier registration could not be read: {error}"
            ))
        }
    }
    let source = match read_stored_row(tx, collection, entry_id, false).await {
        SpokeResult::Ok(source) => source,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if source.superseded_by.is_some() {
        return invalid_input(format!("knowledge entry {entry_id} is already superseded"));
    }
    if source.revoked_at.is_some() {
        return invalid_input(format!("knowledge entry {entry_id} is already revoked"));
    }
    let Ok(stored) = u64::try_from(source.revision) else {
        return internal(format!(
            "knowledge entry {entry_id} revision column is not a valid revision"
        ));
    };
    let mut marked = match decode(&source.payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if marked.revision != Some(stored) {
        return internal(format!(
            "knowledge entry {entry_id} revision column and payload disagree"
        ));
    }
    if let Some(expected) = expected_base_revision {
        if stored != expected {
            return stale(entry_id, Some(expected), Some(stored));
        }
    }
    let Some(next) = stored.checked_add(1) else {
        return internal(format!("knowledge entry {entry_id} revision is exhausted"));
    };
    let Ok(revision) = i64::try_from(next) else {
        return internal(format!("knowledge entry {entry_id} revision is exhausted"));
    };
    marked.revision = Some(next);
    let payload = match encode(&marked) {
        SpokeResult::Ok(payload) => payload,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let now = encode_timestamp(Utc::now());
    let written = sqlx::query(
        "UPDATE knowledge_entries \
         SET revoked_at = ?, revision = ?, payload = ?, updated_at = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&now)
    .bind(revision)
    .bind(&payload)
    .bind(&now)
    .bind(collection)
    .bind(entry_id)
    .execute(&mut **tx)
    .await;
    if let Err(error) = written {
        return internal(format!(
            "knowledge revocation could not be written: {error}"
        ));
    }
    if let SpokeResult::Reject(reject) =
        crate::vectors::delete_knowledge_entry_vectors(&mut **tx, collection, entry_id).await
    {
        return SpokeResult::Reject(reject);
    }
    SpokeResult::Ok(next)
}

/// One carrier row as the append reads it: revision, head, payload as written and liveness markers.
type CarrierRow = (i64, Option<i64>, String, Option<String>, Option<String>);

/// Append one validated cognition record inside the caller's transaction: compare the
/// carrier revision without reading history, insert the record row at `head + 1` and
/// advance the head and the outer revision together. Returns the assigned revision.
///
/// A stale expected revision is the generic stale rejection — `commit_cognition` rechecks
/// the revision first and reports the retryable conflict. A duplicate scoped `record_id`
/// is invalid input, not a storage failure. Rollback of the caller's transaction leaves
/// every row and the revision unchanged.
pub async fn append_cognition(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    expected_revision: u64,
    record: &Value,
) -> SpokeResult<u64> {
    let header: Result<Option<CarrierRow>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, cognition_head_seq, payload, superseded_by, revoked_at \
             FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    let (stored_revision, head_seq, payload, superseded_by, revoked_at) = match header {
        Ok(Some(header)) => header,
        Ok(None) => {
            return spoke_reject(
                SpokeRejectCode::KnowledgeEntryNotFound,
                format!("no knowledge entry {entry_id} in collection {collection}"),
                None,
            )
        }
        Err(error) => return internal(format!("carrier header could not be read: {error}")),
    };
    if superseded_by.is_some() || revoked_at.is_some() {
        return invalid_input(format!("knowledge entry {entry_id} is retired"));
    }
    let stored_revision = stored_revision as u64;
    if stored_revision != expected_revision {
        return stale(entry_id, Some(expected_revision), Some(stored_revision));
    }
    if let SpokeResult::Reject(reject) = validate_cognition_record(record) {
        return SpokeResult::Reject(reject);
    }
    if let Some(violation) = carrier_record_violation(record, entry_id) {
        return spoke_reject(SpokeRejectCode::InvalidInput, violation, None);
    }
    let append_seq = head_seq.map_or(1, |head| head + 1);
    let next = stored_revision + 1;
    let Ok(next_revision) = i64::try_from(next) else {
        return internal(format!("knowledge entry {entry_id} revision is exhausted"));
    };
    // The live payload is advanced as its own JSON: the append only writes `revision` and the
    // cognition module it owns, so every other stored member keeps its spelling and presence and
    // a replay of the previous revision can hand them back untouched.
    let mut stored: Value = match serde_json::from_str(&payload) {
        Ok(stored) => stored,
        Err(error) => {
            return internal(format!("stored knowledge payload is not an entry: {error}"))
        }
    };
    if let SpokeResult::Reject(reject) = decode_entity(&stored) {
        return SpokeResult::Reject(reject);
    }
    let prior_shape = append_prior_shape(&stored);
    let Some(entity) = stored.as_object_mut() else {
        return internal("stored knowledge payload is not an entry");
    };
    entity.insert("revision".to_string(), Value::from(next));
    if let SpokeResult::Reject(reject) = prepare_cognition_append(entity) {
        return SpokeResult::Reject(reject);
    }
    if let SpokeResult::Reject(reject) = insert_record(
        tx,
        collection,
        entry_id,
        append_seq,
        record,
        Some(prior_shape),
    )
    .await
    {
        return SpokeResult::Reject(reject);
    }
    let payload = match serde_json::to_string(&stored) {
        Ok(payload) => payload,
        Err(error) => return internal(format!("knowledge entry could not be serialized: {error}")),
    };
    let written = sqlx::query(
        "UPDATE knowledge_entries \
         SET revision = ?, cognition_head_seq = ?, payload = ?, updated_at = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(next_revision)
    .bind(append_seq)
    .bind(&payload)
    .bind(encode_timestamp(Utc::now()))
    .bind(collection)
    .bind(entry_id)
    .execute(&mut **tx)
    .await;
    if let Err(error) = written {
        return internal(format!("knowledge entry could not be written: {error}"));
    }
    SpokeResult::Ok(next)
}

#[async_trait]
impl KnowledgeEntryPort for ScopedKnowledgeStore {
    async fn get_knowledge_entry(&self, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(error) => return internal(format!("knowledge entry could not be read: {error}")),
        };
        let entry =
            match read_entry_seeded(&mut tx, &self.scope.collection, entry_id, &self.seam).await {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => {
                    let _ = tx.rollback().await;
                    return SpokeResult::Reject(reject);
                }
            };
        match tx.commit().await {
            Ok(()) => SpokeResult::Ok(entry),
            Err(error) => internal(format!("knowledge entry could not be read: {error}")),
        }
    }

    async fn put_knowledge_entry(
        &self,
        entry: KnowledgeEntry,
        expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                return internal(format!(
                    "the store connection could not be acquired: {error}"
                ))
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(error) => return internal(format!("knowledge write could not begin: {error}")),
        };
        let stored = match read_stored_row(
            &mut transaction,
            &self.scope.collection,
            &entry.entry_id,
            false,
        )
        .await
        {
            SpokeResult::Ok(row) => {
                if row.superseded_by.is_some() || row.revoked_at.is_some() {
                    let _ = transaction.rollback().await;
                    return not_authorized();
                }
                match decode(&row.payload) {
                    SpokeResult::Ok(stored) => Some(stored),
                    SpokeResult::Reject(reject) => {
                        let _ = transaction.rollback().await;
                        return SpokeResult::Reject(reject);
                    }
                }
            }
            SpokeResult::Reject(reject)
                if reject.code == SpokeRejectCode::KnowledgeEntryNotFound =>
            {
                None
            }
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if adoption_anchor_introduced(&entry, stored.as_ref()) {
            let _ = transaction.rollback().await;
            return adoption_anchor_reserved(&entry.entry_id);
        }
        if fact_put_needs_anchor(&entry, stored.as_ref()) {
            let _ = transaction.rollback().await;
            return source_anchor_required(&entry.entry_id);
        }
        let written = write_entry(
            &mut transaction,
            &self.scope.collection,
            entry,
            expected_base_revision,
        )
        .await;
        let entry = match written {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if let Err(error) = transaction.commit().await {
            return internal(format!("knowledge write could not commit: {error}"));
        }
        SpokeResult::Ok(entry)
    }
}

/// The adoption destination's create seam: the copy is written through `write_entry`, never the
/// public Fact put gate, and carries its `adoption_anchor` with `source_anchor` unset — the helper
/// clears whatever the source had, so the copy's provenance is the adoption anchor alone.
#[async_trait::async_trait]
impl AdoptionWritePort for ScopedKnowledgeStore {
    async fn write_adopted_entry(&self, entry: KnowledgeEntry) -> SpokeResult<KnowledgeEntry> {
        self.write_carrier_entry_inner(entry, None, true).await
    }
}

/// The collections a Mind's admitted read set names: the Mind's own registered collection and
/// only those shared containers a `shared_collection_access` row explicitly grants that space
/// (`shared-knowledge-read-authority.md`). There is no default and nothing is inferred from a
/// shared collection: a Mind with no registry row reads no primary collection, and a container
/// with no row is not in any read set. Ascending by name, so the set's order is deterministic.
/// The Mind's admitted read set, on the caller's transaction: a release check and a served read
/// derive the grant, the collections and every head they disclose in one committed authority
/// state, so no read ever sees a half-applied authority change.
pub async fn admitted_collections_in(
    transaction: &mut Transaction<'_, Sqlite>,
    mind: &str,
) -> SpokeResult<Vec<String>> {
    admitted_collections_on(transaction, mind).await
}

async fn admitted_collections_on(
    conn: &mut SqliteConnection,
    mind: &str,
) -> SpokeResult<Vec<String>> {
    let primary = match crate::minds::registered_collection(&mut *conn, mind).await {
        SpokeResult::Ok(primary) => primary,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    // No registry row, no read set: a leftover `shared_collection_access` row for a space nobody
    // registered admits nothing. Only a registered Mind can hold a shared container.
    let Some(primary) = primary else {
        return SpokeResult::Ok(Vec::new());
    };
    let shared: Vec<String> = match sqlx::query_scalar(
        "SELECT collection FROM shared_collection_access WHERE space_id = ? ORDER BY collection",
    )
    .bind(mind)
    .fetch_all(&mut *conn)
    .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return internal(format!("shared collection rows could not be read: {error}"))
        }
    };
    let mut collections = vec![primary];
    collections.extend(shared);
    SpokeResult::Ok(collections)
}

/// The admitted head set: every projected document head the Mind's read set names and `principal`
/// may see, ascending by `(collection, entry_id)`. This is the pre-retrieval candidate set the
/// served admission port hands the provider, so ranking and limiting run only over rows the caller
/// is admitted to.
///
/// Collection membership is not the whole decision. A document is admitted only through its own
/// disclosure record: a retired `knowledge_entries` row (superseded or revoked) hides it,
/// `owner-private` disclosure hides it from every viewpoint but its owner, and a document with no
/// entry row has no disclosure record and is not admitted at all — absent-like, exactly as a
/// hidden item is. Two callers who share one container therefore get the child subsets their own
/// disclosures admit.
/// The candidate set on the caller's transaction, so one read derives the collections and every
/// disclosed head from one committed authority state. The served read's candidate boundary uses
/// it: a set and a grant that changed between two pool reads would otherwise leave an item in the
/// ranking input that the caller no longer holds.
pub async fn candidate_versions_in(
    transaction: &mut Transaction<'_, Sqlite>,
    collections: &[String],
    principal: &str,
) -> SpokeResult<Vec<mindcore_spi::knowledge::DocumentVersion>> {
    candidate_versions_on(transaction, collections, principal).await
}

async fn candidate_versions_on(
    conn: &mut SqliteConnection,
    collections: &[String],
    principal: &str,
) -> SpokeResult<Vec<mindcore_spi::knowledge::DocumentVersion>> {
    use mindcore_spi::knowledge::{DocumentRef, DocumentVersion};
    use sqlx::Row;

    let mut candidates = Vec::new();
    let mut collections: Vec<&String> = collections.iter().collect();
    collections.sort();
    for collection in collections {
        let rows = match sqlx::query(DISCLOSED_HEADS)
            .bind(collection)
            .fetch_all(&mut *conn)
            .await
        {
            Ok(rows) => rows,
            Err(error) => {
                return internal(format!("document heads could not be read: {error}"));
            }
        };
        for row in rows {
            let payload: Option<String> = row.get("payload");
            // The statement already excluded a missing or retired record; the decision left is
            // the caller's viewpoint.
            if !disclosed_to(payload.as_deref(), false, principal) {
                continue;
            }
            let entry_id: String = row.get("entry_id");
            let version: i64 = row.get("version");
            candidates.push(DocumentVersion {
                document: DocumentRef {
                    collection: collection.clone(),
                    entry_id,
                },
                version: version.max(0) as u64,
            });
        }
    }
    SpokeResult::Ok(candidates)
}

/// The admitted direct children of one container, after a `(path, entry_id)` keyset and at most
/// `limit` rows: the target-container filter is SQL, so a page never loads the rest of the
/// collection's candidates.
pub async fn candidate_versions_in_container(
    transaction: &mut Transaction<'_, Sqlite>,
    collection: &str,
    principal: &str,
    path: &str,
    after: Option<(&str, &str)>,
    limit: Option<i64>,
) -> SpokeResult<Vec<mindcore_spi::knowledge::DocumentVersion>> {
    use mindcore_spi::knowledge::{DocumentRef, DocumentVersion};
    use sqlx::Row;

    // Disclosure is decided in Rust, after the raw page: scan bounded raw windows by their last
    // raw key until the admitted window is full or the container's rows are exhausted. Hidden
    // children can therefore neither fill a window nor stop the scan early.
    let want = limit.map(|limit| limit.max(0) as usize);
    if want == Some(0) {
        return SpokeResult::Ok(Vec::new());
    }
    let raw_window = want.map(|want| want.max(32) as i64).unwrap_or(-1);
    let mut cursor: Option<(String, String)> =
        after.map(|(cursor_path, cursor_entry)| (cursor_path.to_owned(), cursor_entry.to_owned()));
    let mut candidates = Vec::new();
    loop {
        let rows = match &cursor {
            Some((cursor_path, cursor_entry)) => {
                sqlx::query(DISCLOSED_CONTAINER_HEADS_AFTER)
                    .bind(collection)
                    .bind(path)
                    .bind(cursor_path)
                    .bind(cursor_entry)
                    .bind(raw_window)
                    .fetch_all(&mut **transaction)
                    .await
            }
            None => {
                sqlx::query(DISCLOSED_CONTAINER_HEADS)
                    .bind(collection)
                    .bind(path)
                    .bind(raw_window)
                    .fetch_all(&mut **transaction)
                    .await
            }
        };
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => {
                return internal(format!("container candidates could not be read: {error}"));
            }
        };
        if rows.is_empty() {
            break;
        }
        let raw_len = rows.len();
        let last = rows.last().expect("a fetched window");
        let next_cursor = (
            last.get::<String, _>("path"),
            last.get::<String, _>("entry_id"),
        );
        for row in &rows {
            let payload: Option<String> = row.get("payload");
            if !disclosed_to(payload.as_deref(), false, principal) {
                continue;
            }
            candidates.push(DocumentVersion {
                document: DocumentRef {
                    collection: collection.to_owned(),
                    entry_id: row.get("entry_id"),
                },
                version: row.get::<i64, _>("version").max(0) as u64,
            });
            if want == Some(candidates.len()) {
                break;
            }
        }
        if want == Some(candidates.len()) || want.is_none() {
            break;
        }
        if raw_len < raw_window.max(1) as usize {
            break;
        }
        cursor = Some(next_cursor);
    }
    SpokeResult::Ok(candidates)
}

/// One live, projected head and its own disclosure record, in collection order. A head whose
/// record is missing, superseded or revoked is filtered by the statement, so a hidden document is
/// never materialized as a candidate; `disclosed_to` still decides the caller's viewpoint.
const DISCLOSED_HEADS: &str = "\
SELECT d.entry_id, d.version, e.payload \
FROM documents d \
JOIN knowledge_entries e \
  ON e.collection = d.collection AND e.entry_id = d.entry_id \
WHERE d.collection = ?1 \
  AND e.payload IS NOT NULL \
  AND e.revoked_at IS NULL \
  AND e.superseded_by IS NULL \
ORDER BY d.entry_id";

/// One container's live, projected direct children: the same disclosure filter, bounded to
/// `path`'s immediate children and one ordered page.
const DISCLOSED_CONTAINER_HEADS: &str = "\
SELECT d.entry_id, d.path, d.version, e.payload \
FROM documents d \
JOIN knowledge_entries e \
  ON e.collection = d.collection AND e.entry_id = d.entry_id \
WHERE d.collection = ?1 \
  AND e.payload IS NOT NULL \
  AND e.revoked_at IS NULL \
  AND e.superseded_by IS NULL \
  AND d.path > ?2 || '/' \
  AND d.path < ?2 || '0' \
  AND length(d.path) > length(?2) + 1 \
  AND instr(substr(d.path, length(?2) + 2), '/') = 0 \
ORDER BY d.path, d.entry_id \
LIMIT ?3";

/// The same container candidates after a `(path, entry_id)` keyset.
const DISCLOSED_CONTAINER_HEADS_AFTER: &str = "\
SELECT d.entry_id, d.path, d.version, e.payload \
FROM documents d \
JOIN knowledge_entries e \
  ON e.collection = d.collection AND e.entry_id = d.entry_id \
WHERE d.collection = ?1 \
  AND e.payload IS NOT NULL \
  AND e.revoked_at IS NULL \
  AND e.superseded_by IS NULL \
  AND d.path > ?2 || '/' \
  AND d.path < ?2 || '0' \
  AND length(d.path) > length(?2) + 1 \
  AND instr(substr(d.path, length(?2) + 2), '/') = 0 \
  AND (d.path > ?3 OR (d.path = ?3 AND d.entry_id > ?4)) \
ORDER BY d.path, d.entry_id \
LIMIT ?5";

/// The one document-level disclosure decision: a retired row hides the document, a live row
/// delegates to the served knowledge predicate at the caller's own viewpoint, and a missing or
/// undecodable row proves nothing and therefore discloses nothing. A projected document without a
/// disclosure record is absent-like rather than admitted by its collection.
fn disclosed_to(payload: Option<&str>, retired: bool, principal: &str) -> bool {
    if retired {
        return false;
    }
    match payload {
        None => false,
        Some(payload) => match decode(payload) {
            SpokeResult::Ok(entry) => knowledge_entry_visible_to_viewpoint(&entry, Some(principal)),
            // An undecodable row cannot prove disclosure; it discloses nothing.
            SpokeResult::Reject(_) => false,
        },
    }
}

/// The `knowledge_entries` columns the cold path's admission selects: payload and both markers.
type DisclosureRecord = (String, Option<String>, Option<String>);

/// One row of the batched disclosure read: the entry id plus the same payload and markers.
type DisclosedRow = (String, String, Option<String>, Option<String>);

/// Whether one document's versions are replayable under `collections`, the admitted read set of
/// the Mind the request scope named, by `principal`.
///
/// The cold path's admission, and the same two decisions the ranked surface makes: the document's
/// collection must be in the read set, and the document must carry its own disclosure record
/// disclosing it to this caller. It reads the authority row rather than the projection — a
/// projection is disposable and a rebuild must not erase a history — so a document whose
/// projection has not caught up is still replayable, and a missing record, a retired record and a
/// record disclosed to another viewpoint are the one absence.
pub async fn history_document_admitted_in(
    transaction: &mut Transaction<'_, Sqlite>,
    collections: &[String],
    document: &mindcore_spi::knowledge::DocumentRef,
    principal: &str,
) -> SpokeResult<bool> {
    if !collections
        .iter()
        .any(|collection| collection == &document.collection)
    {
        return SpokeResult::Ok(false);
    }
    let record: Result<Option<DisclosureRecord>, sqlx::Error> = sqlx::query_as(
        "SELECT payload, revoked_at, superseded_by FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_optional(&mut **transaction)
    .await;
    match record {
        Ok(Some((payload, revoked_at, superseded_by))) => SpokeResult::Ok(disclosed_to(
            Some(&payload),
            revoked_at.is_some() || superseded_by.is_some(),
            principal,
        )),
        Ok(None) => SpokeResult::Ok(false),
        Err(error) => internal(format!(
            "the document disclosure record could not be read: {error}"
        )),
    }
}

/// The requested ids of one collection that a live, disclosed record admits to `principal`.
///
/// One statement for the whole list: a source batch costs one read, not one per source. The
/// answer names only the ids whose own disclosure record admits `principal`; a missing, retired,
/// undecodable or other-viewpoint record is simply absent, exactly as that id answers the one
/// absence on its history read. Nothing about a hidden row's content or existence crosses here.
pub async fn disclosed_entries_in(
    transaction: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_ids: &[&str],
    principal: &str,
) -> SpokeResult<BTreeSet<String>> {
    if entry_ids.is_empty() {
        return SpokeResult::Ok(BTreeSet::new());
    }
    let mut builder = QueryBuilder::<Sqlite>::new(
        "SELECT entry_id, payload, revoked_at, superseded_by FROM knowledge_entries \
         WHERE collection = ",
    );
    builder.push_bind(collection);
    builder.push(" AND entry_id IN (");
    let mut ids = builder.separated(", ");
    for entry_id in entry_ids {
        ids.push_bind(*entry_id);
    }
    ids.push_unseparated(")");
    let rows: Result<Vec<DisclosedRow>, sqlx::Error> =
        builder.build_query_as().fetch_all(&mut **transaction).await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => {
            return internal(format!(
                "the document disclosure records could not be read: {error}"
            ))
        }
    };
    let mut admitted = BTreeSet::new();
    for (entry_id, payload, revoked_at, superseded_by) in rows {
        if disclosed_to(
            Some(payload.as_str()),
            revoked_at.is_some() || superseded_by.is_some(),
            principal,
        ) {
            admitted.insert(entry_id);
        }
    }
    SpokeResult::Ok(admitted)
}

/// The disclosed head of one projected document, on the caller's transaction: `None` when the
/// document is absent, carries no disclosure record, is retired, or is not disclosed to
/// `principal`. The hydration and release checks read it through the same rule
/// [`candidate_versions_in`] applies before ranking.
pub async fn disclosed_head_in(
    transaction: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    principal: &str,
) -> SpokeResult<Option<u64>> {
    disclosed_head_on(transaction, collection, entry_id, principal).await
}

async fn disclosed_head_on(
    conn: &mut SqliteConnection,
    collection: &str,
    entry_id: &str,
    principal: &str,
) -> SpokeResult<Option<u64>> {
    use sqlx::Row;

    let row = match sqlx::query(
        "SELECT d.version, e.payload, \
                CASE WHEN e.payload IS NOT NULL \
                      AND (e.revoked_at IS NOT NULL OR e.superseded_by IS NOT NULL) \
                     THEN 1 ELSE 0 END AS retired \
         FROM documents d \
         LEFT JOIN knowledge_entries e \
           ON e.collection = d.collection AND e.entry_id = d.entry_id \
         WHERE d.collection = ? AND d.entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut *conn)
    .await
    {
        Ok(row) => row,
        Err(error) => {
            return internal(format!("the document head could not be read: {error}"));
        }
    };
    let Some(row) = row else {
        return SpokeResult::Ok(None);
    };
    let payload: Option<String> = row.get("payload");
    let retired: i64 = row.get("retired");
    if !disclosed_to(payload.as_deref(), retired != 0, principal) {
        return SpokeResult::Ok(None);
    }
    let version: i64 = row.get("version");
    SpokeResult::Ok(Some(version.max(0) as u64))
}

/// One collection's live document count as `principal` currently sees it.
///
/// Each committed document has one metadata row independent of its ranked projection. Stream
/// those rows without loading source text and apply the same disclosure rule as source admission:
/// an undecodable entry proves no visibility. A failed storage read refuses the whole count.
pub async fn document_count_in(
    transaction: &mut Transaction<'_, Sqlite>,
    collection: &str,
    principal: &str,
) -> SpokeResult<u64> {
    let mut rows = sqlx::query_scalar::<_, String>(
        "SELECT payload FROM knowledge_entries \
         WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
           AND json_extract(payload, '$.entry_type') = ?",
    )
    .bind(collection)
    .bind(DOCUMENT_ENTRY_TYPE)
    .fetch(&mut **transaction);
    let mut count = 0;
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let Ok(payload) = row else {
            return storage_unavailable();
        };
        if disclosed_to(Some(&payload), false, principal) {
            count += 1;
        }
    }
    SpokeResult::Ok(count)
}

#[cfg(test)]
mod tests {
    /// Holds the store's one connection for the fixture statements that run on it.
    async fn hold(store: &MindStore) -> crate::ConnectionLease {
        store
            .connection()
            .acquire()
            .await
            .expect("the store's connection")
    }

    /// The admitted read set as a test reads it: one transaction, discarded after the read.
    async fn admitted_read_set(
        connection: &ConnectionHandle,
        mind: &str,
    ) -> SpokeResult<Vec<String>> {
        let mut lease = connection.acquire().await.expect("the store's connection");
        let mut tx = lease.begin().await.expect("a transaction");
        let result = admitted_collections_in(&mut tx, mind).await;
        let _ = tx.rollback().await;
        result
    }

    /// The candidate set as a test reads it: one transaction, discarded after the read.
    async fn candidate_read_set(
        connection: &ConnectionHandle,
        collections: &[String],
        principal: &str,
    ) -> SpokeResult<Vec<mindcore_spi::knowledge::DocumentVersion>> {
        let mut lease = connection.acquire().await.expect("the store's connection");
        let mut tx = lease.begin().await.expect("a transaction");
        let result = candidate_versions_in(&mut tx, collections, principal).await;
        let _ = tx.rollback().await;
        result
    }

    use std::collections::HashMap;
    use std::num::NonZeroU64;
    use std::time::Duration;

    use mindcore_base::cognition::CARRIER_NAMESPACE;
    use serde_json::{json, Value};
    use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
    use tempfile::TempDir;
    use tokio::sync::mpsc;
    use tokio::time::timeout;

    use super::*;
    use sqlx::sqlite::SqliteConnectOptions;
    use sqlx::ConnectOptions as _;
    use sqlx::Connection as _;

    fn scope_of(scope_id: &str) -> Scope {
        serde_json::from_value(json!({ "scope_id": scope_id })).expect("scope JSON matches schema")
    }

    fn scope_with_extensions(extensions: Value) -> Scope {
        serde_json::from_value(json!({ "scope_id": "spc_wren", "extensions": extensions }))
            .expect("scope JSON matches schema")
    }

    fn assert_refused(scope: &Scope, label: &str) {
        match validate_admission_scope(scope) {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}");
                assert!(reject.details.is_none(), "{label}");
            }
            SpokeResult::Ok(()) => panic!("{label} is refused"),
        }
    }

    /// A binding as `bind_caller` writes it, as raw JSON so a test can add or drop a member.
    fn binding(principal: &str, tenant: &str, session: &str) -> Value {
        json!({ "principal": principal, "tenant": tenant, "session": session })
    }

    /// The binding owns its shape: one namespace, three members, plain data, and a read that
    /// answers exactly what was written.
    #[test]
    fn the_caller_binding_round_trips_and_validate_admission_scope_admits_it() {
        let mut scope = scope_of("spc_wren");
        assert_eq!(bound_caller(&scope), None, "an unbound scope has no caller");
        assert_eq!(bound_tenant(&scope), None, "an unbound scope has no tenant");
        assert!(
            matches!(validate_admission_scope(&scope), SpokeResult::Ok(())),
            "an absent extensions map is admitted"
        );

        bind_caller(&mut scope, "p_wren", "acme", "1733020800000000000-4");
        assert_eq!(bound_caller(&scope), Some("p_wren"));
        assert_eq!(bound_tenant(&scope), Some("acme"));
        let extensions = scope
            .extensions
            .as_ref()
            .expect("the binding is an extension");
        assert_eq!(
            extensions
                .keys()
                .map(|key| key.as_str())
                .collect::<Vec<_>>(),
            vec![CALLER_NAMESPACE],
            "the binding writes exactly one namespace"
        );
        assert_eq!(
            extensions.0[&caller_key()].len(),
            3,
            "the binding writes all three members together"
        );
        assert!(
            matches!(validate_admission_scope(&scope), SpokeResult::Ok(())),
            "the caller namespace is the one extension namespace the face admits"
        );

        let mut blank = scope_of("spc_wren");
        bind_caller(&mut blank, "", "acme", "1-0");
        assert_eq!(bound_caller(&blank), None, "an empty id is no binding");
    }

    /// The accepted extension surface is the binding's exact shape: an empty map, a second
    /// namespace, a missing or extra member, and any member that is not a non-empty string are all
    /// refused — including a tenant smuggled in another namespace beside the binding.
    #[test]
    fn validate_admission_scope_admits_only_the_exact_caller_binding() {
        for (label, extensions) in [
            ("a present but empty extensions map", json!({})),
            ("a foreign namespace", json!({ "toy_world": {} })),
            (
                "a foreign namespace beside the binding",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "toy_world": {}
                }),
            ),
            (
                "a smuggled tenant namespace beside the binding",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore_tenant": { "tenant": "globex" }
                }),
            ),
            (
                "the caller namespace without its members",
                json!({ "mindcore_caller": {} }),
            ),
            (
                "the binding with no tenant",
                json!({ "mindcore_caller": { "principal": "p_wren", "session": "1-0" } }),
            ),
            (
                "the binding with no session",
                json!({ "mindcore_caller": { "principal": "p_wren", "tenant": "acme" } }),
            ),
            (
                "the binding with no principal",
                json!({ "mindcore_caller": { "tenant": "acme", "session": "1-0" } }),
            ),
            (
                "an extra member inside the caller namespace",
                json!({
                    "mindcore_caller": {
                        "principal": "p_wren",
                        "tenant": "acme",
                        "session": "1-0",
                        "unsupported_selection": true
                    }
                }),
            ),
            (
                "a non-string principal",
                json!({ "mindcore_caller": { "principal": 7, "tenant": "acme", "session": "1-0" } }),
            ),
            (
                "an empty principal",
                json!({ "mindcore_caller": binding("", "acme", "1-0") }),
            ),
            (
                "an empty tenant",
                json!({ "mindcore_caller": binding("p_wren", "", "1-0") }),
            ),
            (
                "an empty session",
                json!({ "mindcore_caller": binding("p_wren", "acme", "") }),
            ),
            (
                "an unknown member inside the carrier namespace",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore": { "view_levels": ["l0"], "filters": {} }
                }),
            ),
            (
                "a carrier layer that is not a string",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore": { "view_levels": [0] }
                }),
            ),
            (
                "a carrier handle that is not an object",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore": { "span_handles": ["one"] }
                }),
            ),
            (
                "a carrier document reference without its entry id",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore": { "document_ref": { "collection": "shared:design" } }
                }),
            ),
            (
                "a carrier document reference with an empty collection",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore": {
                        "document_ref": { "collection": "", "entry_id": "spec.brief" }
                    }
                }),
            ),
        ] {
            assert_refused(&scope_with_extensions(extensions), label);
        }

        assert!(
            matches!(
                validate_admission_scope(&scope_with_extensions(
                    json!({ "mindcore_caller": binding("p_wren", "acme", "1-0") })
                )),
                SpokeResult::Ok(())
            ),
            "the binding's own shape is admitted"
        );
        assert!(
            matches!(
                validate_admission_scope(&scope_with_extensions(json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore": {
                        "view_levels": ["l0", "l1"],
                        "span_handles": [],
                        "document_ref": { "collection": "shared:design", "entry_id": "spec.brief" }
                    }
                }))),
                SpokeResult::Ok(())
            ),
            "the one product namespace is admitted beside the binding"
        );
    }

    /// The principal carries the tenant its face selects: the host's own namespace is the only
    /// place a tenant comes from, and a bare principal names none.
    #[test]
    fn a_principal_carries_the_tenant_its_faces_select() {
        let bare: Principal = serde_json::from_value(json!({
            "principal_id": "p_wren",
            "extensions": {}
        }))
        .expect("principal JSON matches schema");
        assert_eq!(principal_tenant(&bare), None);

        let carried: Principal = serde_json::from_value(json!({
            "principal_id": "p_wren",
            "extensions": { "mindcore": { "tenant": "acme" } }
        }))
        .expect("principal JSON matches schema");
        assert_eq!(principal_tenant(&carried), Some("acme"));

        let blank: Principal = serde_json::from_value(json!({
            "principal_id": "p_wren",
            "extensions": { "mindcore": { "tenant": "" } }
        }))
        .expect("principal JSON matches schema");
        assert_eq!(principal_tenant(&blank), None, "a blank tenant names none");
    }

    /// The cognition, timeline and fork selections stay refused even though one extension
    /// namespace is now admitted.
    #[test]
    fn validate_admission_scope_still_refuses_every_other_selection() {
        for selection in [
            json!({ "cognition": { "view": "recorded_at", "filter": {} } }),
            json!({ "timeline_event_ids": ["tl_one"] }),
            json!({ "timeline_scale": "day" }),
            json!({ "fork_id": "fork_one" }),
        ] {
            let mut scope = scope_of("spc_wren");
            bind_caller(&mut scope, "p_wren", "acme", "1-0");
            let mut value = serde_json::to_value(&scope).expect("scope serializes");
            value
                .as_object_mut()
                .expect("scope object")
                .extend(selection.as_object().expect("selection object").clone());
            let scope: Scope = serde_json::from_value(value).expect("scope JSON matches schema");
            assert_refused(&scope, &selection.to_string());
        }
    }

    /// A forged tenant never selects an authority: a declared namespace or an extra member beside
    /// the binding is `INVALID_INPUT` before a statement, and the op answers the same on a scope
    /// whose tenant it could not read. Nothing is created in either tenant.
    #[tokio::test]
    async fn a_forged_tenant_namespace_is_refused_and_changes_no_tenant() {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let routed = RoutedKnowledgeStore::new(Arc::clone(&authorities));

        for (label, extensions) in [
            (
                "a smuggled tenant namespace beside the binding",
                json!({
                    "mindcore_caller": binding("p_wren", "acme", "1-0"),
                    "mindcore_tenant": { "tenant": "globex" }
                }),
            ),
            (
                "a second tenant member inside the binding",
                json!({
                    "mindcore_caller": {
                        "principal": "p_wren",
                        "tenant": "acme",
                        "session": "1-0",
                        "tenant_override": "globex"
                    }
                }),
            ),
        ] {
            let scope = scope_with_extensions(extensions);
            match validate_admission_scope(&scope) {
                SpokeResult::Reject(reject) => {
                    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{label}")
                }
                SpokeResult::Ok(()) => panic!("{label} is refused"),
            }
            match routed.get_scoped_knowledge_entry(&scope, "ke_forged").await {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::InvalidInput,
                    "{label} is refused before a statement: {reject:?}"
                ),
                SpokeResult::Ok(entry) => panic!("{label} served {entry:?}"),
            }
        }

        for tenant in ["acme", "globex"] {
            let db = match authorities.for_tenant(tenant).await {
                SpokeResult::Ok(db) => db,
                SpokeResult::Reject(reject) => panic!("{tenant}: {reject:?}"),
            };
            let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries")
                .fetch_one(&mut *db.connection.acquire().await.expect("a lease"))
                .await
                .expect("count the tenant's rows");
            assert_eq!(rows, 0, "tenant {tenant} holds no row the forgery wrote");
        }
    }

    /// A scope whose binding carries no tenant names no authority: every op refuses it, and no
    /// tenant is opened for it.
    #[tokio::test]
    async fn a_scope_without_a_tenant_is_not_authorized() {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(authorities) => authorities,
                SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
            },
        );
        let routed = RoutedKnowledgeStore::new(Arc::clone(&authorities));
        let unbound = scope_of("spc_wren");

        let got = routed
            .get_scoped_knowledge_entry(&unbound, "ke_absent")
            .await;
        match got {
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::NotAuthorized,
                "an unbound get: {reject:?}"
            ),
            SpokeResult::Ok(entry) => panic!("an unbound get served {}", entry.entry_id),
        }
        let listed = routed.list_scoped_knowledge_entries(&unbound).await;
        match listed {
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::NotAuthorized,
                "an unbound list: {reject:?}"
            ),
            SpokeResult::Ok(entries) => panic!("an unbound list served {} entries", entries.len()),
        }
        assert!(
            matches!(authorities.tenant_names(), SpokeResult::Ok(names) if names.is_empty()),
            "no tenant directory was created for a scope that names none"
        );
    }

    fn plain_carrier(entry_id: &str) -> KnowledgeEntry {
        KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} name"))
                .expect("non-empty canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_string(),
            entry_type: "character".to_string(),
            extensions: HashMap::new(),
            modules: HashMap::new(),
            owner: None,
            revision: Some(1),
            schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
            source_anchor: None,
            status: "confirmed".to_string(),
            updated_at: None,
        }
    }

    fn cognition_carrier(entry_id: &str) -> KnowledgeEntry {
        let mut entry = plain_carrier(entry_id);
        entry.modules.insert(
            KnowledgeEntryModulesKey::try_from("cognition").expect("valid module key"),
            KnowledgeEntryModulesValue::from(
                json!({"records": [], "world_facts": [], "extensions": {}})
                    .as_object()
                    .expect("module fixture is an object")
                    .clone(),
            ),
        );
        entry
    }

    fn belief(record_id: &str) -> Value {
        json!({
            "kind": "belief",
            "order": 1,
            "record_id": record_id,
            "holder": {
                "kind": "knowledge_entry",
                "id": "ke_wren",
                "namespace": CARRIER_NAMESPACE,
            },
            "target": {
                "carrier": {
                    "kind": "knowledge_entry",
                    "id": "ke_shared_north_gate",
                    "namespace": CARRIER_NAMESPACE,
                },
                "target_id": "prop_north_gate_closed",
                "kind": "proposition",
            },
            "assessor": {
                "kind": "knowledge_entry",
                "id": "ke_wren",
                "namespace": CARRIER_NAMESPACE,
            },
            "assessor_role": "holder_self_report",
            "basis": {
                "kind": "evidence",
                "evidence": [{
                    "kind": "memory_record",
                    "id": "mem_hearsay",
                    "namespace": CARRIER_NAMESPACE,
                }],
            },
            "assessment_context": {"context_id": "ctx_dusk_at_the_gate"},
            "effective_at": "2026-11-19T18:00:00Z",
            "assessed_at": "2026-11-19T18:05:00Z",
            "view": "current",
            "q": {
                "value": 0.4,
                "assertion": "belief_attribution",
                "method": "single_self_report",
                "calibration": "uncalibrated",
            },
            "extensions": {},
        })
    }

    fn module_of(entry: &KnowledgeEntry) -> Value {
        serde_json::to_value(&entry.modules).expect("modules serialize")["cognition"].clone()
    }

    fn record_ids(entry: &KnowledgeEntry) -> Vec<String> {
        let module = module_of(entry);
        module["records"]
            .as_array()
            .map(|records| {
                records
                    .iter()
                    .filter_map(|record| {
                        record
                            .get("record_id")
                            .and_then(Value::as_str)
                            .map(str::to_string)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => {
                panic!("{context}: unexpectedly rejected with {reject:?}")
            }
        }
    }

    /// A second, test-owned connection on the same file: the test commits while the store reads.
    async fn second_connection(path: &std::path::Path) -> SqliteConnection {
        SqliteConnectOptions::new()
            .filename(path)
            .foreign_keys(true)
            .connect()
            .await
            .expect("open second connection")
    }

    async fn wait_for_seam(test_rx: &mut mpsc::UnboundedReceiver<&'static str>) {
        let signal = timeout(Duration::from_secs(10), test_rx.recv())
            .await
            .expect("projection did not reach the seam in time");
        assert_eq!(signal, Some("at_records_seam"));
    }

    /// Regression for the task-2 review Critical: the full-DTO port reads ran the
    /// carrier payload statement and the records statement as two autocommit
    /// queries, so an append committed between them paired an older carrier
    /// revision with records it never had — a DTO that never existed.
    ///
    /// Construction: the seam suspends each projection exactly between its two
    /// statements, and a second connection commits an append in that window. Every
    /// asserted DTO must be a state that actually existed: revision `r` of
    /// `ke_wren` pairs with exactly the `r - 1` records appended before it.
    #[tokio::test]
    async fn full_dto_reads_project_one_snapshot_across_a_concurrent_append() {
        let temp = TempDir::new().expect("temp dir");
        let path = temp.path().join("mindcore.db");
        let store = MindStore::open(&path).await.expect("open store");
        let port = store.knowledge(KnowledgeScope::new("wren"));
        let mut second = second_connection(&path).await;

        expect_ok(
            port.write_carrier_entry(cognition_carrier("ke_wren"), None)
                .await,
            "create cognition carrier",
        );
        expect_ok(
            port.write_carrier_entry(plain_carrier("ke_abel"), None)
                .await,
            "create module-less carrier",
        );

        let (hook_to_test, mut test_rx) = mpsc::unbounded_channel();
        let (test_to_hook, hook_rx) = mpsc::unbounded_channel();
        store.seam.install(hook_to_test, hook_rx);
        let read_port = store.knowledge(KnowledgeScope::new("wren"));
        let reader = tokio::spawn(async move { read_port.get_knowledge_entry("ke_wren").await });
        wait_for_seam(&mut test_rx).await;

        let mut tx = second
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin append");
        let assigned = expect_ok(
            append_cognition(&mut tx, "wren", "ke_wren", 1, &belief("cog_hearsay")).await,
            "concurrent append",
        );
        assert_eq!(assigned, 2);
        tx.commit().await.expect("commit append");
        test_to_hook.send("appended").expect("reader alive");

        let dto = expect_ok(
            timeout(Duration::from_secs(10), reader)
                .await
                .expect("entry read did not finish in time")
                .expect("reader task"),
            "full DTO read",
        );
        assert_eq!(dto.revision, Some(1));
        assert!(
            record_ids(&dto).is_empty(),
            "revision 1's snapshot has no records, got {:?}",
            record_ids(&dto)
        );

        let fresh = expect_ok(port.get_knowledge_entry("ke_wren").await, "fresh read");
        assert_eq!(fresh.revision, Some(2));
        assert_eq!(record_ids(&fresh), vec!["cog_hearsay"]);

        let (hook_to_test, mut test_rx) = mpsc::unbounded_channel();
        let (test_to_hook, hook_rx) = mpsc::unbounded_channel();
        store.seam.install(hook_to_test, hook_rx);
        let list_port = store.knowledge(KnowledgeScope::new("wren"));
        let reader = tokio::spawn(async move { list_port.list_entries().await });
        wait_for_seam(&mut test_rx).await;

        let mut tx = second
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin append");
        let assigned = expect_ok(
            append_cognition(&mut tx, "wren", "ke_wren", 2, &belief("cog_newer")).await,
            "second concurrent append",
        );
        assert_eq!(assigned, 3);
        tx.commit().await.expect("commit append");
        test_to_hook.send("appended").expect("reader alive");

        let listed = expect_ok(
            timeout(Duration::from_secs(10), reader)
                .await
                .expect("listing did not finish in time")
                .expect("reader task"),
            "listing",
        );
        assert_eq!(listed.len(), 2);
        let abel = listed
            .iter()
            .find(|entry| entry.entry_id == "ke_abel")
            .expect("abel listed");
        assert!(
            module_of(abel).get("records").is_none(),
            "absent module stays absent"
        );
        let wren = listed
            .iter()
            .find(|entry| entry.entry_id == "ke_wren")
            .expect("wren listed");
        assert_eq!(wren.revision, Some(2));
        assert_eq!(
            record_ids(wren),
            vec!["cog_hearsay"],
            "wren's records must come from its own snapshot"
        );

        let fresh = expect_ok(port.get_knowledge_entry("ke_wren").await, "fresh read");
        assert_eq!(fresh.revision, Some(3));
        assert_eq!(record_ids(&fresh), vec!["cog_hearsay", "cog_newer"]);

        second.close().await.expect("close the second connection");
        store.close().await;
    }

    /// The seam belongs to one store rather than the process: a hydration running on
    /// another store can never consume it, so the interleave test always attaches to its
    /// own reader even when the test binary runs other reads concurrently.
    #[tokio::test]
    async fn the_snapshot_seam_belongs_to_its_own_store() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("seam.db"))
            .await
            .expect("open store");
        let other = MindStore::open(&temp.path().join("other.db"))
            .await
            .expect("open other store");
        expect_ok(
            store
                .knowledge(KnowledgeScope::new("wren"))
                .write_carrier_entry(cognition_carrier("ke_wren"), None)
                .await,
            "create the seam store's carrier",
        );
        expect_ok(
            other
                .knowledge(KnowledgeScope::new("wren"))
                .write_carrier_entry(cognition_carrier("ke_wren"), None)
                .await,
            "create the other store's carrier",
        );

        let (hook_to_test, mut test_rx) = mpsc::unbounded_channel();
        let (test_to_hook, hook_rx) = mpsc::unbounded_channel();
        store.seam.install(hook_to_test, hook_rx);

        let other_port = other.knowledge(KnowledgeScope::new("wren"));
        let dto = timeout(
            Duration::from_secs(10),
            other_port.get_knowledge_entry("ke_wren"),
        )
        .await
        .expect("another store's read suspended on this store's seam");
        expect_ok(dto, "other store read");

        let read_port = store.knowledge(KnowledgeScope::new("wren"));
        let reader = tokio::spawn(async move { read_port.get_knowledge_entry("ke_wren").await });
        wait_for_seam(&mut test_rx).await;
        test_to_hook.send("release").expect("reader alive");
        expect_ok(
            timeout(Duration::from_secs(10), reader)
                .await
                .expect("seam store read did not finish in time")
                .expect("reader task"),
            "seam store read",
        );

        other.close().await;
        store.close().await;
    }

    /// The admitted read set names the Mind's registered collection and only the shared
    /// containers a row grants: no row, no shared read; an unregistered Mind reads no primary.
    #[tokio::test]
    async fn admitted_collections_names_the_minds_collection_and_only_explicit_shared_rows() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("mindcore.db"))
            .await
            .expect("a migrated store");
        let connection = store.connection();
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            match crate::minds::create(
                &mut tx,
                &crate::minds::CreateMind {
                    mind_id: Some(mindcore_base::ids::MindId::new("spc_wren")),
                    display_name: None,
                    owner: mindcore_base::boundary::CallerId::new("p_wren"),
                },
            )
            .await
            {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => panic!("seed the mind: {reject:?}"),
            }
            tx.commit().await.expect("commit mind");
        }
        sqlx::query("INSERT INTO shared_collection_access (collection, space_id) VALUES ('shared:design', 'spc_wren')")
            .execute(&mut *hold(&store).await)
            .await
            .expect("seed shared row");

        let admitted = expect_ok(
            admitted_read_set(&connection, "spc_wren").await,
            "the registered Mind's read set",
        );
        assert_eq!(
            admitted,
            vec![
                crate::minds::knowledge_collection_of(&mindcore_base::ids::MindId::new("spc_wren")),
                "shared:design".to_owned()
            ],
            "the primary collection sorts before the granted shared container"
        );
        assert!(
            expect_ok(
                admitted_read_set(&connection, "spc_other").await,
                "another Mind's read set"
            )
            .is_empty(),
            "a Mind with no registry row and no shared row admits nothing"
        );
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM shared_collection_access")
            .fetch_one(&mut *hold(&store).await)
            .await
            .expect("count rows");
        assert_eq!(rows, 1, "a Mind with no shared row grants no container");

        // A stale shared row for a space nobody registered grants nothing: the registry row is
        // the precondition, so a leftover row cannot admit an unregistered Mind.
        sqlx::query(
            "INSERT INTO shared_collection_access (collection, space_id) \
             VALUES ('shared:stale', 'spc_ghost')",
        )
        .execute(&mut *hold(&store).await)
        .await
        .expect("seed a stale shared row");
        assert!(
            expect_ok(
                admitted_read_set(&connection, "spc_ghost").await,
                "the unregistered Mind's read set"
            )
            .is_empty(),
            "a shared row alone admits no unregistered Mind"
        );

        store.close().await;
    }

    /// The candidate set names every projected head the caller may see in the named collections,
    /// and nothing from a collection outside the set. Admission runs through the document's own
    /// disclosure record: a missing row is absent-like, `owner-private` hides it from every other
    /// viewpoint, and a retired row hides it from everyone — before ranking ever sees it.
    #[tokio::test]
    async fn candidate_versions_names_every_disclosed_head_in_the_named_collections() {
        use spoke_schemas::knowledge_entry::{KnowledgeEntryDisclosure, KnowledgeEntryOwner};
        use std::str::FromStr;

        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("mindcore.db"))
            .await
            .expect("a migrated store");
        let connection = store.connection();
        for (collection, entry_id) in [
            ("mind:spc_wren", "spec.rules"),
            ("mind:spc_wren", "spec.policy"),
            ("shared:design", "spec.brief"),
        ] {
            sqlx::query("INSERT INTO documents (collection, entry_id, path, version, commit_sha, compiler, section_count, span_digest) VALUES (?, ?, ?, 3, ?, 'canonical-knowledge/2', 0, ?)")
                .bind(collection)
                .bind(entry_id)
                .bind(entry_id)
                .bind("a".repeat(40))
                .bind("b".repeat(32))
                .execute(&mut *hold(&store).await)
                .await
                .expect("seed document row");
        }
        let collections = ["mind:spc_wren".to_owned(), "shared:design".to_owned()];
        let named = |candidates: Vec<mindcore_spi::knowledge::DocumentVersion>| {
            candidates
                .into_iter()
                .map(|candidate| {
                    (
                        candidate.document.collection,
                        candidate.document.entry_id,
                        candidate.version,
                    )
                })
                .collect::<Vec<_>>()
        };
        let plain = |entry_id: &str| KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                .expect("a name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_owned(),
            entry_type: "spec".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: Some(KnowledgeEntryOwner::try_from("p_wren").expect("a non-empty owner")),
            revision: None,
            schema_version: NonZeroU64::new(1).expect("non-zero schema"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let seed_entry = async |collection: &str, entry: KnowledgeEntry| {
            sqlx::query(
                "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, \
                 created_at, updated_at) VALUES (?, ?, 1, ?, ?, ?)",
            )
            .bind(collection)
            .bind(&entry.entry_id)
            .bind(serde_json::to_string(&entry).expect("the entry payload"))
            .bind("2026-12-03T00:00:00.000Z")
            .bind("2026-12-03T00:00:00.000Z")
            .execute(&mut *hold(&store).await)
            .await
            .expect("seed the entry row");
        };
        seed_entry("mind:spc_wren", plain("spec.rules")).await;
        seed_entry("mind:spc_wren", plain("spec.policy")).await;

        // A projected document with no disclosure record proves nothing: it is not admitted, and
        // neither its head nor its hydration can be reached.
        assert_eq!(
            named(expect_ok(
                candidate_read_set(&connection, &collections, "p_reader").await,
                "the candidate set"
            )),
            vec![
                ("mind:spc_wren".to_owned(), "spec.policy".to_owned(), 3),
                ("mind:spc_wren".to_owned(), "spec.rules".to_owned(), 3),
            ],
            "a document with no entry row is absent-like, not admitted by its collection"
        );
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            assert_eq!(
                expect_ok(
                    disclosed_head_in(&mut tx, "shared:design", "spec.brief", "p_reader").await,
                    "a rowless document's head"
                ),
                None,
                "a missing disclosure record discloses nothing"
            );
            tx.rollback().await.expect("rollback");
        }

        // The same container, one child owner-private to another principal.
        let mut private = plain("spec.brief");
        private.disclosure =
            Some(KnowledgeEntryDisclosure::from_str("owner-private").expect("a disclosure"));
        seed_entry("shared:design", private).await;

        assert_eq!(
            named(expect_ok(
                candidate_read_set(&connection, &collections, "p_reader").await,
                "another principal's candidate set"
            )),
            vec![
                ("mind:spc_wren".to_owned(), "spec.policy".to_owned(), 3),
                ("mind:spc_wren".to_owned(), "spec.rules".to_owned(), 3),
            ],
            "a private child is not in another principal's candidate set"
        );
        assert_eq!(
            named(expect_ok(
                candidate_read_set(&connection, &collections, "p_wren").await,
                "the owner's candidate set"
            ))
            .len(),
            3,
            "the owner still ranks the private child"
        );
        for (principal, expected) in [("p_wren", Some(3u64)), ("p_reader", None)] {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            let head = expect_ok(
                disclosed_head_in(&mut tx, "shared:design", "spec.brief", principal).await,
                "the disclosed head",
            );
            tx.rollback().await.expect("rollback");
            assert_eq!(head, expected, "{principal}'s hydration decision");
        }

        // A retired row hides the document from its owner too.
        sqlx::query("UPDATE knowledge_entries SET revoked_at = ? WHERE entry_id = 'spec.brief'")
            .bind("2026-12-03T12:00:00.000Z")
            .execute(&mut *hold(&store).await)
            .await
            .expect("revoke the row");
        assert_eq!(
            named(expect_ok(
                candidate_read_set(&connection, &collections, "p_wren").await,
                "the owner's set after revocation"
            ))
            .len(),
            2,
            "a revoked entry row removes the document from its owner's set"
        );
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            assert_eq!(
                expect_ok(
                    disclosed_head_in(&mut tx, "shared:design", "spec.brief", "p_wren").await,
                    "a revoked row's head"
                ),
                None,
                "a revoked row discloses nothing"
            );
            tx.rollback().await.expect("rollback");
        }

        store.close().await;
    }

    // ── Keyset pagination ──

    /// `rows` live non-document entries of collection `wren`, written in one transaction.
    async fn page_fixture(rows: u32, entry_type: &str) -> (TempDir, MindStore) {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("page.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        for index in 0..rows {
            let mut entry = plain_carrier(&format!("ke_{index:04}"));
            entry.entry_type = entry_type.to_string();
            expect_ok(
                write_entry(&mut tx, "wren", entry, None).await,
                "seed a page row",
            );
        }
        tx.commit().await.expect("commit");
        (temp, store)
    }

    async fn page(
        store: &MindStore,
        scope: &Scope,
        principal: &str,
        space: &str,
        collection: &str,
        limit: usize,
        after: Option<&str>,
    ) -> SpokeResult<KnowledgeEntryPage> {
        let mut lease = hold(store).await;
        let mut tx = lease.begin().await.expect("begin");
        let page = knowledge_entry_page(
            &mut tx,
            &KnowledgePageQuery {
                collection,
                principal_id: principal,
                space_id: space,
                scope,
                limit,
                after,
                grant_revisions: &[],
            },
        )
        .await;
        let _ = tx.rollback().await;
        page
    }

    /// S04-AC3: a 513+ entry collection is navigated exactly once, in `entry_id` order, with no
    /// duplicate and no skipped id — and the bounded list beside it keeps its own refusal.
    #[tokio::test]
    async fn knowledge_list_page_visits_every_row_once_past_the_list_bound() {
        let (_temp, store) = page_fixture(513, "character").await;
        let scope = scope_of("wren");
        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        // 513 rows at 200 a page: four pages. A stalled walk must fail here, not before the
        // exact-once assertion below.
        let mut ended = false;
        for _ in 0..4 {
            let page = expect_ok(
                page(
                    &store,
                    &scope,
                    "p_wren",
                    "spc_wren",
                    "wren",
                    200,
                    after.as_deref(),
                )
                .await,
                "a page",
            );
            assert!(page.entries.len() <= 200, "a page never exceeds its limit");
            seen.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
            match page.next_cursor {
                Some(cursor) => {
                    assert_eq!(page.entries.len(), 200, "a continued page is a full page");
                    assert_ne!(
                        after.as_deref(),
                        Some(cursor.as_str()),
                        "the cursor advances"
                    );
                    after = Some(cursor);
                }
                None => {
                    ended = true;
                    break;
                }
            }
        }
        assert!(ended, "the walk ends within its page bound");
        let expected: Vec<String> = (0..513).map(|index| format!("ke_{index:04}")).collect();
        assert_eq!(
            seen, expected,
            "every visible row exactly once, in entry_id order"
        );

        // The bounded list is untouched: the same collection still refuses above the bound.
        let listed = store
            .knowledge(KnowledgeScope::new("wren"))
            .list_entries()
            .await;
        match listed {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::InternalError);
                assert_eq!(
                    reject
                        .details
                        .as_ref()
                        .and_then(|details| details.get("reason"))
                        .and_then(Value::as_str),
                    Some(OVER_CAPACITY_REASON)
                );
            }
            SpokeResult::Ok(_) => panic!("the bounded list still refuses past its bound"),
        }
    }

    /// The pin folds exactly the digest a page's cursor carries: one walk, one definition, so a
    /// `kp1.` cursor minted by `knowledge_entry_page` continues a recall and vice versa.
    #[tokio::test]
    async fn knowledge_entry_page_and_the_recall_pin_fold_one_digest() {
        let (_temp, store) = page_fixture(513, "character").await;
        let scope = scope_of("wren");
        let first = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 200, None).await,
            "the first page",
        );
        let cursor = first.next_cursor.clone().expect("the walk continues");

        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: Some(&cursor),
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "the pin",
        );
        // The release re-reads the sequence and folds the same digest, packing into the budget.
        let released = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 200,
                    after_entry_id: pinned.after_entry_id.as_deref(),
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "the release",
        );
        let _ = tx.rollback().await;
        drop(lease);

        assert_eq!(
            expect_ok(decode_page_cursor(&cursor), "the page's cursor").snapshot_digest,
            pinned.snapshot_digest,
            "a page cursor and a pin bind one digest"
        );
        assert_eq!(
            released.snapshot_digest, pinned.snapshot_digest,
            "the release folds the digest it pinned"
        );
        assert_eq!(pinned.after_entry_id.as_deref(), Some("ke_0199"));
        let packed: Vec<&str> = released
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        let expected: Vec<String> = (200..513).map(|index| format!("ke_{index:04}")).collect();
        assert_eq!(
            packed,
            expected.iter().map(String::as_str).collect::<Vec<_>>(),
            "the release packs the admitted sequence after the pinned row"
        );
        // A budget that fits one row packs one row and charges its bytes.
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let one = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 7,
                    after_entry_id: None,
                    budget: 300,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "a bounded release",
        );
        let _ = tx.rollback().await;
        assert!(one.entries.len() < 513, "the budget cuts the pack");
        assert!(
            one.tokens_used <= 300,
            "the pack never exceeds its budget: {}",
            one.tokens_used
        );
    }

    /// AC-1.1: a large registered cognition carrier beside fact entries is excluded from the
    /// recall release's entries and `tokens_used` under every packing path, while a tight budget
    /// still packs every fact in full and the carrier stays readable through `read_entry`.
    #[tokio::test]
    async fn knowledge_release_excludes_registered_carrier_under_a_tight_budget() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("carrier_budget.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let mut carrier = sized_entry("ke_carrier", 20_000);
        carrier.modules.insert(
            KnowledgeEntryModulesKey::try_from("cognition").expect("module key"),
            KnowledgeEntryModulesValue::from(
                json!({ "records": [], "world_facts": [], "extensions": {} })
                    .as_object()
                    .expect("module object")
                    .clone(),
            ),
        );
        expect_ok(
            write_entry(&mut tx, "wren", carrier, None).await,
            "seed the carrier",
        );
        for (entry_id, name, summary) in [
            (
                "ke_fact_01",
                "canary rollout policy",
                "staged rollout thresholds",
            ),
            (
                "ke_fact_02",
                "rollback trigger",
                "canary rollback conditions",
            ),
            ("ke_fact_03", "service owner", "canary owner on call"),
        ] {
            expect_ok(
                write_entry(
                    &mut tx,
                    "wren",
                    named_summary_entry(entry_id, name, summary, &["canary"]),
                    None,
                )
                .await,
                "seed a fact",
            );
        }
        tx.commit().await.expect("commit seed");
        drop(lease);

        let scope = scope_of("wren");
        let carrier = "ke_carrier";
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "pin",
        );
        // A budget that fits every fact but is far below the carrier's payload.
        let tight_budget = 4_000;
        let plain = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: None,
                    budget: tight_budget,
                    query: None,
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "plain release",
        );
        assert_eq!(plain.snapshot_digest, pinned.snapshot_digest);
        let plain_ids: Vec<&str> = plain
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(
            plain_ids,
            ["ke_fact_01", "ke_fact_02", "ke_fact_03"],
            "every fact packs in full and the carrier never enters the pack"
        );
        let fact_bytes: usize = plain
            .entries
            .iter()
            .map(|entry| expect_ok(serialized_len(entry), "serialized"))
            .sum();
        assert_eq!(
            plain.tokens_used, fact_bytes,
            "the carrier charges no tokens"
        );
        assert!(
            plain.tokens_used <= tight_budget,
            "the pack stays within budget: {}",
            plain.tokens_used
        );

        // Ranked and whitespace-query paths agree on the digest and exclude the carrier too.
        for (query, label) in [
            (Some("canary rollout"), "ranked"),
            (Some("   \t... "), "whitespace"),
        ] {
            let released = expect_ok(
                knowledge_release(
                    &mut tx,
                    &KnowledgeReleaseQuery {
                        collection: "wren",
                        scope: &scope,
                        grant_revisions: &[],
                        page_size: 2,
                        after_entry_id: None,
                        budget: tight_budget,
                        query,
                        exclude_entry_id: Some(carrier),
                    },
                )
                .await,
                label,
            );
            assert_eq!(
                released.snapshot_digest, pinned.snapshot_digest,
                "{label} release folds the pinned digest"
            );
            assert!(
                released
                    .entries
                    .iter()
                    .all(|entry| entry.entry_id != carrier),
                "{label} release never packs the carrier"
            );
            assert!(released.tokens_used <= tight_budget);
        }
        let _ = tx.rollback().await;
        drop(lease);

        // The carrier stays readable, with its cognition module intact.
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let read = expect_ok(
            read_entry(&mut tx, "wren", carrier).await,
            "the carrier stays readable",
        );
        let _ = tx.rollback().await;
        assert_eq!(read.entry_id, carrier);
        assert!(module_of(&read).is_object(), "the carrier keeps its module");
    }

    /// AC-1.1: pin and release fold one snapshot digest (with and without the carrier exclusion)
    /// and a `knowledge_list_page` cursor naming the carrier still continues a recall pack.
    #[tokio::test]
    async fn carrier_exclusion_preserves_pin_release_digest_parity_and_page_cursors() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("carrier_digest.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        for (entry_id, summary) in [
            ("ke_carrier", "the carrier body"),
            ("ke_fact_01", "canary deployment notes"),
            ("ke_fact_02", "canary rollback notes"),
        ] {
            expect_ok(
                write_entry(
                    &mut tx,
                    "wren",
                    named_summary_entry(entry_id, entry_id, summary, &["canary"]),
                    None,
                )
                .await,
                "seed",
            );
        }
        tx.commit().await.expect("commit seed");
        drop(lease);

        let scope = scope_of("wren");
        let carrier = "ke_carrier";
        let first = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 1, None).await,
            "the first page",
        );
        assert_eq!(
            first.entries.first().map(|entry| entry.entry_id.as_str()),
            Some(carrier),
            "the carrier sorts first in this collection"
        );
        let cursor = first.next_cursor.clone().expect("the page continues");

        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: Some(&cursor),
                    grant_revisions: &[],
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "the pin follows a page cursor that names the carrier",
        );
        assert_eq!(pinned.after_entry_id.as_deref(), Some(carrier));
        let pinned_without = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "the pin without exclusion",
        );
        assert_eq!(
            pinned.snapshot_digest, pinned_without.snapshot_digest,
            "snapshot digest semantics are unchanged by the packing exclusion"
        );
        assert_eq!(
            expect_ok(decode_page_cursor(&cursor), "the page cursor").snapshot_digest,
            pinned.snapshot_digest,
            "a page cursor and the recall pin bind one digest"
        );

        let continued = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: pinned.after_entry_id.as_deref(),
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "the release continues after the carrier",
        );
        let ids: Vec<&str> = continued
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(ids, ["ke_fact_01", "ke_fact_02"]);
        assert_eq!(continued.snapshot_digest, pinned.snapshot_digest);
        let _ = tx.rollback().await;
    }

    /// The pin folds the whole admitted sequence without decoding a page or hydrating one: a
    /// regression that observes the two costs the release pays and the pin may not.
    ///
    /// The counts are thread-local and reset by this test alone, so a parallel test in the same
    /// binary cannot move them. A pin that built a page, or that hydrated one to fold the digest,
    /// would fail here while still answering the right digest — which is exactly the shape the
    /// contract forbids.
    #[tokio::test]
    async fn knowledge_entry_page_pin_folds_without_packing_or_hydrating_a_page() {
        let (_temp, store) = page_fixture(513, "character").await;
        let scope = scope_of("wren");
        reset_observed_pages();

        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "the pin",
        );
        let _ = tx.rollback().await;
        assert_eq!(
            observed_pages(),
            (0, 0),
            "the pin decodes, admits and folds one row at a time: no page, no hydration"
        );

        // The release pays both costs, and still folds the digest the pin fixed.
        let mut tx = lease.begin().await.expect("begin");
        let released = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 7,
                    after_entry_id: None,
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "the release",
        );
        let _ = tx.rollback().await;
        let (packed, hydrated) = observed_pages();
        assert!(
            packed >= 513 / 7 && hydrated > 0,
            "the release packs and hydrates bounded pages: {packed} pages, {hydrated} hydrated"
        );
        assert_eq!(
            released.snapshot_digest, pinned.snapshot_digest,
            "the release folds the digest a page and a pin both bind"
        );
        assert_eq!(released.entries.len(), 513, "every admitted row is packed");
    }

    /// The query plan of the continuation page seeks from its predecessor: its detail carries
    /// `entry_id>?`, while the first page's keyset head does not.
    ///
    /// This is the regression for a single `(? IS NULL OR entry_id > ?)` statement, whose OR made
    /// SQLite fall back to the collection prefix alone and re-read the collection on every page.
    #[tokio::test]
    async fn knowledge_entry_page_continuation_seeks_from_its_predecessor() {
        let (_temp, store) = page_fixture(3, "character").await;
        let mut lease = hold(&store).await;
        let head: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "EXPLAIN QUERY PLAN {PAGE_FIRST_SQL}"
        )))
        .bind("wren")
        .bind(7i64)
        .fetch_all(&mut *lease)
        .await
        .expect("the head plan is readable");
        let continuation: Vec<(i64, i64, i64, String)> = sqlx::query_as(sqlx::AssertSqlSafe(
            format!("EXPLAIN QUERY PLAN {PAGE_CONTINUATION_SQL}"),
        ))
        .bind("wren")
        .bind("ke_0001")
        .bind(7i64)
        .fetch_all(&mut *lease)
        .await
        .expect("the continuation plan is readable");
        drop(lease);
        let detail = |rows: Vec<(i64, i64, i64, String)>| {
            rows.into_iter()
                .map(|(_, _, _, detail)| detail)
                .collect::<Vec<_>>()
                .join(" | ")
        };
        let (head, continuation) = (detail(head), detail(continuation));
        assert!(
            continuation.contains("entry_id>?"),
            "the continuation page seeks from its predecessor: {continuation}"
        );
        assert!(
            !head.contains("entry_id>?"),
            "the first page is the keyset's head, not a continuation: {head}"
        );
    }

    /// A release retains and hydrates only pages that can still contribute: rows before the pinned
    /// cursor and rows after the budget is spent feed the digest alone.
    #[tokio::test]
    async fn knowledge_entry_page_release_folds_without_hydrating_spent_or_passed_rows() {
        let (_temp, store) = page_fixture(40, "character").await;
        let scope = scope_of("wren");
        let mut lease = hold(&store).await;

        // A cursor past the whole collection: every row is folded, none is hydrated.
        reset_observed_pages();
        let mut tx = lease.begin().await.expect("begin");
        let passed = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 7,
                    after_entry_id: Some("ke_9999"),
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "a release past its cursor",
        );
        let _ = tx.rollback().await;
        assert!(passed.entries.is_empty(), "no row follows the cursor");
        assert_eq!(
            observed_pages(),
            (0, 0),
            "a page the cursor already passed is folded, never hydrated"
        );

        // A spent budget: the first page retains what fits, the rest only feeds the digest.
        reset_observed_pages();
        let mut tx = lease.begin().await.expect("begin");
        let spent = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 7,
                    after_entry_id: None,
                    budget: 0,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "a release with no budget",
        );
        let _ = tx.rollback().await;
        assert!(spent.entries.is_empty(), "no bytes remain to pack");
        assert_eq!(
            observed_pages(),
            (0, 0),
            "a spent budget folds every page without hydrating one"
        );
        drop(lease);
    }

    /// A budget that is not exactly consumed still stops the hydration: two rows fit, half a row
    /// remains, and every later page folds into the digest without being hydrated.
    ///
    /// This is the case a cursor-only retention gate misses: `tokens_used` never reaches the budget,
    /// so only a per-row byte decision can end the hydration.
    #[tokio::test]
    async fn knowledge_entry_page_release_stops_hydrating_when_no_row_can_still_fit() {
        let (_temp, store) = page_fixture(6, "character").await;
        let scope = scope_of("wren");

        // The uniform row's charge, measured by one whole-budget release.
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let whole = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 6,
                    after_entry_id: None,
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "the whole release",
        );
        let _ = tx.rollback().await;
        drop(lease);
        assert_eq!(whole.entries.len(), 6, "every row fits the whole budget");
        let size = whole.tokens_used / 6;
        assert_eq!(whole.tokens_used, size * 6, "the rows are uniform");
        assert!(size > 2, "a row has a measurable charge: {size}");

        // Two rows fit exactly; the remaining half row fits nothing, so one page is hydrated.
        reset_observed_pages();
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let partial = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: None,
                    budget: 2 * size + size / 2,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "the partial release",
        );
        let _ = tx.rollback().await;
        drop(lease);
        assert_eq!(
            partial.entries.len(),
            2,
            "exactly the rows the budget holds"
        );
        assert_eq!(
            partial.tokens_used,
            2 * size,
            "the pack charges what it packs"
        );
        assert_eq!(
            observed_pages(),
            (1, 1),
            "only the page that contributes an entry is packed and hydrated"
        );
    }

    /// A row too large for the budget does not end the walk: a later, smaller row still packs, and
    /// only the page that contributes is hydrated.
    #[tokio::test]
    async fn knowledge_entry_page_release_packs_a_later_row_after_an_oversized_one() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("page.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        // One page per row: the oversized row cannot be packed, the small one can.
        expect_ok(
            write_entry(&mut tx, "wren", sized_entry("ke_big", 4096), None).await,
            "the oversized row",
        );
        expect_ok(
            write_entry(&mut tx, "wren", plain_carrier("ke_small"), None).await,
            "the small row",
        );
        tx.commit().await.expect("commit the seed");
        drop(lease);

        let scope = scope_of("wren");
        reset_observed_pages();
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let released = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 1,
                    after_entry_id: None,
                    budget: 1000,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "the release",
        );
        let _ = tx.rollback().await;
        drop(lease);
        let packed: Vec<&str> = released
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(
            packed,
            ["ke_small"],
            "the row after the oversized one still packs"
        );
        assert!(
            released.tokens_used <= 1000,
            "the pack never exceeds its budget: {}",
            released.tokens_used
        );
        assert_eq!(
            observed_pages(),
            (1, 1),
            "the oversized row's page is folded, the fitting row's page is hydrated"
        );
    }

    /// One row whose summary carries `summary_bytes` bytes, so a test can size it against a budget.
    fn sized_entry(entry_id: &str, summary_bytes: usize) -> KnowledgeEntry {
        serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "character",
            "canonical_name": format!("{entry_id} name"),
            "status": "confirmed",
            "body": { "summary": "x".repeat(summary_bytes) },
            "revision": 1,
            "extensions": {},
        }))
        .expect("a sized row")
    }

    /// I-000506: `KnowledgePinQuery.exclude_entry_id` keeps pin/release/page snapshot parity:
    /// every admitted row (including the carrier) folds into the snapshot digest, a cursor naming
    /// an admitted carrier is accepted, and only release packing omits the carrier from entries
    /// and tokens_used.
    #[tokio::test]
    async fn knowledge_pin_exclusion_preserves_snapshot_digest_and_cursor_parity() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("pin_excluded.db"))
            .await
            .expect("open store");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            for entry_id in ["ke_a", "ke_b", "ke_c"] {
                expect_ok(
                    write_entry(&mut tx, "wren", plain_carrier(entry_id), None).await,
                    "seed",
                );
            }
            tx.commit().await.expect("commit seed");
        }
        let scope = scope_of("wren");
        let carrier = "ke_a";
        let first = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 1, None).await,
            "the first page",
        );
        assert_eq!(
            first.entries.first().map(|entry| entry.entry_id.as_str()),
            Some(carrier),
            "the carrier sorts first"
        );
        let cursor = first.next_cursor.clone().expect("the page continues");
        let page_cursor = expect_ok(decode_page_cursor(&cursor), "the page cursor");

        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned_none = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "pin without exclusion",
        );
        let pinned_some = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "pin with carrier exclusion",
        );
        assert_eq!(
            pinned_some.snapshot_digest, pinned_none.snapshot_digest,
            "exclusion never changes the pin snapshot digest"
        );
        assert_eq!(pinned_some.after_entry_id, pinned_none.after_entry_id);

        let pinned_cursor_none = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: Some(&cursor),
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "pin follows a cursor naming the carrier without exclusion",
        );
        let pinned_cursor_some = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: Some(&cursor),
                    grant_revisions: &[],
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "pin follows a cursor naming the admitted carrier under exclusion",
        );
        for pinned in [&pinned_cursor_none, &pinned_cursor_some] {
            assert_eq!(pinned.snapshot_digest, pinned_none.snapshot_digest);
            assert_eq!(pinned.after_entry_id.as_deref(), Some(carrier));
        }
        assert_eq!(
            page_cursor.snapshot_digest, pinned_none.snapshot_digest,
            "a page cursor and both pins bind one digest"
        );

        let released_none = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: None,
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await,
            "release without exclusion",
        );
        let released_some = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: None,
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: Some(carrier),
                },
            )
            .await,
            "release with carrier exclusion",
        );
        let none_ids: Vec<&str> = released_none
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(none_ids, ["ke_a", "ke_b", "ke_c"]);
        let some_ids: Vec<&str> = released_some
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(some_ids, ["ke_b", "ke_c"], "release omits the carrier");
        let carrier_bytes = expect_ok(
            serialized_len(&released_none.entries[0]),
            "the carrier's serialized size",
        );
        assert_eq!(
            released_some.tokens_used,
            released_none.tokens_used - carrier_bytes,
            "the excluded carrier charges no tokens"
        );
        assert_eq!(
            released_some.snapshot_digest, released_none.snapshot_digest,
            "both releases fold the same snapshot digest"
        );
        assert_eq!(
            released_some.snapshot_digest, pinned_none.snapshot_digest,
            "release and pin share one digest regardless of exclusion"
        );

        // A forged cursor naming an id the read never admitted is refused even when named as the
        // excluded entry.
        let forged = expect_ok(
            encode_page_cursor(&PageCursor {
                after_entry_id: "ke_9999".to_owned(),
                ..page_cursor
            }),
            "the forged cursor",
        );
        for exclude_entry_id in [None, Some("ke_9999")] {
            match knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: Some(&forged),
                    grant_revisions: &[],
                    exclude_entry_id,
                },
            )
            .await
            {
                SpokeResult::Reject(reject) => {
                    assert_eq!(reject.code, SpokeRejectCode::CursorInvalid)
                }
                SpokeResult::Ok(_) => {
                    panic!("an unadmitted cursor must not be accepted: {exclude_entry_id:?}")
                }
            }
        }
        let _ = tx.rollback().await;
    }

    /// A page step outside `1..=512` is the caller's own input error, and a cursor whose snapshot
    /// moved is refused rather than silently restarted.
    #[tokio::test]
    async fn knowledge_entry_page_release_refuses_a_bad_step_and_a_moved_cursor() {
        let (_temp, store) = page_fixture(3, "character").await;
        let scope = scope_of("wren");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        for page_size in [0usize, SERVED_KNOWLEDGE_LIST_LIMIT + 1] {
            match knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size,
                    after_entry_id: None,
                    budget: usize::MAX,
                    query: None,
                    exclude_entry_id: None,
                },
            )
            .await
            {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::InvalidInput,
                    "page size {page_size} is outside the bound"
                ),
                SpokeResult::Ok(_) => panic!("page size {page_size} must refuse"),
            }
        }
        let _ = tx.rollback().await;
        drop(lease);

        // A cursor minted before a row arrived names a snapshot this read no longer serves.
        let before = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "the first page",
        );
        let cursor = before.next_cursor.clone().expect("the walk continues");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        expect_ok(
            write_entry(&mut tx, "wren", plain_carrier("ke_late"), None).await,
            "a late row",
        );
        tx.commit().await.expect("commit the late row");
        drop(lease);

        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let refused = knowledge_pin(
            &mut tx,
            &KnowledgePinQuery {
                collection: "wren",
                principal_id: "p_wren",
                space_id: "spc_wren",
                scope: &scope,
                cursor: Some(&cursor),
                grant_revisions: &[],
                exclude_entry_id: None,
            },
        )
        .await;
        let _ = tx.rollback().await;
        match refused {
            SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::CursorInvalid),
            SpokeResult::Ok(_) => panic!("a moved snapshot refuses the cursor"),
        }
    }

    fn named_summary_entry(
        entry_id: &str,
        name: &str,
        summary: &str,
        tags: &[&str],
    ) -> KnowledgeEntry {
        serde_json::from_value(json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "character",
            "canonical_name": name,
            "status": "confirmed",
            "body": { "summary": summary, "tags": tags },
            "revision": 1,
            "extensions": {},
        }))
        .expect("a valid named summary entry")
    }

    /// AC-1.2: with >=30 distractors (`a_00..a_29`) and a tight byte budget, English, multi-char
    /// Chinese, and single-char Chinese queries surface `z_target_*`; empty/whitespace queries and
    /// cursor-paginated calls preserve `entry_id ASC` keyset order; and the digest matches `pin`.
    #[tokio::test]
    async fn knowledge_release_ranks_english_and_chinese_under_tight_budget() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("ranked.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        for index in 0..30 {
            let entry_id = format!("a_{index:02}");
            expect_ok(
                write_entry(
                    &mut tx,
                    "wren",
                    named_summary_entry(
                        &entry_id,
                        "distractor item",
                        "routine background note without target terms",
                        &["misc", "background"],
                    ),
                    None,
                )
                .await,
                "seed distractor",
            );
        }
        expect_ok(
            write_entry(
                &mut tx,
                "wren",
                named_summary_entry(
                    "z_target_en",
                    "Canary Deployment Policy",
                    "Rollback canary release when error budget spikes",
                    &["release", "canary"],
                ),
                None,
            )
            .await,
            "seed english target",
        );
        expect_ok(
            write_entry(
                &mut tx,
                "wren",
                named_summary_entry(
                    "z_target_zh",
                    "核心发布策略",
                    "灰度发布策略与回滚方案说明",
                    &["发布", "灰度"],
                ),
                None,
            )
            .await,
            "seed chinese target",
        );
        tx.commit().await.expect("commit seed");
        drop(lease);

        let scope = scope_of("wren");
        // Size budget to hold ~3 entries so `a_00..a_29` strictly starve `z_target_*` in keyset order.
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "pin",
        );
        let single_budget = expect_ok(
            serialized_len(&named_summary_entry(
                "z_target_zh",
                "核心发布策略",
                "灰度发布策略与回滚方案说明",
                &["发布", "灰度"],
            )),
            "measure target",
        );
        let tight_budget = single_budget * 3;

        let en = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 8,
                    after_entry_id: None,
                    budget: tight_budget,
                    query: Some("canary deployment rollback"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "english ranked release",
        );
        assert_eq!(en.snapshot_digest, pinned.snapshot_digest);
        assert!(en.tokens_used <= tight_budget);
        assert_eq!(
            en.entries.first().map(|entry| entry.entry_id.as_str()),
            Some("z_target_en"),
            "english query surfaces z_target_en first"
        );

        let zh = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 8,
                    after_entry_id: None,
                    budget: tight_budget,
                    query: Some("发布策略"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "chinese ranked release",
        );
        assert_eq!(zh.snapshot_digest, pinned.snapshot_digest);
        assert!(zh.tokens_used <= tight_budget);
        assert_eq!(
            zh.entries.first().map(|entry| entry.entry_id.as_str()),
            Some("z_target_zh"),
            "chinese query surfaces z_target_zh first"
        );

        let zh_single = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 8,
                    after_entry_id: None,
                    budget: tight_budget,
                    query: Some("策"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "single-char chinese ranked release",
        );
        assert_eq!(zh_single.snapshot_digest, pinned.snapshot_digest);
        assert!(zh_single.tokens_used <= tight_budget);
        assert_eq!(
            zh_single
                .entries
                .first()
                .map(|entry| entry.entry_id.as_str()),
            Some("z_target_zh"),
            "single-char CJK query surfaces z_target_zh first"
        );

        let empty = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 8,
                    after_entry_id: None,
                    budget: tight_budget,
                    query: Some("   \t... "),
                    exclude_entry_id: None,
                },
            )
            .await,
            "whitespace release",
        );
        let empty_ids: Vec<&str> = empty
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(empty.snapshot_digest, pinned.snapshot_digest);
        assert!(
            empty_ids.windows(2).all(|pair| pair[0] < pair[1]),
            "empty/whitespace query keeps entry_id ASC order: {empty_ids:?}"
        );
        assert_eq!(empty_ids.first().copied(), Some("a_00"));
        assert!(!empty_ids.contains(&"z_target_en"));
        assert!(!empty_ids.contains(&"z_target_zh"));

        let cursored = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 8,
                    after_entry_id: Some("a_10"),
                    budget: tight_budget,
                    query: Some("canary deployment rollback"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "cursor release",
        );
        let cursored_ids: Vec<&str> = cursored
            .entries
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect();
        assert_eq!(cursored.snapshot_digest, pinned.snapshot_digest);
        assert_eq!(
            cursored_ids.first().copied(),
            Some("a_11"),
            "after_entry_id cursor preserves keyset order even with non-empty query: {cursored_ids:?}"
        );
        assert!(
            cursored_ids.iter().all(|id| *id > "a_10"),
            "every cursored row sorts after a_10: {cursored_ids:?}"
        );
        let _ = tx.rollback().await;
    }

    /// JSON object keys inside `body` (like `"summary"`) do not match distractor entries.
    #[test]
    fn score_knowledge_entry_ignores_body_json_keys() {
        let entry = named_summary_entry("a_00", "item", "plain value", &["tagvalue"]);
        let terms = query_terms("summary tags");
        let has_single_cjk = terms.iter().any(|t| is_single_cjk_term(t));
        assert_eq!(
            expect_ok(
                score_knowledge_entry(&entry, &terms, has_single_cjk),
                "score distractor terms"
            ),
            0
        );
        let hit_terms = query_terms("plain tagvalue");
        let hit_cjk = hit_terms.iter().any(|t| is_single_cjk_term(t));
        assert_eq!(
            expect_ok(
                score_knowledge_entry(&entry, &hit_terms, hit_cjk),
                "score matching terms"
            ),
            2
        );
    }

    /// Mutating a row or covering grant between pin and ranked release changes `snapshot_digest`.
    #[tokio::test]
    async fn knowledge_release_ranked_detects_row_and_grant_mutations() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("ranked_digest.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        expect_ok(
            write_entry(
                &mut tx,
                "wren",
                named_summary_entry("z_target_zh", "发布策略", "初始内容", &[]),
                None,
            )
            .await,
            "seed",
        );
        tx.commit().await.expect("commit seed");
        drop(lease);

        let scope = scope_of("wren");
        let grants = vec![("g_1".to_owned(), 1i64)];
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &grants,
                    exclude_entry_id: None,
                },
            )
            .await,
            "pin",
        );
        let grant_moved = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[("g_1".to_owned(), 2i64)],
                    page_size: 8,
                    after_entry_id: None,
                    budget: 4096,
                    query: Some("发布策略"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "release with moved grant",
        );
        let _ = tx.rollback().await;
        assert_ne!(grant_moved.snapshot_digest, pinned.snapshot_digest);

        let mut tx = lease.begin().await.expect("begin mutate");
        expect_ok(
            write_entry(
                &mut tx,
                "wren",
                named_summary_entry("z_target_zh", "发布策略", "已更新内容", &[]),
                Some(1),
            )
            .await,
            "update",
        );
        tx.commit().await.expect("commit update");
        let mut tx = lease.begin().await.expect("begin re-read");
        let row_moved = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &grants,
                    page_size: 8,
                    after_entry_id: None,
                    budget: 4096,
                    query: Some("发布策略"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "release with moved row",
        );
        let _ = tx.rollback().await;
        assert_ne!(row_moved.snapshot_digest, pinned.snapshot_digest);
    }

    /// `BoundedRankedSet` retains only enough matched and unmatched candidates to cover `budget`,
    /// preserves exact `(score DESC, entry_id ASC)` ordering, and tracks minimum evicted sizes.
    #[test]
    fn bounded_ranked_set_caps_memory_and_preserves_order() {
        let budget = 300usize;
        let mut set = BoundedRankedSet::new(budget);
        for i in 0..500usize {
            set.push_matched(RankedCandidate {
                entry_id: format!("m_{i:04}"),
                score: (i % 7) + 1,
                base_size: 100,
            });
            set.push_unmatched(RankedCandidate {
                entry_id: format!("u_{i:04}"),
                score: 0,
                base_size: 100,
            });
        }
        assert!(set.matched_base_bytes < 2 * budget);
        assert!(set.unmatched_base_bytes < 2 * budget);
        assert_eq!(set.matched.len(), 3);
        assert_eq!(set.unmatched.len(), 3);
        assert_eq!(set.evicted_matched_min_size, Some(100));
        assert_eq!(set.evicted_unmatched_min_size, Some(100));

        let top = set.take_matched_sorted();
        let top_keys: Vec<(usize, &str)> =
            top.iter().map(|c| (c.score, c.entry_id.as_str())).collect();
        // Highest score is 7 (`i % 7 == 6`), earliest ids are `m_0006`, `m_0013`, `m_0020`.
        assert_eq!(top_keys, vec![(7, "m_0006"), (7, "m_0013"), (7, "m_0020")]);
        let unmatched_ids: Vec<&str> = set.unmatched.iter().map(|c| c.entry_id.as_str()).collect();
        assert_eq!(unmatched_ids, vec!["u_0000", "u_0001", "u_0002"]);

        // An evicted smaller candidate is recorded accurately even when worse than retained items.
        let mut mixed = BoundedRankedSet::new(100);
        mixed.push_matched(RankedCandidate {
            entry_id: "a".into(),
            score: 10,
            base_size: 80,
        });
        mixed.push_matched(RankedCandidate {
            entry_id: "b".into(),
            score: 5,
            base_size: 50,
        });
        mixed.push_matched(RankedCandidate {
            entry_id: "c".into(),
            score: 1,
            base_size: 20,
        });
        assert_eq!(mixed.evicted_matched_min_size, Some(20));
        let mixed_top = mixed.take_matched_sorted();
        let keys: Vec<&str> = mixed_top.iter().map(|c| c.entry_id.as_str()).collect();
        assert_eq!(keys, vec!["a", "b"]);
    }

    /// With 50+ entries under a tight budget, `knowledge_release_ranked` matches the exact
    /// `(score DESC, entry_id ASC)` ranking and `entry_id ASC` zero-score fallback, including when
    /// top-ranked candidates are skipped after cognition hydration grows them past `budget` or
    /// when a larger earlier candidate leaves room for a smaller evicted candidate.
    #[tokio::test]
    async fn knowledge_release_ranked_bounds_candidates_and_handles_hydration_fallback() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("bounded_ranked.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");

        // Top-ranked entry whose unhydrated `base_size` fits `budget`, but whose hydrated size
        // (with a cognition belief record) exceeds `budget`.
        let mut heavy = cognition_carrier("m_00_heavy");
        heavy.canonical_name = KnowledgeEntryCanonicalName::try_from("alpha beta gamma".to_owned())
            .expect("canonical name");
        let mut rec = belief("rec_heavy_1");
        rec["holder"]["id"] = json!("m_00_heavy");
        rec["assessor"]["id"] = json!("m_00_heavy");
        heavy.modules.insert(
            KnowledgeEntryModulesKey::try_from("cognition").expect("valid module key"),
            KnowledgeEntryModulesValue::from(
                json!({"records": [rec], "world_facts": [], "extensions": {}})
                    .as_object()
                    .expect("module fixture")
                    .clone(),
            ),
        );
        let heavy_hydrated_size = expect_ok(serialized_len(&heavy), "measure heavy hydrated");
        let heavy_base_size = {
            let mut base_only = cognition_carrier("m_00_heavy");
            base_only.canonical_name = heavy.canonical_name.clone();
            expect_ok(serialized_len(&base_only), "measure heavy base")
        };
        expect_ok(
            write_entry(&mut tx, "wren", heavy, None).await,
            "seed heavy",
        );

        // 15 matching entries with descending scores (`m_01`..`m_15`): `m_01` and `m_02` score 2,
        // `m_03`..`m_15` score 1.
        for i in 1..=15usize {
            let id = format!("m_{i:02}");
            let name = if i <= 2 { "alpha beta" } else { "alpha" };
            expect_ok(
                write_entry(
                    &mut tx,
                    "wren",
                    named_summary_entry(&id, name, "x", &[]),
                    None,
                )
                .await,
                "seed matched",
            );
        }

        // 35 zero-score entries sorting before `m_*`: first two are larger fillers, remaining
        // are small.
        for i in 0..35usize {
            let id = format!("a_{i:02}");
            let summary = if i < 2 {
                "filler ".repeat(18)
            } else {
                "z".to_owned()
            };
            expect_ok(
                write_entry(
                    &mut tx,
                    "wren",
                    named_summary_entry(&id, "other", &summary, &[]),
                    None,
                )
                .await,
                "seed unmatched",
            );
        }
        tx.commit().await.expect("commit seed");
        drop(lease);

        let scope = scope_of("wren");
        let small_match_size = expect_ok(
            serialized_len(&named_summary_entry("m_01", "alpha beta", "x", &[])),
            "measure small match",
        );
        let small_unmatched_size = expect_ok(
            serialized_len(&named_summary_entry("a_02", "other", "z", &[])),
            "measure small unmatched",
        );
        // Budget fits `heavy_base_size` unhydrated, fails once `rec_heavy_1` is hydrated, and fits
        // exactly 3 small matched entries after `m_00_heavy` is skipped!
        let budget = (small_match_size * 3).max(heavy_base_size + 8);
        assert!(
            heavy_base_size <= budget && budget < heavy_hydrated_size,
            "budget {budget} must sit between heavy base {heavy_base_size} and hydrated {heavy_hydrated_size}"
        );
        assert!(budget < small_match_size * 4);

        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        let pinned = expect_ok(
            knowledge_pin(
                &mut tx,
                &KnowledgePinQuery {
                    collection: "wren",
                    principal_id: "p_wren",
                    space_id: "spc_wren",
                    scope: &scope,
                    cursor: None,
                    grant_revisions: &[],
                    exclude_entry_id: None,
                },
            )
            .await,
            "pin",
        );

        let release = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: None,
                    budget,
                    query: Some("alpha beta gamma"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "bounded ranked release",
        );
        assert_eq!(release.snapshot_digest, pinned.snapshot_digest);
        assert!(release.tokens_used <= budget);
        let ids: Vec<&str> = release
            .entries
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect();
        // `m_00_heavy` hydrated past `budget`, so follow-up packs `m_01`, `m_02`, `m_03`.
        assert_eq!(ids, vec!["m_01", "m_02", "m_03"]);

        // Now verify zero-score fallback across eviction: query matches nothing, first two
        // unmatched rows are larger fillers so `a_00` fits and `a_01` is skipped, leaving room for
        // evicted smaller `a_02` (not retained in pass 1 when `a_00 + a_01` covered `budget`).
        let filler_size = expect_ok(
            serialized_len(&named_summary_entry(
                "a_00",
                "other",
                &"filler ".repeat(18),
                &[],
            )),
            "measure filler",
        );
        let fallback_budget = filler_size + small_unmatched_size + 4;
        assert!(fallback_budget < filler_size * 2);
        let fallback = expect_ok(
            knowledge_release(
                &mut tx,
                &KnowledgeReleaseQuery {
                    collection: "wren",
                    scope: &scope,
                    grant_revisions: &[],
                    page_size: 2,
                    after_entry_id: None,
                    budget: fallback_budget,
                    query: Some("no_matching_token_here"),
                    exclude_entry_id: None,
                },
            )
            .await,
            "bounded unmatched fallback release",
        );
        assert_eq!(fallback.snapshot_digest, pinned.snapshot_digest);
        assert!(fallback.tokens_used <= fallback_budget);
        let fallback_ids: Vec<&str> = fallback
            .entries
            .iter()
            .map(|e| e.entry_id.as_str())
            .collect();
        assert_eq!(fallback_ids, vec!["a_00", "a_02"]);

        let _ = tx.rollback().await;
    }

    /// An `owner-private` row under a named owner.
    fn owner_private(entry_id: &str, owner: &str) -> KnowledgeEntry {
        let mut entry = plain_carrier(entry_id);
        entry.disclosure =
            Some(serde_json::from_value(json!("owner-private")).expect("a disclosure"));
        entry.owner = Some(serde_json::from_value(json!(owner)).expect("an owner id"));
        entry
    }

    /// I-000309: the page carries the admitted disclosure set and nothing else. A foreign
    /// `owner-private` row and any row with a disclosure other than `owner-private` are absent —
    /// they no longer reach the digest, the count or the payload — while the caller's own
    /// `owner-private` row under a viewpoint naming the caller is present in both list and page.
    #[tokio::test]
    async fn knowledge_list_page_enumerates_exactly_the_admitted_set() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("page.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        for (entry_id, disclosure) in [
            ("ke_0000", None),
            ("ke_0001", Some(("owner-private", "p_wren"))),
            ("ke_0002", Some(("owner-private", "p_else"))),
            ("ke_0003", Some(("hidden", "p_wren"))),
            ("ke_0004", None),
            ("ke_0005", Some(("owner-private", "p_wren"))),
        ] {
            let entry = match disclosure {
                None => plain_carrier(entry_id),
                Some((value, owner)) => {
                    let mut entry = owner_private(entry_id, owner);
                    entry.disclosure = Some(serde_json::from_value(json!(value)).expect("a value"));
                    entry
                }
            };
            expect_ok(
                write_entry(&mut tx, "wren", entry, None).await,
                "seed a row",
            );
        }
        tx.commit().await.expect("commit");
        drop(lease);

        // The caller's viewpoint: its own `owner-private` rows are disclosed, another caller's and
        // a non-`owner-private` disclosure are not.
        let scope: Scope =
            serde_json::from_value(json!({ "scope_id": "spc_wren", "viewpoint": "p_wren" }))
                .expect("the scoped read");
        let expected = ["ke_0000", "ke_0001", "ke_0004", "ke_0005"];

        let mut seen = Vec::new();
        let mut after: Option<String> = None;
        loop {
            let page = expect_ok(
                page(
                    &store,
                    &scope,
                    "p_wren",
                    "spc_wren",
                    "wren",
                    2,
                    after.as_deref(),
                )
                .await,
                "a page",
            );
            seen.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
            match page.next_cursor {
                Some(cursor) => after = Some(cursor),
                None => break,
            }
        }
        assert_eq!(
            seen, expected,
            "a page carries exactly the admitted set: the caller's own owner-private rows, and no foreign or otherwise-disclosed row"
        );
    }

    /// S04-AC4: a cursor names the read it was minted on. Each case changes exactly one bound
    /// member and leaves the others — the predicate digest included — identical; the predicate
    /// itself is the last case.
    #[tokio::test]
    async fn knowledge_list_page_refuses_another_reads_cursor() {
        let (_temp, store) = page_fixture(5, "character").await;
        // The other collection carries the same ids and revisions as `wren`, so the cursor's row
        // still exists there and only the bound collection changes between the two reads.
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            for index in 0..5u32 {
                expect_ok(
                    write_entry(
                        &mut tx,
                        "other",
                        plain_carrier(&format!("ke_{index:04}")),
                        None,
                    )
                    .await,
                    "seed the other collection",
                );
            }
            tx.commit().await.expect("commit");
        }
        let other_ids: Vec<String> = sqlx::query_scalar(
            "SELECT entry_id FROM knowledge_entries WHERE collection = 'other' \
             ORDER BY entry_id",
        )
        .fetch_all(&mut *hold(&store).await)
        .await
        .expect("list the other collection");
        assert_eq!(
            other_ids,
            ["ke_0000", "ke_0001", "ke_0002", "ke_0003", "ke_0004"],
            "the other collection is populated with the same ids"
        );
        let scope = scope_of("spc_wren");
        let first = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "the first page",
        );
        let cursor = first.next_cursor.clone().expect("the read continues");

        for (label, collection, principal, space) in [
            ("another collection", "other", "p_wren", "spc_wren"),
            ("another caller", "wren", "p_other", "spc_wren"),
            ("another mind", "wren", "p_wren", "spc_other"),
        ] {
            let answer = page(
                &store,
                &scope,
                principal,
                space,
                collection,
                2,
                Some(&cursor),
            )
            .await;
            match answer {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::CursorInvalid,
                    "{label}: the cursor is bound to another read"
                ),
                SpokeResult::Ok(_) => panic!("{label} must refuse the cursor"),
            }
        }

        // The predicate alone: the same id and caller, one more refinement.
        let refined: Scope = serde_json::from_value(json!({
            "scope_id": "spc_wren",
            "entry_types": ["character"],
        }))
        .expect("the refined predicate");
        match page(
            &store,
            &refined,
            "p_wren",
            "spc_wren",
            "wren",
            2,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::CursorInvalid,
                "another predicate: the cursor is bound to another read"
            ),
            SpokeResult::Ok(_) => panic!("another predicate must refuse the cursor"),
        }

        for (label, raw) in [
            ("not this face's cursor", "h1.{\"after\":1}"),
            ("a tampered digest", &cursor[..cursor.len() - 4]),
            ("not JSON", "kp1.not-json"),
        ] {
            match page(&store, &scope, "p_wren", "spc_wren", "wren", 2, Some(raw)).await {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::CursorInvalid,
                    "{label}: refused as a cursor"
                ),
                SpokeResult::Ok(_) => panic!("{label} must refuse the cursor"),
            }
        }
    }

    /// S04-AC4: a snapshot change between two pages refuses the cursor instead of restarting or
    /// skipping — an insert, a revision bump and a revocation each move it.
    #[tokio::test]
    async fn knowledge_list_page_refuses_a_cursor_after_the_snapshot_moved() {
        let (_temp, store) = page_fixture(6, "character").await;
        let scope = scope_of("wren");
        let first = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "the first page",
        );
        let cursor = first.next_cursor.clone().expect("the read continues");

        // One insert past the page.
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            expect_ok(
                write_entry(&mut tx, "wren", plain_carrier("ke_9999"), None).await,
                "a row arrives",
            );
            tx.commit().await.expect("commit");
        }
        match page(
            &store,
            &scope,
            "p_wren",
            "spc_wren",
            "wren",
            2,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::CursorInvalid)
            }
            SpokeResult::Ok(_) => panic!("an inserted row moves the snapshot"),
        }

        // The same page, tracked again, then a revision bump inside the collection.
        let first = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "the first page again",
        );
        let cursor = first.next_cursor.clone().expect("the read continues");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            let mut bumped = plain_carrier("ke_0000");
            bumped.revision = Some(2);
            expect_ok(
                write_entry(&mut tx, "wren", bumped, Some(1)).await,
                "a revision moves",
            );
            tx.commit().await.expect("commit");
        }
        match page(
            &store,
            &scope,
            "p_wren",
            "spc_wren",
            "wren",
            2,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::CursorInvalid)
            }
            SpokeResult::Ok(_) => panic!("a revision bump moves the snapshot"),
        }
    }

    /// The page's own bounds: zero and anything past the list bound are the caller's input error,
    /// and the last page answers no cursor.
    #[tokio::test]
    async fn knowledge_list_page_refuses_a_limit_outside_the_bound() {
        let (_temp, store) = page_fixture(3, "character").await;
        let scope = scope_of("wren");
        for limit in [0usize, SERVED_KNOWLEDGE_LIST_LIMIT + 1] {
            match page(&store, &scope, "p_wren", "spc_wren", "wren", limit, None).await {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::InvalidInput,
                    "limit {limit} is outside 1..={SERVED_KNOWLEDGE_LIST_LIMIT}"
                ),
                SpokeResult::Ok(_) => panic!("limit {limit} must refuse"),
            }
        }
        let page = expect_ok(
            page(&store, &scope, "p_wren", "spc_wren", "wren", 3, None).await,
            "the whole collection in one page",
        );
        assert_eq!(page.entries.len(), 3);
        assert!(
            page.next_cursor.is_none(),
            "the last page continues nowhere"
        );
    }

    // ── Retired and supersession-history reads ──

    async fn retired_page(
        store: &MindStore,
        scope: &Scope,
        principal: &str,
        space: &str,
        collection: &str,
        limit: usize,
        after: Option<&str>,
    ) -> SpokeResult<KnowledgeRetiredPage> {
        let mut lease = hold(store).await;
        let mut tx = lease.begin().await.expect("begin");
        let page = knowledge_list_retired(
            &mut tx,
            &KnowledgeRetiredPageQuery {
                collection,
                principal_id: principal,
                space_id: space,
                scope,
                limit,
                after,
                grant_revisions: &[],
            },
        )
        .await;
        let _ = tx.rollback().await;
        page
    }

    async fn history_chain(
        store: &MindStore,
        scope: &Scope,
        collection: &str,
        entry_id: &str,
    ) -> SpokeResult<KnowledgeHistoryChain> {
        let mut lease = hold(store).await;
        let mut tx = lease.begin().await.expect("begin");
        let chain = knowledge_history_chain(
            &mut tx,
            &KnowledgeHistoryChainQuery {
                collection,
                entry_id,
                scope,
            },
        )
        .await;
        let _ = tx.rollback().await;
        chain
    }

    /// Five rows of `wren`: `ke_a` superseded by `ke_b`, `ke_b` superseded by live `ke_c`,
    /// `ke_d` revoked and `ke_e` live.
    async fn retired_fixture() -> (TempDir, MindStore) {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("retired.db"))
            .await
            .expect("open store");
        let mut lease = hold(&store).await;
        let mut tx = lease.begin().await.expect("begin");
        for entry_id in ["ke_a", "ke_b", "ke_c", "ke_d", "ke_e"] {
            expect_ok(
                write_entry(&mut tx, "wren", plain_carrier(entry_id), None).await,
                "seed a retired fixture row",
            );
        }
        expect_ok(
            supersede_entry_in(&mut tx, "wren", "ke_a", 1, "ke_b").await,
            "supersede ke_a by ke_b",
        );
        expect_ok(
            supersede_entry_in(&mut tx, "wren", "ke_b", 1, "ke_c").await,
            "supersede ke_b by ke_c",
        );
        expect_ok(
            revoke_entry_in(&mut tx, "wren", "ke_d", Some(1)).await,
            "revoke ke_d",
        );
        tx.commit().await.expect("commit");
        (temp, store)
    }

    #[tokio::test]
    async fn knowledge_list_retired_pages_superseded_and_revoked_rows_and_binds_cursor() {
        let (_temp, store) = retired_fixture().await;
        let scope = scope_of("wren");
        let first = expect_ok(
            retired_page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "first retired page",
        );
        let ids: Vec<&str> = first
            .entries
            .iter()
            .map(|row| row.entry_id.as_str())
            .collect();
        assert_eq!(ids, ["ke_a", "ke_b"], "retired rows in entry_id order");
        let cursor = first
            .next_cursor
            .clone()
            .expect("the retired page continues");
        assert_eq!(first.entries[0].revision, 2);
        assert_eq!(first.entries[0].superseded_by.as_deref(), Some("ke_b"));
        assert_eq!(first.entries[0].revoked_at, None);
        assert_eq!(first.entries[0].entry.canonical_name.as_str(), "ke_a name");
        assert_eq!(first.entries[1].superseded_by.as_deref(), Some("ke_c"));

        let second = expect_ok(
            retired_page(
                &store,
                &scope,
                "p_wren",
                "spc_wren",
                "wren",
                2,
                Some(&cursor),
            )
            .await,
            "second retired page",
        );
        assert_eq!(second.entries.len(), 1);
        assert_eq!(second.entries[0].entry_id, "ke_d");
        assert_eq!(second.entries[0].revision, 2);
        assert_eq!(second.entries[0].superseded_by, None);
        assert!(
            second.entries[0].revoked_at.is_some(),
            "a revoked row has revoked_at"
        );
        assert!(second.next_cursor.is_none(), "the retired walk ends");

        let all = expect_ok(
            retired_page(&store, &scope, "p_wren", "spc_wren", "wren", 10, None).await,
            "the whole retired set",
        );
        assert!(
            !all.entries
                .iter()
                .any(|row| row.entry_id == "ke_c" || row.entry_id == "ke_e"),
            "live rows are never listed as retired"
        );

        for limit in [0usize, SERVED_KNOWLEDGE_LIST_LIMIT + 1] {
            match retired_page(&store, &scope, "p_wren", "spc_wren", "wren", limit, None).await {
                SpokeResult::Reject(reject) => {
                    assert_eq!(reject.code, SpokeRejectCode::InvalidInput)
                }
                SpokeResult::Ok(_) => panic!("limit {limit} must refuse"),
            }
        }
        for (label, collection, principal, space) in [
            ("another collection", "other", "p_wren", "spc_wren"),
            ("another caller", "wren", "p_other", "spc_wren"),
            ("another mind", "wren", "p_wren", "spc_other"),
        ] {
            match retired_page(
                &store,
                &scope,
                principal,
                space,
                collection,
                2,
                Some(&cursor),
            )
            .await
            {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::CursorInvalid,
                    "{label}: the cursor is bound to another read"
                ),
                SpokeResult::Ok(_) => panic!("{label} must refuse the cursor"),
            }
        }
        let refined: Scope = serde_json::from_value(json!({
            "scope_id": "spc_wren",
            "entry_types": ["character"],
        }))
        .expect("the refined predicate");
        match retired_page(
            &store,
            &refined,
            "p_wren",
            "spc_wren",
            "wren",
            2,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => assert_eq!(
                reject.code,
                SpokeRejectCode::CursorInvalid,
                "another predicate refuses the cursor"
            ),
            SpokeResult::Ok(_) => panic!("another predicate must refuse the cursor"),
        }
        for (label, raw) in [
            ("another face's cursor", "kp1.not-json"),
            ("not JSON", "kr1.not-json"),
            ("a tampered cursor", &cursor[..cursor.len() - 4]),
        ] {
            match retired_page(&store, &scope, "p_wren", "spc_wren", "wren", 2, Some(raw)).await {
                SpokeResult::Reject(reject) => assert_eq!(
                    reject.code,
                    SpokeRejectCode::CursorInvalid,
                    "{label}: refused as a cursor"
                ),
                SpokeResult::Ok(_) => panic!("{label} must refuse the cursor"),
            }
        }

        // A row retired after the cursor was issued moves the snapshot and refuses continuation.
        let first = expect_ok(
            retired_page(&store, &scope, "p_wren", "spc_wren", "wren", 1, None).await,
            "first retired page before the snapshot moves",
        );
        let cursor = first
            .next_cursor
            .clone()
            .expect("the retired page continues");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            expect_ok(
                revoke_entry_in(&mut tx, "wren", "ke_e", None).await,
                "retire ke_e",
            );
            tx.commit().await.expect("commit");
        }
        match retired_page(
            &store,
            &scope,
            "p_wren",
            "spc_wren",
            "wren",
            1,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::CursorInvalid)
            }
            SpokeResult::Ok(_) => panic!("a newly retired row moves the snapshot"),
        }
    }

    /// I-000512: a retired-list cursor binds `superseded_by` and `revoked_at`, so a lifecycle
    /// relation change at a fixed revision invalidates continuation.
    #[tokio::test]
    async fn retired_cursor_detects_lifecycle_relation_changes_at_fixed_revision() {
        let (_temp, store) = retired_fixture().await;
        let scope = scope_of("wren");
        let first = expect_ok(
            retired_page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "first retired page",
        );
        let cursor = first
            .next_cursor
            .clone()
            .expect("the retired page continues");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            sqlx::query(
                "UPDATE knowledge_entries SET superseded_by = 'ke_e' \
                 WHERE collection = 'wren' AND entry_id = 'ke_a'",
            )
            .execute(&mut *tx)
            .await
            .expect("move the supersession at fixed revision");
            tx.commit().await.expect("commit");
        }
        match retired_page(
            &store,
            &scope,
            "p_wren",
            "spc_wren",
            "wren",
            2,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::CursorInvalid)
            }
            SpokeResult::Ok(_) => {
                panic!("a fixed-revision superseded_by change moves the snapshot")
            }
        }

        let second = expect_ok(
            retired_page(&store, &scope, "p_wren", "spc_wren", "wren", 2, None).await,
            "fresh retired page",
        );
        let cursor = second
            .next_cursor
            .clone()
            .expect("the retired page continues");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            sqlx::query(
                "UPDATE knowledge_entries SET revoked_at = '2026-02-01T00:00:00Z' \
                 WHERE collection = 'wren' AND entry_id = 'ke_d'",
            )
            .execute(&mut *tx)
            .await
            .expect("move revoked_at at fixed revision");
            tx.commit().await.expect("commit");
        }
        match retired_page(
            &store,
            &scope,
            "p_wren",
            "spc_wren",
            "wren",
            2,
            Some(&cursor),
        )
        .await
        {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::CursorInvalid)
            }
            SpokeResult::Ok(_) => panic!("a fixed-revision revoked_at change moves the snapshot"),
        }
    }

    #[tokio::test]
    async fn knowledge_history_chain_walks_lineage_and_retained_revisions() {
        let (_temp, store) = retired_fixture().await;
        let scope = scope_of("wren");
        for start in ["ke_a", "ke_b", "ke_c"] {
            let chain = expect_ok(
                history_chain(&store, &scope, "wren", start).await,
                "the lineage chain",
            );
            assert_eq!(chain.entry_id, start);
            let ids: Vec<&str> = chain
                .nodes
                .iter()
                .map(|node| node.entry_id.as_str())
                .collect();
            assert_eq!(ids, ["ke_a", "ke_b", "ke_c"], "lineage from {start}");
            assert!(!chain.cycle && !chain.truncated);
            assert_eq!(chain.nodes[0].superseded_by.as_deref(), Some("ke_b"));
            assert_eq!(chain.nodes[1].superseded_by.as_deref(), Some("ke_c"));
            assert_eq!(chain.nodes[2].superseded_by, None);
            assert_eq!(chain.nodes[0].revision, 2);
            assert_eq!(
                chain.nodes[0].revisions,
                vec![1, 2],
                "the checkpoint and live revision"
            );
            assert_eq!(chain.nodes[1].revisions, vec![1, 2]);
            assert_eq!(chain.nodes[2].revisions, vec![1]);
            assert_eq!(chain.nodes[0].entry.canonical_name.as_str(), "ke_a name");
        }
        let revoked = expect_ok(
            history_chain(&store, &scope, "wren", "ke_d").await,
            "a revoked entry's chain",
        );
        assert_eq!(revoked.nodes.len(), 1);
        assert!(revoked.nodes[0].revoked_at.is_some());
        match history_chain(&store, &scope, "wren", "ke_missing").await {
            SpokeResult::Reject(reject) => {
                assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound)
            }
            SpokeResult::Ok(_) => panic!("a missing entry has no chain"),
        }
    }

    #[tokio::test]
    async fn knowledge_history_chain_terminates_on_cycles_and_at_the_edge_bound() {
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("cycle.db"))
            .await
            .expect("open store");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            expect_ok(
                write_entry(&mut tx, "wren", plain_carrier("ke_x"), None).await,
                "seed cycle x",
            );
            expect_ok(
                write_entry(&mut tx, "wren", plain_carrier("ke_y"), None).await,
                "seed cycle y",
            );
            for (from, to) in [("ke_x", "ke_y"), ("ke_y", "ke_x")] {
                sqlx::query(
                    "UPDATE knowledge_entries SET superseded_by = ? \
                     WHERE collection = 'wren' AND entry_id = ?",
                )
                .bind(to)
                .bind(from)
                .execute(&mut *tx)
                .await
                .expect("close the cycle");
            }
            tx.commit().await.expect("commit cycle");
        }
        let scope = scope_of("wren");
        for start in ["ke_x", "ke_y"] {
            let chain = expect_ok(
                history_chain(&store, &scope, "wren", start).await,
                "the cycle chain terminates",
            );
            assert!(chain.cycle, "a repeated entry id is reported as a cycle");
            assert!(chain.nodes.len() <= 2, "a cycle never repeats a node");
        }

        // 33 edges: the 32-edge bound admits the first 32 edges and flags the 33rd.
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("edges.db"))
            .await
            .expect("open store");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            for index in 0..34 {
                let entry_id = format!("ke_{index:02}");
                expect_ok(
                    write_entry(&mut tx, "wren", plain_carrier(&entry_id), None).await,
                    "seed bound row",
                );
            }
            for index in 0..33 {
                let from = format!("ke_{index:02}");
                let to = format!("ke_{:02}", index + 1);
                sqlx::query(
                    "UPDATE knowledge_entries SET superseded_by = ? \
                     WHERE collection = 'wren' AND entry_id = ?",
                )
                .bind(&to)
                .bind(&from)
                .execute(&mut *tx)
                .await
                .expect("link the edge chain");
            }
            tx.commit().await.expect("commit edge chain");
        }
        let head = expect_ok(
            history_chain(&store, &scope, "wren", "ke_00").await,
            "the head of the chain",
        );
        assert_eq!(head.nodes.len(), 33, "32 edges follow 33 nodes");
        assert_eq!(
            head.nodes.first().map(|n| n.entry_id.as_str()),
            Some("ke_00")
        );
        assert_eq!(
            head.nodes.last().map(|n| n.entry_id.as_str()),
            Some("ke_32")
        );
        assert!(head.truncated, "a 33rd edge is beyond the bound");
        assert!(!head.cycle);

        let one_in = expect_ok(
            history_chain(&store, &scope, "wren", "ke_01").await,
            "a non-root shares the one edge budget",
        );
        assert_eq!(one_in.nodes.len(), 33);
        assert_eq!(
            one_in.nodes.first().map(|n| n.entry_id.as_str()),
            Some("ke_00"),
            "the predecessor walk reaches the root first"
        );
        assert_eq!(
            one_in.nodes.last().map(|n| n.entry_id.as_str()),
            Some("ke_32")
        );
        assert!(
            one_in.truncated,
            "the remaining edges exceed the one shared budget"
        );

        let tail = expect_ok(
            history_chain(&store, &scope, "wren", "ke_33").await,
            "the tail walks predecessors within the bound",
        );
        assert_eq!(tail.nodes.len(), 33);
        assert_eq!(
            tail.nodes.first().map(|n| n.entry_id.as_str()),
            Some("ke_01")
        );
        assert!(
            tail.truncated,
            "the predecessor before the bound is reported"
        );

        let middle = expect_ok(
            history_chain(&store, &scope, "wren", "ke_16").await,
            "the middle shares one edge budget",
        );
        assert_eq!(middle.nodes.len(), 33);
        assert!(middle.truncated);
        assert!(!middle.cycle);

        // Exactly 32 edges (33 nodes) fit the bound without truncation.
        let temp = TempDir::new().expect("temp dir");
        let store = MindStore::open(&temp.path().join("exact_edges.db"))
            .await
            .expect("open store");
        {
            let mut lease = hold(&store).await;
            let mut tx = lease.begin().await.expect("begin");
            for index in 0..33 {
                let entry_id = format!("ke_{index:02}");
                expect_ok(
                    write_entry(&mut tx, "wren", plain_carrier(&entry_id), None).await,
                    "seed exact-bound row",
                );
            }
            for index in 0..32 {
                let from = format!("ke_{index:02}");
                let to = format!("ke_{:02}", index + 1);
                sqlx::query(
                    "UPDATE knowledge_entries SET superseded_by = ? \
                     WHERE collection = 'wren' AND entry_id = ?",
                )
                .bind(&to)
                .bind(&from)
                .execute(&mut *tx)
                .await
                .expect("link the exact-bound chain");
            }
            tx.commit().await.expect("commit exact-bound chain");
        }
        let exact_head = expect_ok(
            history_chain(&store, &scope, "wren", "ke_00").await,
            "32 edges exactly",
        );
        assert_eq!(exact_head.nodes.len(), 33);
        assert_eq!(
            exact_head.nodes.last().map(|n| n.entry_id.as_str()),
            Some("ke_32")
        );
        assert!(
            !exact_head.truncated,
            "32 edges without a 33rd are not truncated"
        );
        let exact_tail = expect_ok(
            history_chain(&store, &scope, "wren", "ke_32").await,
            "32 predecessor edges exactly",
        );
        assert_eq!(exact_tail.nodes.len(), 33);
        assert_eq!(
            exact_tail.nodes.first().map(|n| n.entry_id.as_str()),
            Some("ke_00")
        );
        assert!(!exact_tail.truncated);
    }
}

// ── Retired rows and supersession history ──

/// One retired row of a collection: a superseded or revoked entry with its stored lifecycle
/// markers and decoded payload.
#[derive(Debug)]
pub struct KnowledgeRetiredEntry {
    pub entry_id: String,
    pub revision: u64,
    pub superseded_by: Option<String>,
    pub revoked_at: Option<String>,
    pub entry: KnowledgeEntry,
}

/// One keyset page of a collection's retired non-document rows and the cursor that continues it.
#[derive(Debug)]
pub struct KnowledgeRetiredPage {
    pub entries: Vec<KnowledgeRetiredEntry>,
    /// `None` when this page reached the retired set's end.
    pub next_cursor: Option<String>,
}

/// The retired-list read: the caller, Mind, collection, read predicate, cursor and covering grants.
pub struct KnowledgeRetiredPageQuery<'a> {
    pub collection: &'a str,
    pub principal_id: &'a str,
    pub space_id: &'a str,
    /// The caller-bound disclosure predicate the cursor binds; the same rule the live page applies.
    pub scope: &'a Scope,
    pub limit: usize,
    pub after: Option<&'a str>,
    pub grant_revisions: &'a [(String, i64)],
}

/// One node of a persisted supersession history chain: its stored row and retained revision
/// checkpoints in ascending order.
#[derive(Debug)]
pub struct KnowledgeHistoryNode {
    pub entry_id: String,
    pub revision: u64,
    pub superseded_by: Option<String>,
    pub revoked_at: Option<String>,
    pub entry: KnowledgeEntry,
    pub revisions: Vec<u64>,
}

/// The persisted supersession lineage of one requested entry, ordered oldest predecessor first.
#[derive(Debug)]
pub struct KnowledgeHistoryChain {
    pub entry_id: String,
    pub nodes: Vec<KnowledgeHistoryNode>,
    /// `true` when the walk stopped because a supersession edge would revisit an entry id.
    pub cycle: bool,
    /// `true` when the walk stopped at the 32-edge bound while another edge remained.
    pub truncated: bool,
}

/// The history-chain read: the collection, requested entry and admitted disclosure predicate.
pub struct KnowledgeHistoryChainQuery<'a> {
    pub collection: &'a str,
    pub entry_id: &'a str,
    pub scope: &'a Scope,
}

/// One bounded keyset page of `collection`'s retired (superseded or revoked) non-document rows,
/// under `query.scope`.
///
/// The walk is one read transaction over the collection's retired rows in `entry_id ASC` order.
/// Each payload is decoded to apply the same disclosure predicate the live page applies, and the
/// admitted `(entry_id, revision)` pairs plus the live covering grant revisions fold into a BLAKE3
/// snapshot digest. A `kr1.` cursor binds the caller, the Mind, the collection, the predicate
/// digest and that snapshot; tampering, a foreign read or a moved retired set answers
/// `CursorInvalid` instead of restarting or skipping.
pub async fn knowledge_list_retired(
    tx: &mut Transaction<'_, Sqlite>,
    query: &KnowledgeRetiredPageQuery<'_>,
) -> SpokeResult<KnowledgeRetiredPage> {
    if query.limit == 0 || query.limit > SERVED_KNOWLEDGE_LIST_LIMIT {
        return invalid_input(format!(
            "a page limit is 1 to {SERVED_KNOWLEDGE_LIST_LIMIT} rows"
        ));
    }
    let predicate = match predicate_digest(query.scope) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let cursor = match query.after {
        Some(raw) => match decode_page_cursor_with(RETIRED_PAGE_CURSOR_PREFIX, raw) {
            SpokeResult::Ok(cursor) => {
                if cursor.principal_id != query.principal_id
                    || cursor.space_id != query.space_id
                    || cursor.collection != query.collection
                    || cursor.predicate_digest != predicate
                {
                    return cursor_invalid("cursor was issued for another read");
                }
                Some(cursor)
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        None => None,
    };
    let after = cursor.as_ref().map(|c| c.after_entry_id.clone());

    let mut digest = KnowledgeDigest::new(query.collection, &predicate);
    let mut after_seen = after.is_none();
    let mut has_more = false;
    let mut last_id: Option<String> = None;
    let mut page: Vec<KnowledgeRetiredEntry> = Vec::with_capacity(query.limit);
    {
        let mut rows = sqlx::query_as::<_, (String, i64, String, Option<String>, Option<String>)>(
            "SELECT entry_id, revision, payload, superseded_by, revoked_at \
             FROM knowledge_entries \
             WHERE collection = ? AND (superseded_by IS NOT NULL OR revoked_at IS NOT NULL) \
               AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
             ORDER BY entry_id ASC",
        )
        .bind(query.collection)
        .fetch(&mut **tx);
        while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            let (entry_id, revision, payload, superseded_by, revoked_at) = match row {
                Ok(row) => row,
                Err(error) => return internal_error_string(&error),
            };
            let entry = match decode(&payload) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            match visible(&entry, query.scope) {
                SpokeResult::Ok(true) => {}
                SpokeResult::Ok(false) => continue,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            digest.admit_retired(
                &entry_id,
                revision,
                superseded_by.as_deref(),
                revoked_at.as_deref(),
            );
            if !after_seen {
                after_seen = Some(entry_id.as_str()) == after.as_deref();
                continue;
            }
            if page.len() == query.limit {
                has_more = true;
                continue;
            }
            let Ok(revision) = u64::try_from(revision) else {
                return internal(format!(
                    "knowledge entry {entry_id} revision is not a positive integer"
                ));
            };
            last_id = Some(entry_id.clone());
            page.push(KnowledgeRetiredEntry {
                entry_id,
                revision,
                superseded_by,
                revoked_at,
                entry,
            });
        }
    }
    if !after_seen {
        return cursor_invalid("cursor no longer names a row in this read");
    }
    digest.grants(query.grant_revisions);
    let snapshot_digest = digest.finish();
    if let Some(cursor) = &cursor {
        if cursor.snapshot_digest != snapshot_digest {
            return cursor_invalid("the authorized set changed since the cursor was issued");
        }
    }
    let next_cursor = match last_id {
        Some(after_entry_id) if has_more => {
            match encode_page_cursor_with(
                RETIRED_PAGE_CURSOR_PREFIX,
                &PageCursor {
                    principal_id: query.principal_id.to_owned(),
                    space_id: query.space_id.to_owned(),
                    collection: query.collection.to_owned(),
                    predicate_digest: predicate,
                    after_entry_id,
                    snapshot_digest,
                },
            ) {
                SpokeResult::Ok(encoded) => Some(encoded),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        _ => None,
    };
    SpokeResult::Ok(KnowledgeRetiredPage {
        entries: page,
        next_cursor,
    })
}

/// One stored history node of `collection`, or `None` when it is missing or hidden from `scope`.
async fn load_history_node(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    entry_id: &str,
    scope: &Scope,
) -> SpokeResult<Option<KnowledgeHistoryNode>> {
    let stored: Result<Option<StoredRowColumns>, sqlx::Error> = sqlx::query_as(
        "SELECT revision, payload, superseded_by, revoked_at FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_optional(&mut **tx)
    .await;
    let (revision, payload, superseded_by, revoked_at) = match stored {
        Ok(Some(stored)) => stored,
        Ok(None) => return SpokeResult::Ok(None),
        Err(error) => {
            return internal(format!("knowledge history node could not be read: {error}"))
        }
    };
    let entry = match decode(&payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match visible(&entry, scope) {
        SpokeResult::Ok(true) => {}
        SpokeResult::Ok(false) => return SpokeResult::Ok(None),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    let Ok(revision) = u64::try_from(revision) else {
        return internal(format!(
            "knowledge entry {entry_id} revision is not a positive integer"
        ));
    };
    let checkpoints: Result<Vec<i64>, sqlx::Error> = sqlx::query_scalar(
        "SELECT revision FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? ORDER BY revision ASC",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut **tx)
    .await;
    let checkpoints = match checkpoints {
        Ok(checkpoints) => checkpoints,
        Err(error) => {
            return internal(format!(
                "knowledge history revisions could not be read: {error}"
            ))
        }
    };
    let mut revisions: Vec<u64> = checkpoints
        .into_iter()
        .filter_map(|revision| u64::try_from(revision).ok())
        .collect();
    if revisions.last().copied() != Some(revision) {
        revisions.push(revision);
    }
    SpokeResult::Ok(Some(KnowledgeHistoryNode {
        entry_id: entry_id.to_owned(),
        revision,
        superseded_by,
        revoked_at,
        entry,
        revisions,
    }))
}

/// Walk the persisted supersession lineage of `query.entry_id` over one read transaction: the
/// predecessor chain through reverse `superseded_by` links, then the successor chain forward
/// through `superseded_by`, each node carrying its retained revision checkpoints.
///
/// At most [`RETIREMENT_CHAIN_MAX_EDGES`] (32) edges are followed from the requested entry,
/// backward and forward sharing the one budget; a walk that would repeat a visited entry id sets
/// `cycle` and a walk that stops at the bound with another edge remaining sets `truncated`. A
/// missing or hidden requested entry answers `KnowledgeEntryNotFound`; a hidden hop never enters
/// the chain. When several predecessors point at one entry, the walk follows the smallest
/// `entry_id`.
pub async fn knowledge_history_chain(
    tx: &mut Transaction<'_, Sqlite>,
    query: &KnowledgeHistoryChainQuery<'_>,
) -> SpokeResult<KnowledgeHistoryChain> {
    let requested = match load_history_node(tx, query.collection, query.entry_id, query.scope).await
    {
        SpokeResult::Ok(Some(node)) => node,
        SpokeResult::Ok(None) => return entry_not_found(query.collection, query.entry_id),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let max_edges = RETIREMENT_CHAIN_MAX_EDGES;
    let mut older: Vec<KnowledgeHistoryNode> = Vec::new();
    let mut seen: HashSet<String> = HashSet::from([query.entry_id.to_owned()]);
    let mut edges = 0usize;
    let mut cycle = false;
    let mut truncated = false;

    let mut current = query.entry_id.to_owned();
    loop {
        let predecessors: Result<Vec<String>, sqlx::Error> = sqlx::query_scalar(
            "SELECT entry_id FROM knowledge_entries \
             WHERE collection = ? AND superseded_by = ? ORDER BY entry_id ASC",
        )
        .bind(query.collection)
        .bind(&current)
        .fetch_all(&mut **tx)
        .await;
        let predecessors = match predecessors {
            Ok(predecessors) => predecessors,
            Err(error) => {
                return internal(format!(
                    "knowledge history predecessors could not be read: {error}"
                ))
            }
        };
        let mut next: Option<KnowledgeHistoryNode> = None;
        let mut repeated = false;
        for predecessor in predecessors {
            if seen.contains(&predecessor) {
                repeated = true;
                continue;
            }
            match load_history_node(tx, query.collection, &predecessor, query.scope).await {
                SpokeResult::Ok(Some(node)) => {
                    next = Some(node);
                    break;
                }
                SpokeResult::Ok(None) => continue,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        let Some(node) = next else {
            if repeated {
                cycle = true;
            }
            break;
        };
        if edges >= max_edges {
            truncated = true;
            break;
        }
        edges += 1;
        seen.insert(node.entry_id.clone());
        current = node.entry_id.clone();
        older.push(node);
    }

    let mut newest: Vec<KnowledgeHistoryNode> = Vec::new();
    let mut pending = requested.superseded_by.clone();
    while let Some(successor_id) = pending {
        if seen.contains(&successor_id) {
            cycle = true;
            break;
        }
        if edges >= max_edges {
            truncated = true;
            break;
        }
        match load_history_node(tx, query.collection, &successor_id, query.scope).await {
            SpokeResult::Ok(Some(node)) => {
                edges += 1;
                seen.insert(successor_id);
                pending = node.superseded_by.clone();
                newest.push(node);
            }
            SpokeResult::Ok(None) => break,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }

    let nodes = older
        .into_iter()
        .rev()
        .chain(std::iter::once(requested))
        .chain(newest)
        .collect();
    SpokeResult::Ok(KnowledgeHistoryChain {
        entry_id: query.entry_id.to_owned(),
        nodes,
        cycle,
        truncated,
    })
}

// ── Keyset pagination and snapshot binding ──

/// One page of a collection's live non-document rows and the cursor that continues it.
pub struct KnowledgeEntryPage {
    pub entries: Vec<KnowledgeEntry>,
    /// `None` when this page reached the collection's end: a page that answers fewer rows than
    /// the requested limit has nothing after it.
    pub next_cursor: Option<String>,
}

/// The keyset cursor's prefix, so a cursor never decodes as another face's cursor.
const PAGE_CURSOR_PREFIX: &str = "kp1.";

/// The retired-list cursor's prefix, kept apart from the live page's `kp1.` grammar.
const RETIRED_PAGE_CURSOR_PREFIX: &str = "kr1.";

/// The cursor object's exact member set, in the JCS order the encoder writes.
const PAGE_CURSOR_KEYS: [&str; 6] = [
    "after_entry_id",
    "collection",
    "predicate_digest",
    "principal_id",
    "snapshot_digest",
    "space_id",
];

/// One decoded keyset cursor: where the previous page ended and the state it ended on.
#[derive(Debug, PartialEq, Eq)]
struct PageCursor {
    principal_id: String,
    space_id: String,
    collection: String,
    predicate_digest: String,
    after_entry_id: String,
    snapshot_digest: String,
}

/// The one read a page walks: the visible rows after `after`, plus the digest of the whole
/// visible sequence and the live grant revisions it was read under.
pub struct KnowledgePageQuery<'a> {
    pub collection: &'a str,
    pub principal_id: &'a str,
    pub space_id: &'a str,
    /// The caller-bound read predicate the cursor binds. Row visibility is the admitted disclosure
    /// set — [`filter_knowledge_entries_by_scope`] over the collection's live non-`spec` rows — the
    /// same rule the bounded list applies, so a page and `knowledge_list` enumerate one set.
    pub scope: &'a Scope,
    pub limit: usize,
    /// The decoded cursor of the previous page, or `None` for the first.
    pub after: Option<&'a str>,
    /// The `(grant_id, revision)` pairs of the caller's live grants that cover this read, taken
    /// from the admission selection at the instant it was admitted. A cursor binds them, so a
    /// grant that expires or is revoked between two pages leaves the digest and refuses the cursor
    /// even though a surviving grant still admits a fresh page.
    pub grant_revisions: &'a [(String, i64)],
}

/// The digest a cursor binds: JCS SHA-256 over the canonical read predicate, so a page refuses to
/// continue under a predicate other than the one it began on.
///
/// The caller binding is stripped first: the caller is its own cursor member, so the two stay
/// independent — another caller refuses on `principal_id` alone, and a changed predicate refuses
/// on this digest alone.
fn predicate_digest(scope: &Scope) -> SpokeResult<String> {
    let mut predicate = scope.clone();
    if let Some(extensions) = predicate.extensions.as_mut() {
        let caller = ExtensionKey::try_from(CALLER_NAMESPACE).expect("the caller namespace key");
        extensions.0.remove(&caller);
        if extensions.0.is_empty() {
            predicate.extensions = None;
        }
    }
    let canonical = match serde_jcs::to_vec(&predicate) {
        Ok(canonical) => canonical,
        Err(error) => {
            return invalid_input(format!(
                "the read predicate is not canonicalizable (RFC 8785): {error}"
            ))
        }
    };
    let mut hasher = Sha256::new();
    hasher.update(&canonical);
    let digest = hasher.finalize();
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(b"0123456789abcdef"[(byte >> 4) as usize]));
        out.push(char::from(b"0123456789abcdef"[(byte & 0x0f) as usize]));
    }
    SpokeResult::Ok(out)
}

/// The refusal a cursor that is malformed, foreign or stale answers. One code, one shape: the
/// caller learns that its cursor cannot continue this read and nothing about the rows behind it.
fn cursor_invalid<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::CursorInvalid, message, None)
}

/// Encode `cursor` as the canonical live-page cursor string, refusing one over 4096 bytes.
fn encode_page_cursor(cursor: &PageCursor) -> SpokeResult<String> {
    encode_page_cursor_with(PAGE_CURSOR_PREFIX, cursor)
}

/// Encode `cursor` under `prefix` as the canonical cursor string, refusing one over 4096 bytes.
fn encode_page_cursor_with(prefix: &str, cursor: &PageCursor) -> SpokeResult<String> {
    let payload = serde_json::json!({
        "after_entry_id": cursor.after_entry_id,
        "collection": cursor.collection,
        "predicate_digest": cursor.predicate_digest,
        "principal_id": cursor.principal_id,
        "snapshot_digest": cursor.snapshot_digest,
        "space_id": cursor.space_id,
    });
    let body = match serde_jcs::to_string(&payload) {
        Ok(body) => body,
        Err(error) => {
            return invalid_input(format!("cursor is not canonicalizable (RFC 8785): {error}"))
        }
    };
    let encoded = format!("{prefix}{body}");
    if encoded.len() > 4096 {
        return invalid_input("cursor exceeds 4096 UTF-8 bytes");
    }
    SpokeResult::Ok(encoded)
}

/// Decode a live-page cursor, refusing `CursorInvalid` unless it is the canonical encoding of
/// exactly the six bound members.
fn decode_page_cursor(raw: &str) -> SpokeResult<PageCursor> {
    decode_page_cursor_with(PAGE_CURSOR_PREFIX, raw)
}

/// Decode a cursor under `prefix`, refusing `CursorInvalid` unless it is the canonical encoding of
/// exactly the six bound members. Nothing here compares the binding: the caller does, so a cursor
/// that is well-formed but names another read is still refused by the same code.
fn decode_page_cursor_with(prefix: &str, raw: &str) -> SpokeResult<PageCursor> {
    let Some(body) = raw.strip_prefix(prefix) else {
        return cursor_invalid(format!("cursor prefix is not {prefix}"));
    };
    if raw.len() > 4096 {
        return cursor_invalid("cursor exceeds 4096 UTF-8 bytes");
    }
    let parsed: Value = match serde_json::from_str(body) {
        Ok(parsed) => parsed,
        Err(_) => return cursor_invalid("cursor body is not JSON"),
    };
    let Some(object) = parsed.as_object() else {
        return cursor_invalid("cursor body is not an object");
    };
    if object.len() != PAGE_CURSOR_KEYS.len() {
        return cursor_invalid("cursor carries an unexpected member");
    }
    match serde_jcs::to_string(&parsed) {
        Ok(canonical) if canonical == body => {}
        Ok(_) => return cursor_invalid("cursor body is not canonical (RFC 8785)"),
        Err(_) => return cursor_invalid("cursor body is not canonical (RFC 8785)"),
    }
    let member = |name: &str| object.get(name).and_then(Value::as_str).map(str::to_owned);
    let (
        Some(principal_id),
        Some(space_id),
        Some(collection),
        Some(predicate_digest),
        Some(after_entry_id),
        Some(snapshot_digest),
    ) = (
        member("principal_id"),
        member("space_id"),
        member("collection"),
        member("predicate_digest"),
        member("after_entry_id"),
        member("snapshot_digest"),
    )
    else {
        return cursor_invalid("cursor carries an unexpected member");
    };
    SpokeResult::Ok(PageCursor {
        principal_id,
        space_id,
        collection,
        predicate_digest,
        after_entry_id,
        snapshot_digest,
    })
}

fn internal_error_string<T>(error: &sqlx::Error) -> SpokeResult<T> {
    internal(format!("knowledge storage is unavailable: {error}"))
}

/// The one BLAKE3 walk a page, a recall pin and a recall release fold: the collection, the read
/// predicate, every admitted live non-`spec` `(entry_id, revision)` pair in `entry_id ASC` order,
/// then the live covering `(grant_id, revision)` pairs. Two reads agree on the snapshot only when
/// every part agrees, so a moved row, a moved covering grant or another predicate is a different
/// digest.
struct KnowledgeDigest {
    hasher: blake3::Hasher,
}

impl KnowledgeDigest {
    fn new(collection: &str, predicate: &str) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(collection.as_bytes());
        hasher.update(&[0]);
        hasher.update(predicate.as_bytes());
        hasher.update(&[0]);
        Self { hasher }
    }

    fn admit(&mut self, entry_id: &str, revision: i64) {
        self.hasher.update(entry_id.as_bytes());
        self.hasher.update(&[0]);
        self.hasher.update(&revision.to_le_bytes());
    }

    /// A retired row's snapshot binds its lifecycle relation columns as well as identity and
    /// revision, so a `superseded_by`/`revoked_at` change at a fixed revision moves the digest.
    fn admit_retired(
        &mut self,
        entry_id: &str,
        revision: i64,
        superseded_by: Option<&str>,
        revoked_at: Option<&str>,
    ) {
        self.admit(entry_id, revision);
        for value in [superseded_by, revoked_at] {
            match value {
                Some(value) => {
                    self.hasher.update(&[1]);
                    self.hasher.update(value.as_bytes());
                }
                None => {
                    self.hasher.update(&[0]);
                }
            }
        }
        self.hasher.update(&[0]);
    }

    fn grants(&mut self, revisions: &[(String, i64)]) {
        for (grant_id, revision) in revisions {
            self.hasher.update(grant_id.as_bytes());
            self.hasher.update(&[0]);
            self.hasher.update(&revision.to_le_bytes());
        }
    }

    /// The digest a `kp1.` cursor carries.
    fn finish(self) -> String {
        self.hasher.finalize().to_hex()[..32].to_string()
    }
}

/// One token is charged per UTF-8 byte of the serialized item: the pack rule the workflow applies
/// to the Memory slot too.
fn serialized_len(entry: &KnowledgeEntry) -> SpokeResult<usize> {
    match serde_json::to_string(entry) {
        Ok(serialized) => SpokeResult::Ok(serialized.len()),
        Err(error) => invalid_input(format!("a knowledge entry is not serializable: {error}")),
    }
}

// Test-only observation of the two costs a pin must never pay: hydrating a decoded page, and
// holding a decoded page at all. Both are thread-local, so a parallel test in the same binary
// cannot move the counter a regression reads.
#[cfg(test)]
thread_local! {
    static PACKED_PAGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static HYDRATED_PAGES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The `(packed, hydrated)` page counts this thread observed since it was last reset.
#[cfg(test)]
fn observed_pages() -> (usize, usize) {
    (
        PACKED_PAGES.with(std::cell::Cell::get),
        HYDRATED_PAGES.with(std::cell::Cell::get),
    )
}

/// Start this thread's page counts over: a regression counts only its own read.
#[cfg(test)]
fn reset_observed_pages() {
    PACKED_PAGES.with(|count| count.set(0));
    HYDRATED_PAGES.with(|count| count.set(0));
}

/// One live row's admission, and the only place a page, a pin and a release agree on what an
/// admitted row is: `digest` folds the row's `(entry_id, revision)` pair in walk order, and the
/// decoded entry is returned only to a caller that needs it.
///
/// The payload is the only place the disclosure record lives, so admission decodes it; the
/// admitted set is the list's own predicate, never a read-local second rule. A withheld row folds
/// nothing and decodes into nothing the caller can keep.
fn admit_row(
    digest: &mut KnowledgeDigest,
    scope: &Scope,
    entry_id: &str,
    revision: i64,
    payload: &str,
) -> SpokeResult<Option<KnowledgeEntry>> {
    let entry = match decode(payload) {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
        SpokeResult::Ok(admitted) if admitted.is_empty() => SpokeResult::Ok(None),
        SpokeResult::Ok(_) => {
            digest.admit(entry_id, revision);
            SpokeResult::Ok(Some(entry))
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Fold `collection`'s admitted live non-document sequence in `entry_id ASC` order, one row at a
/// time: a single streaming statement, one payload decode and one disclosure decision per live
/// row, no decoded page and no cognition hydration.
///
/// This is the pin's walk. It retains no `KnowledgeEntry` value beyond the row being folded, so
/// its retained memory is `O(1)` in the collection's size while it still folds the digest
/// [`knowledge_entry_page`] carries.
async fn fold_admitted(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    scope: &Scope,
    exclude_entry_id: Option<&str>,
    digest: &mut KnowledgeDigest,
    mut visit: impl FnMut(&str, i64, &KnowledgeEntry) -> SpokeResult<()>,
) -> SpokeResult<()> {
    let mut rows = sqlx::query_as::<_, (String, i64, String)>(
        "SELECT entry_id, revision, payload FROM knowledge_entries \
         WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
           AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
         ORDER BY entry_id ASC",
    )
    .bind(collection)
    .fetch(&mut **tx);
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let (entry_id, revision, payload) = match row {
            Ok(row) => row,
            Err(error) => return internal_error_string(&error),
        };
        match admit_row(digest, scope, &entry_id, revision, &payload) {
            SpokeResult::Ok(Some(entry)) => {
                // The excluded carrier still folds into the snapshot digest so page cursors
                // keep agreeing, but it is never offered to the caller's walk.
                if exclude_entry_id == Some(entry_id.as_str()) {
                    continue;
                }
                if let SpokeResult::Reject(reject) = visit(&entry_id, revision, &entry) {
                    return SpokeResult::Reject(reject);
                }
            }
            SpokeResult::Ok(None) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    SpokeResult::Ok(())
}

/// The first page of a collection's live non-document rows: the keyset's head, which the
/// primary key seeks directly.
const PAGE_FIRST_SQL: &str = "SELECT entry_id, revision, payload FROM knowledge_entries \
     WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
       AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
     ORDER BY entry_id ASC LIMIT ?";

/// One continuation page: `entry_id > ?` seeks the primary key from the predecessor's last row
/// instead of scanning the collection from its start, so a page costs its own rows.
const PAGE_CONTINUATION_SQL: &str = "SELECT entry_id, revision, payload FROM knowledge_entries \
     WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
       AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
       AND entry_id > ? \
     ORDER BY entry_id ASC LIMIT ?";

/// Visit `collection`'s admitted live non-document sequence in `entry_id ASC` order, in bounded
/// keyset pages of `page_size` rows: one payload decode and one disclosure decision per live row,
/// and at most `page_size` decoded entries resident at a time.
///
/// This is the release's walk: `visit` sees each admitted row in sequence order, after its page
/// was hydrated, so the bytes it measures are the bytes the pack carries. The digest is folded by
/// the same [`admit_row`] the pin uses, before hydration.
///
/// `keep` decides, per admitted row and on its decoded form, whether the caller could still use
/// it: a row it declines is folded and dropped, never retained and never hydrated. A page that
/// retains nothing is never hydrated, so a release whose budget is spent — or whose cursor already
/// passed the page — pays only the digest. A declined row never latches the walk: a later, smaller
/// row may still fit.
#[allow(clippy::too_many_arguments)]
async fn page_admitted(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    scope: &Scope,
    exclude_entry_id: Option<&str>,
    page_size: usize,
    mut keep: impl FnMut(&str, &KnowledgeEntry) -> SpokeResult<bool>,
    digest: &mut KnowledgeDigest,
    mut visit: impl FnMut(&str, i64, &KnowledgeEntry) -> SpokeResult<()>,
) -> SpokeResult<()> {
    let mut after: Option<String> = None;
    loop {
        // The head and a continuation are different statements: the continuation's `entry_id > ?`
        // seeks the primary key from its predecessor, where the first page's keyset head does.
        let rows: Result<Vec<(String, i64, String)>, sqlx::Error> = match after.as_deref() {
            None => {
                sqlx::query_as(PAGE_FIRST_SQL)
                    .bind(collection)
                    .bind(page_size as i64)
                    .fetch_all(&mut **tx)
                    .await
            }
            Some(after) => {
                sqlx::query_as(PAGE_CONTINUATION_SQL)
                    .bind(collection)
                    .bind(after)
                    .bind(page_size as i64)
                    .fetch_all(&mut **tx)
                    .await
            }
        };
        let rows = match rows {
            Ok(rows) => rows,
            Err(error) => return internal_error_string(&error),
        };
        // The fetched keys are what the next page starts after, whether or not disclosure admits
        // them: a long withheld run advances the walk instead of restarting it.
        let exhausted = rows.len() < page_size;
        let next_after = rows.last().map(|(entry_id, _, _)| entry_id.clone());
        let mut admitted: Vec<(String, i64)> = Vec::with_capacity(rows.len());
        let mut entries: Vec<KnowledgeEntry> = Vec::with_capacity(rows.len());
        for (entry_id, revision, payload) in rows {
            match admit_row(digest, scope, &entry_id, revision, &payload) {
                SpokeResult::Ok(Some(entry)) => {
                    if exclude_entry_id == Some(entry_id.as_str()) {
                        continue;
                    }
                    match keep(&entry_id, &entry) {
                        SpokeResult::Ok(true) => {
                            admitted.push((entry_id, revision));
                            entries.push(entry);
                        }
                        SpokeResult::Ok(false) => {}
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                }
                SpokeResult::Ok(None) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        if !entries.is_empty() {
            #[cfg(test)]
            {
                PACKED_PAGES.with(|count| count.set(count.get() + 1));
                HYDRATED_PAGES.with(|count| count.set(count.get() + 1));
            }
            if let SpokeResult::Reject(reject) =
                hydrate_cognition_records(tx, collection, &mut entries, &SnapshotSeam::default())
                    .await
            {
                return SpokeResult::Reject(reject);
            }
            for ((entry_id, revision), entry) in admitted.iter().zip(&entries) {
                if let SpokeResult::Reject(reject) = visit(entry_id, *revision, entry) {
                    return SpokeResult::Reject(reject);
                }
            }
        }
        match next_after {
            Some(next) if !exhausted => after = Some(next),
            _ => return SpokeResult::Ok(()),
        }
    }
}

/// What a recall pin fixed about the Knowledge set: the snapshot digest a cursor and the release
/// both bind, and the row a supplied `kp1.` cursor names, where the release starts packing.
pub struct KnowledgePin {
    pub snapshot_digest: String,
    pub after_entry_id: Option<String>,
}

/// The one streaming read a recall pin makes.
pub struct KnowledgePinQuery<'a> {
    pub collection: &'a str,
    pub principal_id: &'a str,
    pub space_id: &'a str,
    pub scope: &'a Scope,
    /// The caller's opaque `kp1.` cursor, when the plan carried one.
    pub cursor: Option<&'a str>,
    pub grant_revisions: &'a [(String, i64)],
    /// The registered cognition carrier `knowledge_release` must not pack. Kept on this query for
    /// symmetry and source compatibility with [`KnowledgeReleaseQuery`]; `knowledge_pin` accepts
    /// it but never removes that row from the snapshot digest or cursor validation — every
    /// admitted row, including the carrier, folds into the digest so `kp1.` page cursors and
    /// recall pins share one snapshot — and a cursor naming an admitted carrier is accepted. The
    /// exclusion is applied only when `knowledge_release` packs entries and charges tokens.
    pub exclude_entry_id: Option<&'a str>,
}

/// Pin the collection's whole admitted sequence without retaining a single entry: the same digest
/// [`knowledge_entry_page`] carries, over the same predicate and covering grants.
///
/// A supplied cursor is validated against the read it was issued for and against this pinned
/// digest; anything else answers `CursorInvalid` rather than restarting or skipping.
pub async fn knowledge_pin(
    tx: &mut Transaction<'_, Sqlite>,
    query: &KnowledgePinQuery<'_>,
) -> SpokeResult<KnowledgePin> {
    let predicate = match predicate_digest(query.scope) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let cursor = match query.cursor {
        Some(raw) => match decode_page_cursor(raw) {
            SpokeResult::Ok(cursor) => {
                if cursor.principal_id != query.principal_id
                    || cursor.space_id != query.space_id
                    || cursor.collection != query.collection
                    || cursor.predicate_digest != predicate
                {
                    return cursor_invalid("cursor was issued for another read");
                }
                Some(cursor)
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        None => None,
    };
    let after = cursor.as_ref().map(|cursor| cursor.after_entry_id.clone());
    let mut digest = KnowledgeDigest::new(query.collection, &predicate);
    let mut saw_after = after.is_none();
    // The pin folds every admitted row — including any carrier named by `exclude_entry_id` — so
    // its snapshot digest and cursor validation match `knowledge_entry_page` and the release;
    // the exclusion applies only when `knowledge_release` packs entries.
    let walked = fold_admitted(
        tx,
        query.collection,
        query.scope,
        None,
        &mut digest,
        |entry_id, _, _| {
            if !saw_after {
                saw_after = Some(entry_id) == after.as_deref();
            }
            SpokeResult::Ok(())
        },
    )
    .await;
    if let SpokeResult::Reject(reject) = walked {
        return SpokeResult::Reject(reject);
    }
    digest.grants(query.grant_revisions);
    let snapshot_digest = digest.finish();
    if let Some(cursor) = &cursor {
        if cursor.snapshot_digest != snapshot_digest {
            return cursor_invalid("the authorized set changed since the cursor was issued");
        }
        if !saw_after {
            return cursor_invalid("cursor no longer names a row in this read");
        }
    }
    SpokeResult::Ok(KnowledgePin {
        snapshot_digest,
        after_entry_id: after,
    })
}

/// The Knowledge a recall release packed, in collection order, and the bytes it charged.
pub struct KnowledgeRelease {
    pub entries: Vec<KnowledgeEntry>,
    pub tokens_used: usize,
    pub snapshot_digest: String,
}

/// The one streaming read a recall release makes.
pub struct KnowledgeReleaseQuery<'a> {
    pub collection: &'a str,
    pub scope: &'a Scope,
    pub grant_revisions: &'a [(String, i64)],
    /// Rows per page step: `1..=SERVED_KNOWLEDGE_LIST_LIMIT`.
    pub page_size: usize,
    /// Where packing starts: after the row a pinned cursor named, or from the first row.
    pub after_entry_id: Option<&'a str>,
    /// The bytes left after the Memory slot; a row that does not fit is dropped, never cut.
    pub budget: usize,
    /// Optional lexical recall query. When non-empty (after tokenization) and no keyset cursor
    /// (`after_entry_id`) is active, admitted rows are ranked deterministically by
    /// `(score DESC, entry_id ASC)` while the snapshot digest still folds in strict
    /// `entry_id ASC` order.
    pub query: Option<&'a str>,
    /// The registered cognition carrier, excluded from the packed entries and `tokens_used` on
    /// every path (plain, cursor, ranked and its follow-up pass) while the snapshot digest still
    /// folds it.
    pub exclude_entry_id: Option<&'a str>,
}

/// Stream the admitted sequence into the remaining byte budget and fold the same digest the pin
/// folded, so the caller can refuse a snapshot that moved before it releases anything.
pub async fn knowledge_release(
    tx: &mut Transaction<'_, Sqlite>,
    query: &KnowledgeReleaseQuery<'_>,
) -> SpokeResult<KnowledgeRelease> {
    if query.page_size == 0 || query.page_size > SERVED_KNOWLEDGE_LIST_LIMIT {
        return invalid_input(format!(
            "a recall page is 1 to {SERVED_KNOWLEDGE_LIST_LIMIT} rows"
        ));
    }
    let predicate = match predicate_digest(query.scope) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut terms = query.query.map(query_terms).unwrap_or_default();
    terms.truncate(mindcore_base::tokenize::MAX_QUERY_TERMS);
    if !terms.is_empty() && query.after_entry_id.is_none() {
        return knowledge_release_ranked(tx, query, &predicate, &terms).await;
    }
    use std::sync::atomic::{AtomicUsize, Ordering};

    let mut digest = KnowledgeDigest::new(query.collection, &predicate);
    let mut entries = Vec::new();
    let mut tokens_used = 0usize;
    // The bytes the authoritative pack decision has charged, published to the pre-filter below.
    let spent = AtomicUsize::new(0);
    // The pre-filter that keeps a page from being hydrated for nothing: a row whose decoded size
    // already exceeds the bytes left — or a read whose budget is spent, or a row behind the pinned
    // cursor — cannot contribute, and hydration only adds cognition records, so its measured size
    // never shrinks. Declining one row never latches the walk: a later, smaller row may still fit.
    // It never accounts; the authoritative decision runs on the hydrated entry, because hydration
    // changes the measured bytes.
    let keep = |entry_id: &str, entry: &KnowledgeEntry| {
        let used = spent.load(Ordering::Relaxed);
        if used == query.budget || query.after_entry_id.is_some_and(|after| entry_id <= after) {
            return SpokeResult::Ok(false);
        }
        match serialized_len(entry) {
            SpokeResult::Ok(size) => SpokeResult::Ok(size <= query.budget - used),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    };
    let walked = page_admitted(
        tx,
        query.collection,
        query.scope,
        query.exclude_entry_id,
        query.page_size,
        keep,
        &mut digest,
        |entry_id, _, entry| {
            if query.after_entry_id.is_some_and(|after| entry_id <= after) {
                return SpokeResult::Ok(());
            }
            let size = match serialized_len(entry) {
                SpokeResult::Ok(size) => size,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            if size <= query.budget.saturating_sub(tokens_used) {
                tokens_used += size;
                entries.push(entry.clone());
            }
            spent.store(tokens_used, Ordering::Relaxed);
            SpokeResult::Ok(())
        },
    )
    .await;
    if let SpokeResult::Reject(reject) = walked {
        return SpokeResult::Reject(reject);
    }
    digest.grants(query.grant_revisions);
    SpokeResult::Ok(KnowledgeRelease {
        entries,
        tokens_used,
        snapshot_digest: digest.finish(),
    })
}

/// Compact per-entry ranking metadata retained during a digest or follow-up walk.
#[derive(Debug, Eq, PartialEq)]
struct RankedCandidate {
    entry_id: String,
    score: usize,
    base_size: usize,
}

/// Compare two candidates in best-first order: `(score DESC, entry_id ASC)`.
fn cmp_best_first(left: &RankedCandidate, right: &RankedCandidate) -> std::cmp::Ordering {
    right
        .score
        .cmp(&left.score)
        .then_with(|| left.entry_id.cmp(&right.entry_id))
}

/// Max-heap wrapper that pops the worst-ranked candidate first (lowest score, then
/// lexicographically largest `entry_id`).
#[derive(Eq, PartialEq)]
struct WorstFirstCandidate(RankedCandidate);

impl Ord for WorstFirstCandidate {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        cmp_best_first(&self.0, &other.0)
    }
}

impl PartialOrd for WorstFirstCandidate {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

fn record_min(slot: &mut Option<usize>, size: usize) {
    *slot = Some(slot.map_or(size, |current| current.min(size)));
}

/// Byte-budgeted candidate collector keeping only enough top-ranked `matched` rows and earliest
/// `unmatched` rows to cover `budget` bytes of serialized lower bounds (`base_size`).
///
/// Both `matched_base_bytes` and `unmatched_base_bytes` stay strictly under `2 * budget` (since
/// callers filter out `base_size > budget`). Whenever a candidate is evicted or skipped, the
/// smallest dropped `base_size` is recorded so the caller can run a follow-up pass only in the
/// rare case where leftover budget can actually accommodate an evicted entry.
struct BoundedRankedSet {
    budget: usize,
    matched: std::collections::BinaryHeap<WorstFirstCandidate>,
    matched_base_bytes: usize,
    evicted_matched_min_size: Option<usize>,
    unmatched: Vec<RankedCandidate>,
    unmatched_base_bytes: usize,
    evicted_unmatched_min_size: Option<usize>,
}

impl BoundedRankedSet {
    fn new(budget: usize) -> Self {
        Self {
            budget,
            matched: std::collections::BinaryHeap::new(),
            matched_base_bytes: 0,
            evicted_matched_min_size: None,
            unmatched: Vec::new(),
            unmatched_base_bytes: 0,
            evicted_unmatched_min_size: None,
        }
    }

    fn push_matched(&mut self, candidate: RankedCandidate) {
        if self.matched_base_bytes >= self.budget {
            match self.matched.peek() {
                Some(worst) if cmp_best_first(&candidate, &worst.0).is_ge() => {
                    record_min(&mut self.evicted_matched_min_size, candidate.base_size);
                    return;
                }
                None => {
                    record_min(&mut self.evicted_matched_min_size, candidate.base_size);
                    return;
                }
                Some(_) => {}
            }
        }
        self.matched_base_bytes = self.matched_base_bytes.saturating_add(candidate.base_size);
        self.matched.push(WorstFirstCandidate(candidate));
        while let Some(worst) = self.matched.peek() {
            if self.matched_base_bytes.saturating_sub(worst.0.base_size) >= self.budget {
                let evicted = self.matched.pop().expect("peeked candidate exists").0;
                self.matched_base_bytes = self.matched_base_bytes.saturating_sub(evicted.base_size);
                record_min(&mut self.evicted_matched_min_size, evicted.base_size);
            } else {
                break;
            }
        }
    }

    fn push_unmatched(&mut self, candidate: RankedCandidate) {
        if self.unmatched_base_bytes >= self.budget {
            record_min(&mut self.evicted_unmatched_min_size, candidate.base_size);
            return;
        }
        self.unmatched_base_bytes = self
            .unmatched_base_bytes
            .saturating_add(candidate.base_size);
        self.unmatched.push(candidate);
    }

    /// Return retained matched candidates ordered best-first `(score DESC, entry_id ASC)`.
    fn take_matched_sorted(&mut self) -> Vec<RankedCandidate> {
        let heap = std::mem::take(&mut self.matched);
        self.matched_base_bytes = 0;
        heap.into_sorted_vec()
            .into_iter()
            .map(|item| item.0)
            .collect()
    }
}

/// Stream admitted live non-document rows in `entry_id ASC` order (optionally strictly after
/// `after_entry_id`) without re-folding the snapshot digest. Used only for the rare follow-up
/// pass when retained candidates did not exhaust `budget` and an evicted candidate can fit.
async fn stream_admitted(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    scope: &Scope,
    after_entry_id: Option<&str>,
    exclude_entry_id: Option<&str>,
    mut visit: impl FnMut(&str, &KnowledgeEntry) -> SpokeResult<()>,
) -> SpokeResult<()> {
    let mut rows = match after_entry_id {
        None => sqlx::query_as::<_, (String, String)>(
            "SELECT entry_id, payload FROM knowledge_entries \
             WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
               AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
             ORDER BY entry_id ASC",
        )
        .bind(collection)
        .fetch(&mut **tx),
        Some(after) => sqlx::query_as::<_, (String, String)>(
            "SELECT entry_id, payload FROM knowledge_entries \
             WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
               AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
               AND entry_id > ? \
             ORDER BY entry_id ASC",
        )
        .bind(collection)
        .bind(after)
        .fetch(&mut **tx),
    };
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let (entry_id, payload) = match row {
            Ok(row) => row,
            Err(error) => return internal_error_string(&error),
        };
        if exclude_entry_id == Some(entry_id.as_str()) {
            continue;
        }
        let entry = match decode(&payload) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
            SpokeResult::Ok(admitted) if !admitted.is_empty() => {
                if let SpokeResult::Reject(reject) = visit(&entry_id, &entry) {
                    return SpokeResult::Reject(reject);
                }
            }
            SpokeResult::Ok(_) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    SpokeResult::Ok(())
}

/// Rank admitted entries deterministically against `terms` while folding the snapshot digest in
/// strict `entry_id ASC` order, then fetch/hydrate matching entries before zero-score entries.
///
/// Retained candidate metadata is bounded by `query.budget` (rather than collection size). If
/// packing leaves unused budget (for example because a candidate was skipped for `base_size` or
/// grew during cognition hydration) and a previously evicted candidate has `base_size <=
/// remaining`, a follow-up pass resumes strictly after the previous worst rank / last id inside
/// the same pinned read transaction so output stays identical to an unbounded sort.
async fn knowledge_release_ranked(
    tx: &mut Transaction<'_, Sqlite>,
    query: &KnowledgeReleaseQuery<'_>,
    predicate: &str,
    terms: &[String],
) -> SpokeResult<KnowledgeRelease> {
    let has_single_cjk = terms.iter().any(|term| is_single_cjk_term(term));
    let mut digest = KnowledgeDigest::new(query.collection, predicate);
    let mut candidates = BoundedRankedSet::new(query.budget);

    // Fold every admitted row in strict `entry_id ASC` order so `snapshot_digest` stays
    // byte-identical to `knowledge_pin` and `kp1.` cursors.
    let walked = fold_admitted(
        tx,
        query.collection,
        query.scope,
        query.exclude_entry_id,
        &mut digest,
        |entry_id, _, entry| {
            if query.budget == 0 {
                return SpokeResult::Ok(());
            }
            let base_size = match serialized_len(entry) {
                SpokeResult::Ok(size) => size,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            // Hydration only appends cognition records, so `base_size` is a lower bound on the
            // packed byte cost: an entry already above `budget` can never fit.
            if base_size > query.budget {
                return SpokeResult::Ok(());
            }
            let score = match score_knowledge_entry(entry, terms, has_single_cjk) {
                SpokeResult::Ok(score) => score,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let candidate = RankedCandidate {
                entry_id: entry_id.to_owned(),
                score,
                base_size,
            };
            if score > 0 {
                candidates.push_matched(candidate);
            } else {
                candidates.push_unmatched(candidate);
            }
            SpokeResult::Ok(())
        },
    )
    .await;
    if let SpokeResult::Reject(reject) = walked {
        return SpokeResult::Reject(reject);
    }
    digest.grants(query.grant_revisions);
    let snapshot_digest = digest.finish();

    if query.budget == 0 {
        return SpokeResult::Ok(KnowledgeRelease {
            entries: Vec::new(),
            tokens_used: 0,
            snapshot_digest,
        });
    }

    let mut entries = Vec::new();
    let mut tokens_used = 0usize;

    // 1. Pack matching entries ordered by `(score DESC, entry_id ASC)`.
    let matched = candidates.take_matched_sorted();
    let mut matched_floor = matched.last().map(|c| RankedCandidate {
        entry_id: c.entry_id.clone(),
        score: c.score,
        base_size: 0,
    });
    let mut evicted_matched_min = candidates.evicted_matched_min_size;
    if let SpokeResult::Reject(reject) = pack_ranked_candidates(
        tx,
        query.collection,
        &matched,
        query.page_size,
        query.budget,
        &mut tokens_used,
        &mut entries,
    )
    .await
    {
        return SpokeResult::Reject(reject);
    }
    drop(matched);

    // Rare follow-up pass: only triggered when leftover budget can accommodate an evicted match.
    while tokens_used < query.budget {
        let remaining = query.budget - tokens_used;
        if !evicted_matched_min.is_some_and(|min| min <= remaining) {
            break;
        }
        let Some(ref floor) = matched_floor else {
            break;
        };
        let mut next = BoundedRankedSet::new(remaining);
        let streamed = stream_admitted(
            tx,
            query.collection,
            query.scope,
            None,
            query.exclude_entry_id,
            |entry_id, entry| {
                let base_size = match serialized_len(entry) {
                    SpokeResult::Ok(size) => size,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if base_size > remaining {
                    return SpokeResult::Ok(());
                }
                let score = match score_knowledge_entry(entry, terms, has_single_cjk) {
                    SpokeResult::Ok(score) => score,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if score == 0 {
                    return SpokeResult::Ok(());
                }
                let candidate = RankedCandidate {
                    entry_id: entry_id.to_owned(),
                    score,
                    base_size,
                };
                if cmp_best_first(&candidate, floor).is_gt() {
                    next.push_matched(candidate);
                }
                SpokeResult::Ok(())
            },
        )
        .await;
        if let SpokeResult::Reject(reject) = streamed {
            return SpokeResult::Reject(reject);
        }
        let next_matched = next.take_matched_sorted();
        if next_matched.is_empty() {
            break;
        }
        matched_floor = next_matched.last().map(|c| RankedCandidate {
            entry_id: c.entry_id.clone(),
            score: c.score,
            base_size: 0,
        });
        evicted_matched_min = next.evicted_matched_min_size;
        if let SpokeResult::Reject(reject) = pack_ranked_candidates(
            tx,
            query.collection,
            &next_matched,
            query.page_size,
            query.budget,
            &mut tokens_used,
            &mut entries,
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
    }

    // 2. Pack zero-score fallback entries in `entry_id ASC` order.
    if tokens_used < query.budget {
        let unmatched = std::mem::take(&mut candidates.unmatched);
        let mut last_unmatched_id = unmatched.last().map(|c| c.entry_id.clone());
        let mut evicted_unmatched_min = candidates.evicted_unmatched_min_size;
        if let SpokeResult::Reject(reject) = pack_ranked_candidates(
            tx,
            query.collection,
            &unmatched,
            query.page_size,
            query.budget,
            &mut tokens_used,
            &mut entries,
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        drop(unmatched);

        while tokens_used < query.budget {
            let remaining = query.budget - tokens_used;
            if !evicted_unmatched_min.is_some_and(|min| min <= remaining) {
                break;
            }
            let Some(ref after_id) = last_unmatched_id else {
                break;
            };
            let mut next = BoundedRankedSet::new(remaining);
            let streamed = stream_admitted(
                tx,
                query.collection,
                query.scope,
                Some(after_id.as_str()),
                query.exclude_entry_id,
                |entry_id, entry| {
                    let base_size = match serialized_len(entry) {
                        SpokeResult::Ok(size) => size,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    if base_size > remaining {
                        return SpokeResult::Ok(());
                    }
                    let score = match score_knowledge_entry(entry, terms, has_single_cjk) {
                        SpokeResult::Ok(score) => score,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    if score == 0 {
                        next.push_unmatched(RankedCandidate {
                            entry_id: entry_id.to_owned(),
                            score: 0,
                            base_size,
                        });
                    }
                    SpokeResult::Ok(())
                },
            )
            .await;
            if let SpokeResult::Reject(reject) = streamed {
                return SpokeResult::Reject(reject);
            }
            if next.unmatched.is_empty() {
                break;
            }
            last_unmatched_id = next.unmatched.last().map(|c| c.entry_id.clone());
            evicted_unmatched_min = next.evicted_unmatched_min_size;
            if let SpokeResult::Reject(reject) = pack_ranked_candidates(
                tx,
                query.collection,
                &next.unmatched,
                query.page_size,
                query.budget,
                &mut tokens_used,
                &mut entries,
            )
            .await
            {
                return SpokeResult::Reject(reject);
            }
        }
    }

    SpokeResult::Ok(KnowledgeRelease {
        entries,
        tokens_used,
        snapshot_digest,
    })
}

async fn pack_ranked_candidates(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    candidates: &[RankedCandidate],
    page_size: usize,
    budget: usize,
    tokens_used: &mut usize,
    entries: &mut Vec<KnowledgeEntry>,
) -> SpokeResult<()> {
    let mut batch_ids: Vec<&str> = Vec::with_capacity(page_size);
    let mut projected = 0usize;

    for candidate in candidates {
        let remaining = budget.saturating_sub(*tokens_used);
        if remaining == 0 {
            break;
        }
        if candidate.base_size > remaining {
            continue;
        }
        batch_ids.push(&candidate.entry_id);
        projected = projected.saturating_add(candidate.base_size);
        if batch_ids.len() == page_size || projected >= remaining {
            if let SpokeResult::Reject(reject) =
                pack_ranked_batch(tx, collection, &batch_ids, budget, tokens_used, entries).await
            {
                return SpokeResult::Reject(reject);
            }
            batch_ids.clear();
            projected = 0;
        }
    }
    if !batch_ids.is_empty() && *tokens_used < budget {
        if let SpokeResult::Reject(reject) =
            pack_ranked_batch(tx, collection, &batch_ids, budget, tokens_used, entries).await
        {
            return SpokeResult::Reject(reject);
        }
    }
    SpokeResult::Ok(())
}

async fn pack_ranked_batch(
    tx: &mut Transaction<'_, Sqlite>,
    collection: &str,
    batch_ids: &[&str],
    budget: usize,
    tokens_used: &mut usize,
    entries: &mut Vec<KnowledgeEntry>,
) -> SpokeResult<()> {
    let ids_json = match serde_json::to_string(batch_ids) {
        Ok(ids) => ids,
        Err(error) => return internal(format!("ranked entry ids could not be rendered: {error}")),
    };
    let rows: Result<Vec<(String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT entry_id, payload FROM knowledge_entries \
         WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
           AND entry_id IN (SELECT value FROM json_each(?))",
    )
    .bind(collection)
    .bind(ids_json)
    .fetch_all(&mut **tx)
    .await;
    let rows = match rows {
        Ok(rows) => rows,
        Err(error) => return internal_error_string(&error),
    };
    let mut by_id: HashMap<String, KnowledgeEntry> = HashMap::with_capacity(rows.len());
    for (entry_id, payload) in rows {
        let entry = match decode(&payload) {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        by_id.insert(entry_id, entry);
    }
    let mut batch_entries: Vec<KnowledgeEntry> = Vec::with_capacity(batch_ids.len());
    for &entry_id in batch_ids {
        let Some(entry) = by_id.remove(entry_id) else {
            return internal(format!(
                "ranked knowledge entry {entry_id} vanished inside pinned snapshot"
            ));
        };
        batch_entries.push(entry);
    }
    #[cfg(test)]
    {
        PACKED_PAGES.with(|count| count.set(count.get() + 1));
        HYDRATED_PAGES.with(|count| count.set(count.get() + 1));
    }
    if let SpokeResult::Reject(reject) =
        hydrate_cognition_records(tx, collection, &mut batch_entries, &SnapshotSeam::default())
            .await
    {
        return SpokeResult::Reject(reject);
    }
    for entry in batch_entries {
        let remaining = budget.saturating_sub(*tokens_used);
        if remaining == 0 {
            break;
        }
        let size = match serialized_len(&entry) {
            SpokeResult::Ok(size) => size,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if size <= remaining {
            *tokens_used += size;
            entries.push(entry);
        }
    }
    SpokeResult::Ok(())
}

/// Pure, deterministic lexical match count over an entry's identifier, canonical name, type,
/// owner, and body string values (excluding JSON object keys to avoid matching schema field names).
///
/// Propagates body serialization failures instead of silently scoring an entry without its body.
fn score_knowledge_entry(
    entry: &KnowledgeEntry,
    terms: &[String],
    has_single_cjk: bool,
) -> SpokeResult<usize> {
    if terms.is_empty() {
        return SpokeResult::Ok(0);
    }
    let mut tokens = BTreeSet::new();
    let mut cjk_chars = BTreeSet::new();
    let mut visit = |text: &str| {
        for token in tokenize(text) {
            tokens.insert(token);
        }
        if has_single_cjk {
            for ch in text.chars() {
                if is_cjk_ideograph(ch) {
                    cjk_chars.insert(ch);
                }
            }
        }
    };
    visit(&entry.entry_id);
    visit(&entry.canonical_name);
    visit(&entry.entry_type);
    if let Some(owner) = &entry.owner {
        visit(owner);
    }
    let body_value = match serde_json::to_value(&entry.body) {
        Ok(value) => value,
        Err(error) => {
            return internal(format!(
                "knowledge entry {} body could not be serialized for scoring: {error}",
                entry.entry_id
            ));
        }
    };
    visit_json_strings(&body_value, &mut visit);
    let score = terms
        .iter()
        .filter(|term| {
            if is_single_cjk_term(term) {
                term.chars()
                    .next()
                    .is_some_and(|ch| cjk_chars.contains(&ch))
            } else {
                tokens.contains(term.as_str())
            }
        })
        .count();
    SpokeResult::Ok(score)
}

fn visit_json_strings(value: &Value, visit: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) => visit(text),
        Value::Array(items) => {
            for item in items {
                visit_json_strings(item, visit);
            }
        }
        Value::Object(map) => {
            for item in map.values() {
                visit_json_strings(item, visit);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// One bounded keyset page of `collection`'s live non-document rows under `query.scope`, plus the
/// snapshot digest the next cursor carries.
///
/// The walk is one read transaction. It scans the collection's whole live non-`spec` sequence in
/// `entry_id ASC` order — the same predicate `knowledge_list` uses — and decodes each row's
/// payload to apply the caller's admitted disclosure set, because the disclosure record lives only
/// in that payload. Only admitted rows feed the BLAKE3 digest, so two pages agree on the collection
/// only when they read the same admitted rows; the covering grant revisions and the predicate
/// digest join that state. The rows a page returns are the first `limit` admitted ids after the
/// cursor, kept as decoded entries. The cost is therefore a whole-collection snapshot scan and one
/// payload decode per live row on every page — the design price of a digest that covers the whole
/// admitted set with no second visibility rule — while retained memory follows the limit. List and
/// page enumerate one set: an entry withheld from the caller — another principal's `owner-private`
/// row, any row with a disclosure other than `owner-private`, or a row outside the scope's own
/// refinements — is absent from both.
///
/// A cursor whose binding or snapshot digest differs answers `CursorInvalid`: it never restarts
/// at the beginning and never skips to the next row of a changed collection.
pub async fn knowledge_entry_page(
    tx: &mut Transaction<'_, Sqlite>,
    query: &KnowledgePageQuery<'_>,
) -> SpokeResult<KnowledgeEntryPage> {
    if query.limit == 0 || query.limit > SERVED_KNOWLEDGE_LIST_LIMIT {
        return invalid_input(format!(
            "a page limit is 1 to {SERVED_KNOWLEDGE_LIST_LIMIT} rows"
        ));
    }
    let predicate = match predicate_digest(query.scope) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let cursor = match query.after {
        Some(raw) => match decode_page_cursor(raw) {
            SpokeResult::Ok(cursor) => {
                if cursor.principal_id != query.principal_id
                    || cursor.space_id != query.space_id
                    || cursor.collection != query.collection
                    || cursor.predicate_digest != predicate
                {
                    return cursor_invalid("cursor was issued for another read");
                }
                Some(cursor)
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        },
        None => None,
    };
    let after = cursor.as_ref().map(|c| c.after_entry_id.clone());

    let mut digest = KnowledgeDigest::new(query.collection, &predicate);
    // The cursor's row, then the admitted entries of the page that follows it. Both are decided in
    // the one streaming pass: every live non-document row is decoded for admission and the admitted
    // sequence feeds the digest, while only the page's entries are retained. A page is thus an
    // O(collection) snapshot scan; its retained memory is the limit.
    let mut after_seen = after.is_none();
    let mut has_more = false;
    let mut last_id: Option<String> = None;
    let mut page: Vec<KnowledgeEntry> = Vec::with_capacity(query.limit);
    {
        let mut rows = sqlx::query_as::<_, (String, i64, String)>(
            "SELECT entry_id, revision, payload FROM knowledge_entries \
             WHERE collection = ? AND superseded_by IS NULL AND revoked_at IS NULL \
               AND COALESCE(json_extract(payload, '$.entry_type'), '') <> 'spec' \
             ORDER BY entry_id ASC",
        )
        .bind(query.collection)
        .fetch(&mut **tx);
        while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
            let (entry_id, revision, payload) = match row {
                Ok(row) => row,
                Err(error) => return internal_error_string(&error),
            };
            // The payload is the only place the disclosure record lives, so admission decodes it;
            // the admitted set is the list's own predicate, never a page-local second rule.
            let entry = match decode(&payload) {
                SpokeResult::Ok(entry) => entry,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), query.scope) {
                SpokeResult::Ok(admitted) if admitted.is_empty() => continue,
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
            digest.admit(&entry_id, revision);
            if !after_seen {
                after_seen = Some(entry_id.as_str()) == after.as_deref();
                continue;
            }
            if page.len() == query.limit {
                has_more = true;
                continue;
            }
            last_id = Some(entry_id);
            page.push(entry);
        }
    }
    if !after_seen {
        return cursor_invalid("cursor no longer names a row in this read");
    }
    digest.grants(query.grant_revisions);
    let snapshot_digest = digest.finish();

    if let Some(cursor) = &cursor {
        if cursor.snapshot_digest != snapshot_digest {
            return cursor_invalid("the authorized set changed since the cursor was issued");
        }
    }

    if let SpokeResult::Reject(reject) =
        hydrate_cognition_records(tx, query.collection, &mut page, &SnapshotSeam::default()).await
    {
        return SpokeResult::Reject(reject);
    }
    let next_cursor = match last_id {
        Some(after_entry_id) if has_more => {
            match encode_page_cursor(&PageCursor {
                principal_id: query.principal_id.to_owned(),
                space_id: query.space_id.to_owned(),
                collection: query.collection.to_owned(),
                predicate_digest: predicate,
                after_entry_id,
                snapshot_digest,
            }) {
                SpokeResult::Ok(encoded) => Some(encoded),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        }
        _ => None,
    };
    SpokeResult::Ok(KnowledgeEntryPage {
        entries: page,
        next_cursor,
    })
}
