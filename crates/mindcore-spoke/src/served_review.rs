//! The drift review flow: the explicit decisions a human leaves on a finding, and the one repair
//! that writes a document (`knowledge-derived-views.md` §4, drift review OD-6).
//!
//! **Evidence and a decision stay apart.** A review read rebuilds the finding evidence and joins
//! the decisions on the seven-member key; a decision is authoritative SQLite state that no rebuild
//! drops, reopens or loses. Nothing here is automatic: the projection, the refresh and the rebuild
//! never call this module, so no finding is ever dismissed, accepted or re-anchored without a human
//! asking for it.
//!
//! **Every call is admitted against the document it names.** The caller's own live grant in the
//! scope's space, the Mind's admitted read set and the document's own disclosure record decide
//! whether the document's review state is reachable at all — the same three decisions the cold
//! history path makes, through the same helper. A finding whose owner lives in a collection outside
//! the read set is filtered out of the listing, and a decision about it refuses.
//!
//! **A re-anchor is a decision plus an ordinary write.** The reviewer states the anchor the owner
//! should carry — the document's current version and section — and this face writes the owner
//! through the boundary that already owns it (`ScopedKnowledgePort::put_scoped_knowledge_entry`,
//! CAS-fenced on the revision the reviewer read), then records the `reanchored` decision on the
//! finding's own key. No fifth writer exists: a re-anchor is one Fact write plus one decision row,
//! and the write's own answer (the row and the revision it settled at) is its receipt.
//!
//! Three facts hold the operation together. The owner must be a row the scope may write (the Mind's
//! registered collection); the document head is checked before the write and again after it, so a
//! concurrent publication is either seen first or compensated, never cited as the head; and the
//! operation is recorded in `finding_reanchor_operations` before the write, so a replay is answered
//! from that record rather than from an anchor that happens to already name the target.
//!
//! An owner whose anchor cannot be rewritten through an ordinary boundary refuses by name: a
//! Cognition record is append-only, so its anchor is fixed once committed, and the honest answers
//! there are dismissal or acknowledgement.

use std::sync::Arc;

use chrono::{SecondsFormat, Utc};
use mindcore_base::ids::SpaceId;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore};
use mindcore_sqlite::derived_views::{
    begin_reanchor, clear_reanchor, finish_reanchor, read_reanchor, read_review_items,
    write_decision, Decision, DecisionStatus, FindingKey, ReanchorOperation, ReviewItem,
};
use mindcore_sqlite::{
    admitted_collections_in, bound_caller, bound_tenant, history_document_admitted_in,
    principal_tenant, read_entry, TenantAuthorities, TenantDb,
};
use serde_json::{json, Map, Value};
use spoke_operations::{spoke_reject, ScopedKnowledgePort, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::ExtensionKey;
use spoke_schemas::{KnowledgeEntry, Principal, Scope};
use sqlx::SqlitePool;

use crate::entry::evidence::{rebuild, retained, Unclassifiable};
use crate::entry::TenantRepos;
use crate::served_knowledge::{
    authorize_knowledge, refuse, storage_unavailable, MindKnowledgePort,
};
use crate::{KNOWLEDGE_READ, KNOWLEDGE_WRITE};

/// `details.reason` of a decision that names no finding the document's evidence carries.
pub const FINDING_NOT_FOUND: &str = "FINDING_NOT_FOUND";

/// `details.reason` of a plain decision that claims the re-anchor status.
pub const REANCHOR_NOT_A_DECISION: &str = "REANCHOR_NOT_A_DECISION";

/// `details.reason` of a re-anchor whose owner has no anchor this face may rewrite.
pub const OWNER_NOT_REANCHORABLE: &str = "OWNER_NOT_REANCHORABLE";

/// `details.reason` of a re-anchor naming any version but the document's current head.
pub const TARGET_NOT_HEAD: &str = "TARGET_NOT_HEAD";

/// `details.reason` of a review write whose bound caller is not the reviewer the request carries.
pub const CALLER_MISMATCH: &str = "CALLER_MISMATCH";

/// `details.reason` of a finding key whose shape names no owner this face reads.
pub const FINDING_KEY_INVALID: &str = "FINDING_KEY_INVALID";

/// `details.reason` of a re-anchor whose owner row is outside the collection the scope writes.
pub const OWNER_NOT_IN_SCOPE: &str = "OWNER_NOT_IN_SCOPE";

/// `details.reason` of a re-anchor where another principal owns the operation.
pub const REANCHOR_OWNED_ELSEWHERE: &str = "REANCHOR_OWNED_ELSEWHERE";

/// `details.reason` of a re-anchor whose key already carries a different operation.
pub const REANCHOR_RECORDED: &str = "REANCHOR_RECORDED";

/// `details.reason` of a re-anchor whose owner already names the target and which no operation
/// proves: the anchor was moved by another path, so recording `reanchored` would claim that write.
pub const ALREADY_AT_TARGET: &str = "ALREADY_AT_TARGET";

/// `details.reason` of a re-anchor whose document advanced while its owner was written: the write
/// is compensated and the anchor is left where the reviewer found it.
pub const HEAD_MOVED: &str = "HEAD_MOVED";

/// `details.reason` of an operation that is written but whose owner no longer names its target.
pub const REANCHOR_OWNER_TAKEN: &str = "REANCHOR_OWNER_TAKEN";

/// The extension namespace the Fact anchor rides in (`entry/evidence.rs` §3.1).
const ANCHOR_NAMESPACE: &str = "mindcore";

/// The member of that namespace carrying the document anchor.
const ANCHOR_MEMBER: &str = "document_anchor";

/// One document's findings with their decisions joined, and the decisions no finding carries.
///
/// `orphaned` is the retained half: a decision whose key the recompute no longer produces — the
/// document advanced, or the owner's anchor moved — stays in its table and is reported here, never
/// deleted (§4.3).
#[derive(Debug)]
pub struct Findings {
    pub items: Vec<ReviewItem>,
    pub orphaned: Vec<Decision>,
    /// Anchors whose cited shape no history carries: reported, never compiled (§5.2).
    pub unclassifiable: Vec<Unclassifiable>,
}

/// The anchor a reviewer re-anchors an owner to: the document's head version and the section id
/// (no section anchors the whole document).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnchorTarget {
    pub version: u64,
    pub section: Option<String>,
}

