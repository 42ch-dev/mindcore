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
//! **A re-anchor is a decision plus an ordinary write, in one guarded transaction.** The reviewer
//! states the anchor the owner should carry — the document's current version and section — and this
//! face writes the owner through the ordinary boundary, on the guard's own transaction
//! (`ScopedKnowledgeTx::put_scoped_knowledge_entry_guarded`: the caller's grant, the route, the
//! disclosure predicate and the revision fence, the same body the served put runs), and records the
//! `reanchored` decision on the finding's own key, all inside one `BEGIN IMMEDIATE` transaction that
//! also holds the operation row. A second re-anchor cannot enter until that transaction commits, and
//! a crash or a refusal rolls the owner write and the decision back together. The write's own answer
//! (the row and the revision it settled at) is its receipt.
//!
//! Three facts hold the operation together. The owner must be a row the scope may write (the Mind's
//! registered collection); the document head is checked before the write and again after it, so a
//! concurrent publication is either seen first or refused (`HEAD_MOVED`), never cited as the head; and the
//! operation is recorded in `finding_reanchor_operations` with the write, so a replay is answered
//! from that record rather than from an anchor that happens to already name the target: `pending`
//! while the boundary's transaction is open, `written` with the revision and the decision.
//!
//! An owner whose anchor cannot be rewritten through an ordinary boundary refuses by name: a
//! Cognition record is append-only, so its anchor is fixed once committed, and the honest answers
//! there are dismissal or acknowledgement.

use std::sync::Arc;

use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use mindcore_base::ids::{mint, SpaceId};
use crate::knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore};
use mindcore_sqlite::derived_views::{
    begin_reanchor, finish_reanchor, read_reanchor, read_review_items_on, record_decision,
    Decision, DecisionStatus, FindingKey, ReanchorOperation, ReanchorState, ReviewItem,
};
use mindcore_sqlite::{
    admitted_collections_in, bound_caller, bound_tenant, history_document_admitted_in,
    principal_tenant, read_entry, TenantAuthorities, TenantDb, TransactionGuard,
};
use serde_json::{json, Map, Value};
use spoke_operations::{
    filter_knowledge_entries_by_scope, spoke_reject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::ExtensionKey;
use spoke_schemas::{KnowledgeEntry, Principal, Scope};

use crate::spoke::entry::evidence::{rebuild, retained, Unclassifiable};
use crate::spoke::entry::TenantRepos;
use crate::spoke::served_knowledge::{
    authorize_knowledge, refuse, storage_unavailable, MindKnowledgePort, ScopedKnowledgeTx,
};
use crate::spoke::ScopedPutGuard;

use crate::spoke::{KNOWLEDGE_READ, KNOWLEDGE_WRITE};

pub mod admission;
use admission::{attributed_to_reviewer, orphan_visible, owner_visible, owner_visible_in};
pub mod decision;
#[cfg(test)]
pub(crate) mod faults;
pub mod reanchor;
#[cfg(test)]
mod tests;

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

/// `details.reason` of a re-anchor whose document advanced while its owner was written: the boundary
/// rolls that write back before the commit, and the anchor is left where the reviewer found it.
pub const HEAD_MOVED: &str = "HEAD_MOVED";

/// `details.reason` of an operation that is written but whose owner no longer names its target.
pub const REANCHOR_OWNER_TAKEN: &str = "REANCHOR_OWNER_TAKEN";

/// `details.reason` of a call whose row or operation moved while it prepared its write: the caller
/// retries and reads the settled state.
pub const REANCHOR_RACED: &str = "REANCHOR_RACED";

/// `details.reason` of a target naming a section its version does not carry.
pub const TARGET_SECTION_MISSING: &str = "TARGET_SECTION_MISSING";

/// `details.reason` of a re-anchor whose write port is bound to another authority root than the
/// review face reads: the review cannot read one root and write another.
pub const REANCHOR_ROOT_MISMATCH: &str = "REANCHOR_ROOT_MISMATCH";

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
        let records = match retained(admitted.store.as_ref()).await {
            SpokeResult::Ok(records) => records,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let rebuilt = match rebuild(
            &admitted.db.connection,
            admitted.store.as_ref(),
            document,
            &records,
        )
        .await
        {
            SpokeResult::Ok(rebuilt) => rebuilt,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The listing is filtered by both halves of the read scope: the owner's collection must be in
        // the Mind's read set, and the owner row must be disclosed to this caller — the same predicate
        // the re-anchor applies before it writes. A hidden owner is not listed and cannot be decided.
        let mut lease = match admitted.db.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let listed = async {
            let mut items = Vec::new();
            for item in rebuilt.items {
                let key = &item.evidence.key;
                if !admitted.collections.contains(&key.collection) {
                    continue;
                }
                match owner_visible(&mut transaction, scope, key).await {
                    SpokeResult::Ok(true) => items.push(item),
                    SpokeResult::Ok(false) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            let mut orphaned = Vec::new();
            for decision in rebuilt.orphaned {
                let key = &decision.key;
                if !admitted.collections.contains(&key.collection) {
                    continue;
                }
                match orphan_visible(&mut transaction, scope, key).await {
                    SpokeResult::Ok(true) => orphaned.push(decision),
                    SpokeResult::Ok(false) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            let mut unclassifiable = Vec::new();
            for anchor in rebuilt.unclassifiable {
                let collection = anchor
                    .owner_identity
                    .get(0)
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !admitted.collections.iter().any(|c| c == collection) {
                    continue;
                }
                match owner_visible_in(
                    &mut transaction,
                    scope,
                    collection,
                    &anchor.owner_kind,
                    &anchor.owner_identity,
                )
                .await
                {
                    SpokeResult::Ok(true) => unclassifiable.push(anchor),
                    SpokeResult::Ok(false) => {}
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Ok(Findings {
                items,
                orphaned,
                unclassifiable,
            })
        }
        .await;
        match listed {
            SpokeResult::Ok(findings) => match transaction.commit().await {
                Ok(()) => SpokeResult::Ok(findings),
                Err(_) => storage_unavailable(),
            },
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }
}

/// Refuses a key the document's evidence does not carry **now**, on the caller's transaction.
///
/// The stored `finding_evidence` rows are a projection: an ordinary owner put repairs an anchor
/// without touching them, so a key listed a moment ago can already describe evidence the document no
/// longer carries. The projection is the index, never the proof — after it names the key, the owner
/// row and the head the key was computed at are re-read on the transaction that is about to write.
async fn require_finding_on(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    store: &GitDocumentStore,
    document: &DocumentRef,
    key: &FindingKey,
) -> SpokeResult<()> {
    let items =
        match read_review_items_on(transaction, &document.collection, &document.entry_id).await {
            SpokeResult::Ok(items) => items,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
    if !items.iter().any(|item| item.evidence.key == *key) {
        return not_found("no finding of this document carries the key the decision names");
    }
    // The projection is the index, never the proof: an ordinary owner put repairs an anchor — or
    // re-cites it to another version — without touching the stored rows, and a Cognition record is
    // stored beside its carrier. The owner's anchor is therefore re-read and classified exactly as the
    // rebuild classifies it, and only a key that recompute still produces is decided or re-anchored.
    let current = match crate::spoke::entry::evidence::findings_of_owner(
        transaction,
        store,
        document,
        &key.owner_kind,
        &key.owner_identity,
    )
    .await
    {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if current.iter().any(|row| row.key == *key) {
        return SpokeResult::Ok(());
    }
    not_found("the document no longer carries the evidence this key describes")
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