impl AnchorTarget {
    /// The anchor's section as the operation record stores it: the empty string for the whole
    /// document.
    fn stored_section(&self) -> String {
        self.section.clone().unwrap_or_default()
    }
}

/// What one re-anchor did: the ordinary boundary write's answer and the decision it recorded.
#[derive(Debug)]
pub struct Reanchored {
    /// The owner row the boundary wrote.
    pub owner: DocumentRef,
    /// The revision that row settled at — the stored one when the call answered an operation that
    /// already wrote it, which is what makes a replay write nothing new.
    pub revision: u64,
    /// The authoritative decision, on the finding's own key.
    pub decision: Decision,
}

/// The served review face: the caller's own grant, the admitted document, then the tenant's review
/// state.
///
/// The wrapped authority and document-store caches are the same pair the history face reads, so a
/// review is judged once against one root (`MindHistoryReads`' construction rule).
pub struct MindReviewDecisions {
    authorities: Arc<TenantAuthorities>,
    repos: Option<Arc<TenantRepos>>,
}

/// What one admitted review call carries: the tenant, its document store, the Mind's read set and
/// the one collection its boundary writes.
struct Admitted {
    db: Arc<TenantDb>,
    store: Arc<GitDocumentStore>,
    collections: Vec<String>,
    writable: Option<String>,
}

impl MindReviewDecisions {
    pub fn new(authorities: Arc<TenantAuthorities>, repos: Arc<TenantRepos>) -> Self {
        let repos = Arc::ptr_eq(&authorities, repos.authorities()).then_some(repos);
        Self { authorities, repos }
    }

    /// One document's findings, rebuilt and joined with their decisions.
    ///
    /// The recompute is [`rebuild`]'s — the one survival path a test and an operator share — so a
    /// review read and a projection rebuild agree about every key. It reads the owner rows for the
    /// anchors and compiles the source from its own history; it writes only derived rows. The answer
    /// is filtered to the owners whose collection the caller's Mind may read: evidence is tenant-wide,
    /// the listing is not.
    pub async fn findings(
        &self,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
    ) -> SpokeResult<Findings> {
        let admitted = match self
            .admit(principal, scope, &[KNOWLEDGE_READ], document)
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let records = match retained(admitted.store.as_ref()) {
            SpokeResult::Ok(records) => records,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let rebuilt = match rebuild(
            &admitted.db.pool,
            admitted.store.as_ref(),
            document,
            &records,
        )
        .await
        {
            SpokeResult::Ok(rebuilt) => rebuilt,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let admitted_owner = |key: &FindingKey| admitted.collections.contains(&key.collection);
        SpokeResult::Ok(Findings {
            items: rebuilt
                .items
                .into_iter()
                .filter(|item| admitted_owner(&item.evidence.key))
                .collect(),
            orphaned: rebuilt
                .orphaned
                .into_iter()
                .filter(|decision| admitted_owner(&decision.key))
                .collect(),
            unclassifiable: rebuilt
                .unclassifiable
                .into_iter()
                .filter(|anchor| {
                    anchor
                        .owner_identity
                        .get(0)
                        .and_then(Value::as_str)
                        .is_some_and(|collection| {
                            admitted.collections.iter().any(|c| c == collection)
                        })
                })
                .collect(),
        })
    }

    /// Records one explicit decision on one finding, attributed to the admitted caller.
    ///
    /// The reviewer is the principal the request names — never a caller-supplied string — and the
    /// timestamp is this call's. The finding must still be evidence of `document`, and its owner must
    /// live in a collection this caller may read. An existing decision on the same key is replaced.
    pub async fn decide(
        &self,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
        key: &FindingKey,
        status: DecisionStatus,
        note: Option<&str>,
    ) -> SpokeResult<Decision> {
        if status == DecisionStatus::Reanchored {
            return invalid(
                REANCHOR_NOT_A_DECISION,
                "the re-anchored status is written by a re-anchor, which also writes the owner",
            );
        }
        let admitted = match self
            .admit(
                principal,
                scope,
                &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
                document,
            )
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !admitted.collections.contains(&key.collection) {
            return not_found("no finding of this document carries the key the decision names");
        }
        if let SpokeResult::Reject(reject) = require_finding(&admitted.db.pool, document, key).await
        {
            return SpokeResult::Reject(reject);
        }
        let decision = Decision {
            key: key.clone(),
            status,
            reviewer: crate::principal_id(principal).to_owned(),
            decided_at: decided_at(),
            note: note.map(str::to_owned),
        };
        match write_decision(&admitted.db.pool, &decision).await {
            SpokeResult::Ok(()) => SpokeResult::Ok(decision),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Re-anchors one finding's owner to the document's current text, explicitly.
    ///
    /// The operation is recorded before the write and answered from that record afterwards, so a
    /// replay completes an interrupted call without fabricating a decision: a forged key can never
    /// open an operation (the finding must be evidence), another principal can never adopt one, and
    /// an anchor moved by some other path with no operation behind it refuses rather than claiming
    /// the write. The head is checked before the write and verified after it; if the document
    /// advanced in between, the owner is put back and the call refuses.
    pub async fn reanchor(
        &self,
        port: &MindKnowledgePort,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
        key: &FindingKey,
        target: &AnchorTarget,
    ) -> SpokeResult<Reanchored> {
        let admitted = match self
            .admit(
                principal,
                scope,
                &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
                document,
            )
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = attributed_to_reviewer(principal, scope) {
            return SpokeResult::Reject(reject);
        }
        if target.version < 1 {
            return invalid(TARGET_NOT_HEAD, "the target names no version");
        }
        if target.section.as_deref() == Some("") {
            return invalid(
                TARGET_NOT_HEAD,
                "an empty section id is not an anchor; name a section or anchor the whole document",
            );
        }
        let owner = match owner_row(key) {
            SpokeResult::Ok(owner) => owner,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The boundary write lands in the Mind's registered collection, so an owner named elsewhere
        // would be read from one collection and written into another.
        match &admitted.writable {
            Some(writable) if *writable == owner.collection => {}
            Some(_) => {
                return invalid(
                    OWNER_NOT_IN_SCOPE,
                    "the finding's owner lives outside the collection this scope writes",
                )
            }
            None => return review_absent(document),
        }
        let entry = match read_owner(&admitted.db.pool, &owner).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let Some(revision) = entry.revision else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the owner row carries no revision",
                None,
            );
        };
        let Some(stored) = stored_anchor(&entry, document) else {
            return not_found("the finding's owner no longer carries this document's anchor");
        };
        let reviewer = crate::principal_id(principal).to_owned();
        let operation = match read_reanchor(&admitted.db.pool, key).await {
            SpokeResult::Ok(operation) => operation,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let Some(operation) = operation {
            if operation.reviewer != reviewer {
                return invalid(
                    REANCHOR_OWNED_ELSEWHERE,
                    "another reviewer opened a re-anchor for this finding",
                );
            }
            if operation.owner_collection != owner.collection
                || operation.owner_entry_id != owner.entry_id
                || operation.target_version != target.version
                || operation.target_section != target.stored_section()
            {
                return invalid(
                    REANCHOR_RECORDED,
                    "this finding's recorded re-anchor names another owner or target",
                );
            }
            if let Some(settled) = operation.revision {
                if stored != (target.version, target.section.clone()) {
                    return invalid(
                        REANCHOR_OWNER_TAKEN,
                        "the re-anchored owner no longer names the recorded target",
                    );
                }
                let decision = Decision {
                    key: key.clone(),
                    status: DecisionStatus::Reanchored,
                    reviewer,
                    decided_at: operation.finished_at.unwrap_or_else(decided_at),
                    note: None,
                };
                // The replay answers the operation's own receipt: it re-states the decision with the
                // operation's timestamp, so a repeated call neither re-stamps nor writes an owner.
                match write_decision(&admitted.db.pool, &decision).await {
                    SpokeResult::Ok(()) => {
                        return SpokeResult::Ok(Reanchored {
                            owner,
                            revision: settled,
                            decision,
                        })
                    }
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            // Pending: the operation was opened and its write was never recorded, so it is written
            // again — idempotently, through the same boundary — rather than inferred from an anchor
            // that may have been moved by some other path.
            return self
                .write_and_finish(
                    port, scope, &admitted, document, key, target, &reviewer, entry, revision,
                )
                .await;
        }

        // No operation: this is the first attempt, so the finding must still be evidence of the
        // document (a forged key can never open one) and the anchor must not already name the target
        // (nobody's write is this call's).
        if !admitted.collections.contains(&key.collection) {
            return not_found("no finding of this document carries the key the re-anchor names");
        }
        if let SpokeResult::Reject(reject) = require_finding(&admitted.db.pool, document, key).await
        {
            return SpokeResult::Reject(reject);
        }
        if stored == (target.version, target.section.clone()) {
            return invalid(
                ALREADY_AT_TARGET,
                "the owner already names the target and no re-anchor recorded that write",
            );
        }
        let opened = ReanchorOperation {
            key: key.clone(),
            reviewer: reviewer.clone(),
            owner_collection: owner.collection.clone(),
            owner_entry_id: owner.entry_id.clone(),
            target_version: target.version,
            target_section: target.stored_section(),
            revision: None,
            started_at: decided_at(),
            finished_at: None,
        };
        match begin_reanchor(&admitted.db.pool, &opened).await {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                return invalid(
                    REANCHOR_RECORDED,
                    "another re-anchor took this finding while this call read it",
                )
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.write_and_finish(
            port, scope, &admitted, document, key, target, &reviewer, entry, revision,
        )
        .await
    }

    /// Writes the owner, verifies the head afterwards, and finishes the operation.
    ///
    /// The head is checked immediately before the boundary write. The check is repeated after it
    /// because the two stores cannot share a transaction: a publication that lands between the two
    /// leaves the anchor citing a version that is no longer the head, so the previous payload is
    /// written back and the pending operation is cleared — the call refuses and nothing is recorded.
    #[allow(clippy::too_many_arguments)]
    async fn write_and_finish(
        &self,
        port: &MindKnowledgePort,
        scope: &Scope,
        admitted: &Admitted,
        document: &DocumentRef,
        key: &FindingKey,
        target: &AnchorTarget,
        reviewer: &str,
        mut entry: KnowledgeEntry,
        revision: u64,
    ) -> SpokeResult<Reanchored> {
        if let SpokeResult::Reject(reject) =
            require_head(&admitted.store, document, target, TARGET_NOT_HEAD).await
        {
            // Nothing was written, so the pending operation is not this call's any more.
            let _ = clear_reanchor(&admitted.db.pool, key).await;
            return SpokeResult::Reject(reject);
        }
        #[cfg(test)]
        faults::park().await;
        let previous = entry.clone();
        if let SpokeResult::Reject(reject) = set_anchor(&mut entry, document, target) {
            return SpokeResult::Reject(reject);
        }
        let written = match port
            .put_scoped_knowledge_entry(scope, entry, Some(revision))
            .await
        {
            SpokeResult::Ok(written) => written.revision.unwrap_or(revision + 1),
            SpokeResult::Reject(reject) => {
                let _ = clear_reanchor(&admitted.db.pool, key).await;
                return SpokeResult::Reject(reject);
            }
        };
        if let SpokeResult::Reject(reject) =
            require_head(&admitted.store, document, target, HEAD_MOVED).await
        {
            // The document advanced under the write: put the owner back where the reviewer found it,
            // then clear the operation so the key is open again.
            let restored = port
                .put_scoped_knowledge_entry(scope, previous, Some(written))
                .await;
            let _ = clear_reanchor(&admitted.db.pool, key).await;
            return match restored {
                SpokeResult::Ok(_) => SpokeResult::Reject(reject),
                SpokeResult::Reject(restore) => SpokeResult::Reject(restore),
            };
        }
        finish(
            &admitted.db.pool,
            key,
            reviewer,
            written,
            DocumentRef {
                collection: key.collection.clone(),
                entry_id: owner_id(key),
            },
            decided_at(),
        )
        .await
    }

    /// Selection, the scope's shape, the caller's own live grant, the Mind's read set and the
    /// named document's disclosure — on one transaction, then the tenant's store.
    async fn admit(
        &self,
        principal: &Principal,
        scope: &Scope,
        capabilities: &[&str],
        document: &DocumentRef,
    ) -> SpokeResult<Admitted> {
        if let SpokeResult::Reject(reject) = mindcore_sqlite::validate_admission_scope(scope) {
            return SpokeResult::Reject(reject);
        }
        let Some(tenant) = principal_tenant(principal) else {
            return refuse();
        };
        // No default Mind: an empty scope names none, and inferring one would read another
        // caller's review state.
        if scope.scope_id.is_empty() {
            return refuse();
        }
        let Some(repos) = self.repos.as_ref() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the review face holds no document store for this authority root",
                None,
            );
        };
        let db = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut tx = match db.pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let space = SpaceId::new(scope.scope_id.as_str());
        if let SpokeResult::Reject(reject) = authorize_knowledge(
            &mut tx,
            crate::principal_id(principal),
            &space,
            capabilities,
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        let collections = match admitted_collections_in(&mut tx, scope.scope_id.as_str()).await {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match history_document_admitted_in(
            &mut tx,
            &collections,
            document,
            crate::principal_id(principal),
        )
        .await
        {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => return review_absent(document),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let writable =
            match mindcore_sqlite::minds::registered_collection(&mut *tx, scope.scope_id.as_str())
                .await
            {
                SpokeResult::Ok(writable) => writable,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        if tx.commit().await.is_err() {
            return storage_unavailable();
        }
        match repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => SpokeResult::Ok(Admitted {
                db,
                store,
                collections,
                writable,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}

/// Marks a pending operation written and records its decision, answering the receipt.
#[allow(clippy::too_many_arguments)]
async fn finish(
    pool: &SqlitePool,
    key: &FindingKey,
    reviewer: &str,
    revision: u64,
    owner: DocumentRef,
    decided_at: String,
) -> SpokeResult<Reanchored> {
    let decision = Decision {
        key: key.clone(),
        status: DecisionStatus::Reanchored,
        reviewer: reviewer.to_owned(),
        decided_at,
        note: None,
    };
    match finish_reanchor(pool, key, revision, &decision).await {
        SpokeResult::Ok(()) => SpokeResult::Ok(Reanchored {
            owner,
            revision,
            decision,
        }),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The boundary write runs as the scope's bound caller, so a review whose scope names another
/// principal would attribute the owner's write to that principal.
fn attributed_to_reviewer(principal: &Principal, scope: &Scope) -> SpokeResult<()> {
    let caller = crate::principal_id(principal);
    let tenant = principal_tenant(principal);
    if bound_caller(scope) == Some(caller) && bound_tenant(scope) == tenant {
        return SpokeResult::Ok(());
    }
    invalid(
        CALLER_MISMATCH,
        "the scope is bound to another principal or tenant than the reviewer",
    )
}

/// One owner row a re-anchor may write: the collection and entry the key's owner identity names.
fn owner_row(key: &FindingKey) -> SpokeResult<DocumentRef> {
    match key.owner_kind.as_str() {
        "fact" | "adopted_copy" => {}
        "cognition_record" => {
            return invalid(
                OWNER_NOT_REANCHORABLE,
                "a cognition record is append-only: its anchor is fixed once committed",
            )
        }
        other => {
            return invalid(
                OWNER_NOT_REANCHORABLE,
                &format!("owner kind {other} carries no anchor this face rewrites"),
            )
        }
    }
    let identity = match key.owner_identity.as_array() {
        Some(identity) if identity.len() == 2 => identity,
        _ => {
            return invalid(
                FINDING_KEY_INVALID,
                "the owner identity is not a two-member collection and entry id",
            )
        }
    };
    let (Some(collection), Some(entry_id)) = (identity[0].as_str(), identity[1].as_str()) else {
        return invalid(
            FINDING_KEY_INVALID,
            "the owner identity is not a two-member collection and entry id",
        );
    };
    if collection != key.collection {
        return invalid(
            FINDING_KEY_INVALID,
            "the owner identity names another collection than the key",
        );
    }
    SpokeResult::Ok(DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    })
}

/// The owner's entry id, as the key's identity names it.
fn owner_id(key: &FindingKey) -> String {
    key.owner_identity
        .as_array()
        .and_then(|identity| identity.get(1))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The live owner row the key names, through the review's own transaction.
async fn read_owner(pool: &SqlitePool, owner: &DocumentRef) -> SpokeResult<KnowledgeEntry> {
    let mut tx = match pool.begin().await {
        Ok(tx) => tx,
        Err(_) => return storage_unavailable(),
    };
    let entry = read_entry(&mut tx, &owner.collection, &owner.entry_id).await;
    if tx.commit().await.is_err() {
        return storage_unavailable();
    }
    entry
}

/// The `(version, section)` the owner's source anchor names this document at.
fn stored_anchor(entry: &KnowledgeEntry, document: &DocumentRef) -> Option<(u64, Option<String>)> {
    let anchor = entry.source_anchor.as_ref()?;
    let value = anchor.extensions.0.get(&anchor_key())?.get(ANCHOR_MEMBER)?;
    let object = value.as_object()?;
    if object.get("collection")?.as_str()? != document.collection
        || object.get("entry_id")?.as_str()? != document.entry_id
    {
        return None;
    }
    let version = object.get("version")?.as_u64()?;
    let section = match object.get("section") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => return None,
    };
    Some((version, section))
}

/// Rewrites the owner's document anchor in place, keeping every other extension it carries.
fn set_anchor(
    entry: &mut KnowledgeEntry,
    document: &DocumentRef,
    target: &AnchorTarget,
) -> SpokeResult<()> {
    let Some(anchor) = entry.source_anchor.as_mut() else {
        return invalid(
            OWNER_NOT_REANCHORABLE,
            "the owner carries no source anchor to re-anchor",
        );
    };
    let mut value = Map::new();
    value.insert("collection".to_owned(), json!(document.collection));
    value.insert("entry_id".to_owned(), json!(document.entry_id));
    value.insert("version".to_owned(), json!(target.version));
    if let Some(section) = &target.section {
        value.insert("section".to_owned(), json!(section));
    }
    anchor
        .extensions
        .0
        .entry(anchor_key())
        .or_default()
        .insert(ANCHOR_MEMBER.to_owned(), Value::Object(value));
    SpokeResult::Ok(())
}

/// The anchor namespace as the extension grammar spells it.
fn anchor_key() -> ExtensionKey {
    ExtensionKey::try_from(ANCHOR_NAMESPACE).expect("the anchor namespace matches the grammar")
}

/// The document's live head, or `None` when it has none.
async fn head_of(
    store: &GitDocumentStore,
    document: &DocumentRef,
) -> SpokeResult<Option<mindcore_spi::knowledge::DocumentHead>> {
    match store.head(document).await {
        Ok(head) => SpokeResult::Ok(head.filter(|head| !head.deleted)),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the document head could not be read: {error}"),
            None,
        ),
    }
}

/// Requires the document's head to be the target, immediately before or after the owner write.
///
/// The two call sites name different refusals: a head that is already another version before the
/// write is a target that never named the current text (`TARGET_NOT_HEAD`), while a head that moved
/// under the write is a publication the write was compensated for (`HEAD_MOVED`).
async fn require_head(
    store: &GitDocumentStore,
    document: &DocumentRef,
    target: &AnchorTarget,
    reason: &str,
) -> SpokeResult<()> {
    match head_of(store, document).await {
        SpokeResult::Ok(Some(head)) if head.version == target.version => SpokeResult::Ok(()),
        SpokeResult::Ok(Some(head)) => invalid(
            reason,
            &format!(
                "the document's head is version {}; a re-anchor names the current text",
                head.version
            ),
        ),
        SpokeResult::Ok(None) => not_found("the document the finding is about has no live version"),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Refuses a key the document's stored evidence does not carry.
async fn require_finding(
    pool: &SqlitePool,
    document: &DocumentRef,
    key: &FindingKey,
) -> SpokeResult<()> {
    let items = match read_review_items(pool, &document.collection, &document.entry_id).await {
        SpokeResult::Ok(items) => items,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if items.iter().any(|item| item.evidence.key == *key) {
        return SpokeResult::Ok(());
    }
    not_found("no finding of this document carries the key the decision names")
}

/// The one absence: a document outside the admitted read set, without a disclosure record, retired,
/// or disclosed to another viewpoint answers alike, so its review state does not leak.
fn review_absent<T>(document: &DocumentRef) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotFound,
        format!(
            "document {}:{} is not admitted to this caller",
            document.collection, document.entry_id
        ),
        None,
    )
}

fn decided_at() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true)
}

fn invalid<T>(reason: &str, message: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("reason".to_owned(), Value::String(reason.to_owned()));
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        message.to_owned(),
        Some(details),
    )
}

fn not_found<T>(message: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert(
        "reason".to_owned(),
        Value::String(FINDING_NOT_FOUND.to_owned()),
    );
    spoke_reject(SpokeRejectCode::NotFound, message.to_owned(), Some(details))
}

/// A one-shot park between the head check and the boundary write.
///
/// The test that proves the fence publishes a version while the call is parked, so it exercises a
/// real publication inside the window rather than the refusal the pre-write check already covers.
#[cfg(test)]
pub(crate) mod faults {
    use std::sync::Mutex;

    use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

    static PARK: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> = Mutex::new(None);

    /// Arm the next re-anchor's write: `arrived` fires when it is parked, `release` lets it go.
    pub(crate) fn arm(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
        *PARK.lock().expect("the re-anchor park") = Some((arrived, release));
    }

    /// Park the calling write when armed, once.
    pub(crate) async fn park() {
        let taken = PARK.lock().expect("the re-anchor park").take();
        let Some((arrived, mut release)) = taken else {
            return;
        };
        let _ = arrived.send(());
        let _ = release.recv().await;
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroU64;
    use std::sync::Arc;

    use serde_json::{json, Value};
    use tempfile::TempDir;
    use tokio::sync::mpsc::unbounded_channel;

    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};
    use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
    use mindcore_sqlite::{MindStore, RoutedKnowledgeStore, TenantAuthorities};
    use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
    use spoke_schemas::{KnowledgeEntry, Principal, Scope};

    use super::*;
    use crate::entry::TenantRepos;

    const TENANT: &str = "acme";
    const MIND: &str = "spc_wren";
    const OWNER: &str = "p_reviewer";

    fn bytes(alpha: &str) -> Vec<u8> {
        format!(
            "---\ncanonical_path: docs/spec.source\nsummary: Fence fixture\n---\n\n\
             # Fence Fixture\n\n## Alpha {{#alpha kind=note}}\n\n{alpha}\n"
        )
        .into_bytes()
    }

    struct Fixture {
        _dir: TempDir,
        authorities: Arc<TenantAuthorities>,
        repos: Arc<TenantRepos>,
        pool: SqlitePool,
        store: Arc<GitDocumentStore>,
        collection: String,
    }

    impl Fixture {
        async fn open() -> Self {
            let dir = TempDir::new().expect("temporary root");
            let authorities = Arc::new(
                match TenantAuthorities::open(dir.path().join("root")).await {
                    SpokeResult::Ok(authorities) => authorities,
                    SpokeResult::Reject(reject) => panic!("the authority root: {reject:?}"),
                },
            );
            let authority = match authorities.for_tenant(TENANT).await {
                SpokeResult::Ok(authority) => authority,
                SpokeResult::Reject(reject) => panic!("the tenant: {reject:?}"),
            };
            let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
            let store = match repos.for_tenant(TENANT).await {
                SpokeResult::Ok(store) => store,
                SpokeResult::Reject(reject) => panic!("the repository: {reject:?}"),
            };
            let database = authority.directory.join("authority.sqlite3");
            let mind_store = MindStore::open(&database).await.expect("a migrated store");
            let mut tx = mind_store.pool().begin().await.expect("begin");
            match mindcore_sqlite::minds::create(
                &mut tx,
                &CreateMind {
                    mind_id: Some(MindId::new(MIND)),
                    display_name: None,
                    owner: CallerId::new(OWNER),
                },
            )
            .await
            {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => panic!("the Mind: {reject:?}"),
            }
            tx.commit().await.expect("commit the Mind");
            let pool = mind_store.pool();
            let fixture = Self {
                _dir: dir,
                authorities,
                repos,
                pool,
                store,
                collection: knowledge_collection_of(&MindId::new(MIND)),
            };
            fixture.publish(&bytes("alpha body")).await;
            fixture.publish(&bytes("alpha body, revised")).await;
            fixture.seed_document().await;
            fixture
        }

        /// The document's own disclosure record: without one the document is not admitted at all.
        async fn seed_document(&self) {
            let entry = KnowledgeEntry {
                adoption_anchor: None,
                body: KnowledgeEntryBody::default(),
                canonical_name: KnowledgeEntryCanonicalName::try_from("spec.source".to_owned())
                    .expect("a canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: "spec.source".to_owned(),
                entry_type: "spec".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
                source_anchor: None,
                status: "confirmed".to_owned(),
                updated_at: None,
            };
            let mut tx = self.pool.begin().await.expect("begin the disclosure row");
            if let SpokeResult::Reject(reject) =
                mindcore_sqlite::write_entry(&mut tx, &self.collection, entry, None).await
            {
                panic!("the disclosure row: {reject:?}");
            }
            tx.commit().await.expect("commit the disclosure row");
        }

        async fn publish(&self, body: &[u8]) {
            let document = self.document();
            let attempt = self.store.begin_attempt().await.expect("an attempt");
            let head = self
                .store
                .head(&document)
                .await
                .expect("the head")
                .map(|head| head.version);
            let staged = self
                .store
                .stage(StageRequest {
                    document: &document,
                    path: "docs/spec.source",
                    bytes: body,
                    expected_base: head,
                    attempt: &attempt,
                })
                .await
                .expect("a staged document");
            self.store
                .publish(&attempt, &staged)
                .await
                .expect("a published head");
        }

        fn document(&self) -> DocumentRef {
            DocumentRef {
                collection: self.collection.clone(),
                entry_id: "spec.source".to_owned(),
            }
        }

        fn review(&self) -> MindReviewDecisions {
            MindReviewDecisions::new(Arc::clone(&self.authorities), Arc::clone(&self.repos))
        }

        fn port(&self) -> MindKnowledgePort {
            let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&self.authorities)));
            MindKnowledgePort::new(
                Arc::clone(&self.authorities),
                Arc::clone(&self.repos),
                routed.clone(),
                routed,
            )
        }

        async fn seed_owner(&self, anchor: Value) {
            let entry = KnowledgeEntry {
                adoption_anchor: None,
                body: KnowledgeEntryBody {
                    summary: Some("an anchored owner".to_owned()),
                    ..KnowledgeEntryBody::default()
                },
                canonical_name: KnowledgeEntryCanonicalName::try_from("ke_fact name".to_owned())
                    .expect("a canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: "ke_fact".to_owned(),
                entry_type: "claim".to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
                source_anchor: Some(
                    serde_json::from_value(json!({
                        "schema_version": 1,
                        "source_id": "docs/spec.source",
                        "extensions": {"mindcore": {"document_anchor": anchor}},
                    }))
                    .expect("the anchor shape parses"),
                ),
                status: "confirmed".to_owned(),
                updated_at: None,
            };
            let mut tx = self.pool.begin().await.expect("begin the owner row");
            if let SpokeResult::Reject(reject) =
                mindcore_sqlite::write_entry(&mut tx, &self.collection, entry, None).await
            {
                panic!("the owner row: {reject:?}");
            }
            tx.commit().await.expect("commit the owner row");
        }

        async fn grant(&self) {
            sqlx::query(
                "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                  context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
            )
            .bind(format!("grt_{MIND}_{OWNER}"))
            .bind(MIND)
            .bind(OWNER)
            .bind(r#"["knowledge_write","knowledge_read"]"#)
            .bind("2026-12-04T09:00:00.000Z")
            .execute(&self.pool)
            .await
            .expect("seed the grant");
        }

        async fn owner_payload(&self) -> Value {
            let payload: String = sqlx::query_scalar(
                "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = 'ke_fact'",
            )
            .bind(&self.collection)
            .fetch_one(&self.pool)
            .await
            .expect("the owner row");
            serde_json::from_str(&payload).expect("the stored payload is JSON")
        }

        async fn count(&self, table: &str) -> i64 {
            sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {table}")))
                .fetch_one(&self.pool)
                .await
                .expect("the row count")
        }
    }

    fn anchor(version: u64) -> Value {
        json!({
            "collection": knowledge_collection_of(&MindId::new(MIND)),
            "entry_id": "spec.source",
            "version": version,
            "section": "alpha",
        })
    }

    fn principal() -> Principal {
        serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": { "mindcore": { "tenant": TENANT } },
        }))
        .expect("principal JSON matches the schema")
    }

    fn scope() -> Scope {
        let mut scope: Scope =
            serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches");
        mindcore_sqlite::bind_caller(&mut scope, OWNER, TENANT, "1733328000000000000-1");
        scope
    }

    /// A publication that lands between the head check and the boundary write must not leave the
    /// anchor citing a version that is no longer the head: the write is compensated, the pending
    /// operation is cleared and the call refuses.
    #[tokio::test]
    async fn a_publication_inside_the_write_window_compensates_the_reanchor() {
        let fixture = Fixture::open().await;
        fixture.seed_owner(anchor(1)).await;
        fixture.grant().await;
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();
        let key = match fixture
            .review()
            .findings(&caller, &request_scope, &document)
            .await
        {
            SpokeResult::Ok(findings) => {
                assert_eq!(findings.items.len(), 1, "the drifted anchor is the finding");
                findings.items[0].evidence.key.clone()
            }
            SpokeResult::Reject(reject) => panic!("the findings: {reject:?}"),
        };
        let target = AnchorTarget {
            version: 2,
            section: Some("alpha".to_owned()),
        };

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm(arrived, parked);
        let review = fixture.review();
        let port = fixture.port();
        let principal = principal();
        let scope = scope();
        let document = fixture.document();
        let reanchor = review.reanchor(&port, &principal, &scope, &document, &key, &target);
        let publish = async {
            let _ = reached.recv().await;
            fixture.publish(&bytes("alpha body, revised again")).await;
            let _ = release.send(());
        };
        let (answer, ()) = tokio::join!(reanchor, publish);
        let refused = match answer {
            SpokeResult::Ok(reanchored) => {
                panic!("the re-anchor was accepted under a moved head: {reanchored:?}")
            }
            SpokeResult::Reject(reject) => reject,
        };
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(
            refused
                .details
                .as_ref()
                .and_then(|details| details.get("reason"))
                .and_then(Value::as_str),
            Some(HEAD_MOVED)
        );
        assert_eq!(
            fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
                ["document_anchor"],
            anchor(1),
            "the owner is put back where the reviewer found it"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(
            fixture.count("finding_reanchor_operations").await,
            0,
            "the aborted operation leaves the key open"
        );
    }
}
