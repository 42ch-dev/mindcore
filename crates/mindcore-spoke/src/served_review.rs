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
//! also holds the operation's claim. A second re-anchor cannot enter until that transaction commits,
//! and a crash or a refusal rolls the claim, the owner write and the decision back together. The
//! write's own answer (the row and the revision it settled at) is its receipt.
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

use async_trait::async_trait;
use chrono::{SecondsFormat, Utc};
use mindcore_base::ids::{mint, SpaceId};
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore};
use mindcore_sqlite::derived_views::{
    begin_reanchor, claim_reanchor, finish_reanchor, read_reanchor, read_review_items_on,
    record_decision, Decision, DecisionStatus, FindingKey, ReanchorOperation, ReanchorState,
    ReviewItem,
};
use mindcore_sqlite::{
    admitted_collections_in, bound_caller, bound_tenant, history_document_admitted_in,
    principal_tenant, read_entry, TenantAuthorities, TenantDb,
};
use serde_json::{json, Map, Value};
use spoke_operations::{
    filter_knowledge_entries_by_scope, spoke_reject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::knowledge_entry::ExtensionKey;
use spoke_schemas::{KnowledgeEntry, Principal, Scope};

use crate::entry::evidence::{rebuild, retained, Unclassifiable};
use crate::entry::TenantRepos;
use crate::served_knowledge::{
    authorize_knowledge, refuse, storage_unavailable, MindKnowledgePort, ScopedKnowledgeTx,
};
use crate::ScopedPutGuard;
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

/// `details.reason` of a re-anchor another call is writing right now: the caller stands back.
pub const REANCHOR_IN_FLIGHT: &str = "REANCHOR_IN_FLIGHT";

/// `details.reason` of a call whose claim was taken over while it waited: it must not write into its
/// successor's operation.
pub const REANCHOR_TAKEN_OVER: &str = "REANCHOR_TAKEN_OVER";

/// `details.reason` of a call whose row or operation moved while it prepared its write: the caller
/// retries and reads the settled state.
pub const REANCHOR_RACED: &str = "REANCHOR_RACED";

/// `details.reason` of a target naming a section its version does not carry.
pub const TARGET_SECTION_MISSING: &str = "TARGET_SECTION_MISSING";

/// `details.reason` of a re-anchor whose write port is bound to another authority root than the
/// review face reads: the review cannot read one root and write another.
pub const REANCHOR_ROOT_MISMATCH: &str = "REANCHOR_ROOT_MISMATCH";

/// How long a claimed write may go unfinished before another call may take it: a caller that stopped
/// without releasing its claim (a crash between the claim and the finish).
const REANCHOR_LEASE_SECONDS: i64 = 60;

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
        // The listing is filtered by both halves of the read scope: the owner's collection must be in
        // the Mind's read set, and the owner row must be disclosed to this caller — the same predicate
        // the re-anchor applies before it writes. A hidden owner is not listed and cannot be decided.
        let mut transaction = match admitted.db.pool.begin().await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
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
        if transaction.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(Findings {
            items,
            orphaned,
            unclassifiable,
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
        let decision = Decision {
            key: key.clone(),
            status,
            reviewer: crate::principal_id(principal).to_owned(),
            decided_at: decided_at(),
            note: note.map(str::to_owned),
        };
        // One transaction re-checks admission, disclosure and the evidence, and writes the decision:
        // a withdrawal or a removed finding between the probe and this write leaves no mutation.
        let mut transaction = match admitted.db.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let collections = match admitted_on(
            &mut transaction,
            admitted.store.as_ref(),
            principal,
            scope,
            &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
            document,
        )
        .await
        {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if !collections.contains(&key.collection) {
            return not_found("no finding of this document carries the key the decision names");
        }
        if let SpokeResult::Reject(reject) =
            require_finding_on(&mut transaction, &admitted.store, document, key).await
        {
            return SpokeResult::Reject(reject);
        }
        match owner_visible(&mut transaction, scope, key).await {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                return not_found("no finding of this document carries the key the decision names")
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        if let SpokeResult::Reject(reject) = record_decision(&mut transaction, &decision).await {
            return SpokeResult::Reject(reject);
        }
        if transaction.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(decision)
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
        // The write port must be the root this face reads: a review cannot inspect one authority and
        // record against another.
        if !std::sync::Arc::ptr_eq(port.authorities(), &self.authorities) {
            return invalid(
                REANCHOR_ROOT_MISMATCH,
                "the write port belongs to another authority root than the review face",
            );
        }
        if let (Some(repos), Some(port_repos)) = (&self.repos, port.repos()) {
            if !std::sync::Arc::ptr_eq(port_repos, repos) {
                return invalid(
                    REANCHOR_ROOT_MISMATCH,
                    "the write port reads another document store than the review face",
                );
            }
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
        if let SpokeResult::Reject(reject) = attributed_to_reviewer(principal, scope) {
            return SpokeResult::Reject(reject);
        }
        // The key names a document as well as an owner. A key computed for another document can never
        // authorize a write here, and it is refused before any recorded operation is read: a written
        // receipt belongs to the document its operation names, not to whichever document the caller
        // was admitted for.
        if key.document_collection != document.collection
            || key.document_entry_id != document.entry_id
        {
            return not_found("no finding of this document carries the key the re-anchor names");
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
        // The owner write lands in the Mind's registered collection, so an owner named elsewhere would
        // be read from one collection and written into another.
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
        let reviewer = crate::principal_id(principal).to_owned();

        #[cfg(test)]
        faults::park_after_admission().await;

        // The probe: one immediate transaction answers the calls that write no owner row — a replay of
        // a written operation, and the finish of this operation's proven write — and rolls back for the
        // one that must put. The put itself runs in the boundary's transaction (`ScopedKnowledgeTx`),
        // whose guard re-reads and re-validates the operation before it writes.
        let mut probe = match admitted.db.pool.begin_with("BEGIN IMMEDIATE").await {
            Ok(probe) => probe,
            Err(_) => return storage_unavailable(),
        };
        // A replay answers a receipt and an interrupted call finishes its record; both write without a
        // put, so the three decisions admission made are made again here, on the transaction that would
        // answer: a grant withdrawn, a read set narrowed or a disclosure retired in between refuses.
        let collections = match admitted_on(
            &mut probe,
            admitted.store.as_ref(),
            principal,
            scope,
            &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
            document,
        )
        .await
        {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let operation = match read_reanchor(&mut probe, key).await {
            SpokeResult::Ok(operation) => operation,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let entry = match read_entry(&mut probe, &owner.collection, &owner.entry_id).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = visible_to(&entry, scope) {
            return SpokeResult::Reject(reject);
        }
        let Some(stored) = stored_anchor(&entry, document) else {
            return not_found("the finding's owner no longer carries this document's anchor");
        };
        let Some(revision) = entry.revision else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the owner row carries no revision",
                None,
            );
        };
        match &operation {
            Some(operation) => {
                // The read set is rechecked here too: a replay must not record a decision on a key the
                // caller can no longer read.
                if !collections.contains(&key.collection) {
                    return not_found(
                        "no finding of this document carries the key the re-anchor names",
                    );
                }
                if let SpokeResult::Reject(reject) =
                    validate_operation(operation, &reviewer, &owner, target)
                {
                    return SpokeResult::Reject(reject);
                }
                if operation.state == ReanchorState::Written {
                    // A replay answers the operation's own receipt and writes nothing: an existing
                    // decision row — a manual one included — is never rewritten by a replay.
                    if stored.version != target.version || stored.section != target.section {
                        return invalid(
                            REANCHOR_OWNER_TAKEN,
                            "the re-anchored owner no longer names the recorded target",
                        );
                    }
                    let decision = Decision {
                        key: key.clone(),
                        status: DecisionStatus::Reanchored,
                        reviewer: reviewer.clone(),
                        decided_at: operation.finished_at.clone().unwrap_or_else(decided_at),
                        note: None,
                    };
                    let settled = operation.revision.unwrap_or(0);
                    drop(probe);
                    return SpokeResult::Ok(Reanchored {
                        owner,
                        revision: settled,
                        decision,
                    });
                }
                if proven(&stored, target, &operation.generation) {
                    // The operation's own write landed and only its record is missing. A write exists,
                    // so it finishes only against the head it was written at.
                    if let SpokeResult::Reject(reject) =
                        require_head(&admitted.store, document, target, HEAD_MOVED).await
                    {
                        return SpokeResult::Reject(reject);
                    }
                    let cutoff = reanchor_cutoff();
                    let token = match claim_reanchor(&mut probe, key, &reviewer, &cutoff).await {
                        SpokeResult::Ok(Some(token)) => token,
                        SpokeResult::Ok(None) => {
                            return invalid(
                                REANCHOR_IN_FLIGHT,
                                "another call is writing this re-anchor; retry once it settles",
                            )
                        }
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    let decision = Decision {
                        key: key.clone(),
                        status: DecisionStatus::Reanchored,
                        reviewer: reviewer.clone(),
                        decided_at: decided_at(),
                        note: None,
                    };
                    match finish_reanchor(&mut probe, key, &token, revision, &decision).await {
                        SpokeResult::Ok(true) => {}
                        SpokeResult::Ok(false) => {
                            return invalid(
                                REANCHOR_TAKEN_OVER,
                                "this re-anchor's claim was taken over; the operation belongs to another call",
                            )
                        }
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                    if probe.commit().await.is_err() {
                        return storage_unavailable();
                    }
                    return SpokeResult::Ok(Reanchored {
                        owner,
                        revision,
                        decision,
                    });
                }
            }
            None => {
                // A first attempt needs the finding to still be evidence of the document; a forged key
                // can never open an operation.
                if !collections.contains(&key.collection) {
                    return not_found(
                        "no finding of this document carries the key the re-anchor names",
                    );
                }
                // The owner already names the target and no operation recorded that write: there is
                // nothing to re-anchor, and any drift the key describes is already repaired.
                if stored.version == target.version && stored.section == target.section {
                    return invalid(
                        ALREADY_AT_TARGET,
                        "the owner already names the target and no re-anchor recorded that write",
                    );
                }
                if let SpokeResult::Reject(reject) =
                    require_finding_on(&mut probe, &admitted.store, document, key).await
                {
                    return SpokeResult::Reject(reject);
                }
            }
        }
        drop(probe);

        #[cfg(test)]
        faults::park_before_guard().await;
        let mut guard = ReanchorGuard {
            store: &admitted.store,
            scope,
            document,
            key,
            target,
            reviewer,
            owner: owner.clone(),
            expected_revision: revision,
            generation: None,
            token: None,
            decision: None,
            revision: None,
        };
        let stored_entry = match port
            .put_scoped_knowledge_entry_guarded(scope, entry, Some(revision), &mut guard)
            .await
        {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let Some(revision) = guard.revision.or(stored_entry.revision) else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the boundary's write carries no revision",
                None,
            );
        };
        let Some(decision) = guard.decision else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the guard recorded no decision",
                None,
            );
        };
        SpokeResult::Ok(Reanchored {
            owner,
            revision,
            decision,
        })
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
        let store = match repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut tx = match db.pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let collections = match admitted_on(
            &mut tx,
            store.as_ref(),
            principal,
            scope,
            capabilities,
            document,
        )
        .await
        {
            SpokeResult::Ok(collections) => collections,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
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
        SpokeResult::Ok(Admitted {
            db,
            store,
            collections,
            writable,
        })
    }
}

/// The scope's shape, the caller's live grant, the Mind's read set and the named document's
/// disclosure, on the caller's transaction.
///
/// One rule, three call sites: the admission that opens a review call, the transaction that answers a
/// write without a put, and the transaction that records a decision.
async fn admitted_on(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    store: &GitDocumentStore,
    principal: &Principal,
    scope: &Scope,
    capabilities: &[&str],
    document: &DocumentRef,
) -> SpokeResult<Vec<String>> {
    let space = SpaceId::new(scope.scope_id.as_str());
    if let SpokeResult::Reject(reject) = authorize_knowledge(
        transaction,
        crate::principal_id(principal),
        &space,
        capabilities,
    )
    .await
    {
        return SpokeResult::Reject(reject);
    }
    let collections = match admitted_collections_in(transaction, scope.scope_id.as_str()).await {
        SpokeResult::Ok(collections) => collections,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match history_document_admitted_in(
        transaction,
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
    // The disclosure row is not enough on its own: the document must still have a live head and the
    // gate must own its id. A tombstone published after the caller was admitted makes every path —
    // the receipt a replay answers included — refuse on this transaction.
    match store.head(document).await {
        Ok(Some(head)) if !head.deleted => {}
        Ok(_) => return review_absent(document),
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the document's head could not be read: {error}"),
                None,
            )
        }
    }
    match mindcore_sqlite::entry::read_claim_row(
        transaction,
        &document.collection,
        &document.entry_id,
    )
    .await
    {
        SpokeResult::Ok(Some(claim))
            if claim.state == mindcore_sqlite::entry::ClaimState::Published => {}
        SpokeResult::Ok(_) => return review_absent(document),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    SpokeResult::Ok(collections)
}

/// One re-anchor's own work inside the boundary's transaction: re-validate the operation, claim it,
/// stamp the owner's anchor with the operation's generation, and record the written operation and its
/// decision before the boundary commits.
struct ReanchorGuard<'a> {
    store: &'a GitDocumentStore,
    scope: &'a Scope,
    document: &'a DocumentRef,
    key: &'a FindingKey,
    target: &'a AnchorTarget,
    reviewer: String,
    owner: DocumentRef,
    /// The revision the probe read: the put fences against it and a row that moved refuses here.
    expected_revision: u64,
    generation: Option<String>,
    token: Option<String>,
    decision: Option<Decision>,
    revision: Option<u64>,
}

#[async_trait]
impl ScopedPutGuard for ReanchorGuard<'_> {
    async fn before(
        &mut self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        entry: &mut KnowledgeEntry,
    ) -> SpokeResult<()> {
        // The target must be the head immediately before the write, and the head is read again after
        // it (`after`): a publication caught either side rolls the whole re-anchor back.
        if let SpokeResult::Reject(reject) =
            require_head(self.store, self.document, self.target, TARGET_NOT_HEAD).await
        {
            return SpokeResult::Reject(reject);
        }
        if let SpokeResult::Reject(reject) =
            require_target_section(self.store, self.document, self.target).await
        {
            return SpokeResult::Reject(reject);
        }
        // Transaction-local admission: the boundary records the decision, so the caller's grant, the
        // document's disclosure and the Mind's read set are read again here, never trusted from the
        // probe that ran before this transaction opened.
        let Some(principal) = mindcore_sqlite::bound_caller(self.scope) else {
            return refuse();
        };
        let space = SpaceId::new(self.scope.scope_id.as_str());
        if let SpokeResult::Reject(reject) = authorize_knowledge(
            transaction,
            principal,
            &space,
            &[KNOWLEDGE_WRITE, KNOWLEDGE_READ],
        )
        .await
        {
            return SpokeResult::Reject(reject);
        }
        let collections =
            match admitted_collections_in(transaction, self.scope.scope_id.as_str()).await {
                SpokeResult::Ok(collections) => collections,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        if !collections.contains(&self.key.collection) {
            return not_found("no finding of this document carries the key the re-anchor names");
        }
        match history_document_admitted_in(transaction, &collections, self.document, principal)
            .await
        {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => return review_absent(self.document),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        // The row is read again inside the boundary's transaction: a caller that probed before the
        // operation existed must not consume the operation another caller opened.
        let generation = match read_reanchor(transaction, self.key).await {
            SpokeResult::Ok(Some(operation)) => {
                if let SpokeResult::Reject(reject) =
                    validate_operation(&operation, &self.reviewer, &self.owner, self.target)
                {
                    return SpokeResult::Reject(reject);
                }
                if operation.state == ReanchorState::Written {
                    return invalid(
                        REANCHOR_RACED,
                        "the operation was finished while this call prepared its write; retry to read its receipt",
                    );
                }
                operation.generation
            }
            SpokeResult::Ok(None) => {
                // The evidence is recomputed in the transaction that opens the operation: a caller
                // that probed before it existed — or a lineage successor that acquired the missing
                // section in between — must not record a decision on evidence the document no longer
                // carries. A recorded operation is its own evidence; only a new one needs this.
                if let SpokeResult::Reject(reject) =
                    require_finding_on(transaction, self.store, self.document, self.key).await
                {
                    return SpokeResult::Reject(reject);
                }
                let generation = mint("rgn");
                let opened = ReanchorOperation {
                    key: self.key.clone(),
                    reviewer: self.reviewer.clone(),
                    owner_collection: self.owner.collection.clone(),
                    owner_entry_id: self.owner.entry_id.clone(),
                    target_version: self.target.version,
                    target_section: self.target.stored_section(),
                    generation: generation.clone(),
                    state: ReanchorState::Pending,
                    attempted_at: None,
                    claim_token: None,
                    revision: None,
                    started_at: decided_at(),
                    finished_at: None,
                };
                match begin_reanchor(transaction, &opened).await {
                    SpokeResult::Ok(true) => {}
                    SpokeResult::Ok(false) => {
                        return invalid(
                            REANCHOR_RECORDED,
                            "another re-anchor took this finding while this call read it",
                        )
                    }
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
                generation
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if entry.revision != Some(self.expected_revision) {
            return invalid(
                REANCHOR_RACED,
                "the owner moved under this call; retry to read it again",
            );
        }
        let cutoff = reanchor_cutoff();
        let token = match claim_reanchor(transaction, self.key, &self.reviewer, &cutoff).await {
            SpokeResult::Ok(Some(token)) => token,
            SpokeResult::Ok(None) => {
                return invalid(
                    REANCHOR_IN_FLIGHT,
                    "another call is writing this re-anchor; retry once it settles",
                )
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            set_anchor(entry, self.document, self.target, &generation)
        {
            return SpokeResult::Reject(reject);
        }
        self.generation = Some(generation);
        self.token = Some(token);
        #[cfg(test)]
        faults::park().await;
        SpokeResult::Ok(())
    }

    async fn after(
        &mut self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        stored: &KnowledgeEntry,
    ) -> SpokeResult<()> {
        #[cfg(test)]
        faults::park_post_write().await;
        // The two stores cannot share a transaction, so the head is read again after the write: a
        // publication that landed in between is answered by rolling the whole re-anchor back.
        if let SpokeResult::Reject(reject) =
            require_head(self.store, self.document, self.target, HEAD_MOVED).await
        {
            return SpokeResult::Reject(reject);
        }
        let Some(revision) = stored.revision else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the boundary's write carries no revision",
                None,
            );
        };
        let decision = Decision {
            key: self.key.clone(),
            status: DecisionStatus::Reanchored,
            reviewer: self.reviewer.clone(),
            decided_at: decided_at(),
            note: None,
        };
        let Some(token) = self.token.as_deref() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the guard holds no claim",
                None,
            );
        };
        match finish_reanchor(transaction, self.key, token, revision, &decision).await {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                return invalid(
                    REANCHOR_TAKEN_OVER,
                    "this re-anchor's claim was taken over; the operation belongs to another call",
                )
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.revision = Some(revision);
        self.decision = Some(decision);
        #[cfg(test)]
        faults::park_after_finish().await;
        SpokeResult::Ok(())
    }
}

/// The recorded operation's reviewer, owner and target against the call the guard serves.
fn validate_operation(
    operation: &ReanchorOperation,
    reviewer: &str,
    owner: &DocumentRef,
    target: &AnchorTarget,
) -> SpokeResult<()> {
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
    SpokeResult::Ok(())
}

/// Whether the anchor is *this operation's* own write: it names the target and carries the
/// operation's generation.
fn proven(stored: &StoredAnchor, target: &AnchorTarget, generation: &str) -> bool {
    stored.version == target.version
        && stored.section == target.section
        && stored.generation.as_deref() == Some(generation)
}

/// Whether this caller may see the row that owns one finding: the same disclosure predicate the
/// re-anchor applies before it writes. An owner row that is gone is not visible.
async fn owner_visible(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    scope: &Scope,
    key: &FindingKey,
) -> SpokeResult<bool> {
    owner_visible_in(
        transaction,
        scope,
        &key.collection,
        &key.owner_kind,
        &key.owner_identity,
    )
    .await
}

/// The owner-visibility rule for one anchor's holder, by kind and identity.
async fn owner_visible_in(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    scope: &Scope,
    collection: &str,
    owner_kind: &str,
    owner_identity: &Value,
) -> SpokeResult<bool> {
    // A document-level finding owns no row, so there is no disclosure to judge it by.
    if !matches!(owner_kind, "fact" | "adopted_copy" | "cognition_record") {
        return SpokeResult::Ok(true);
    }
    // A Cognition record is disclosed by its carrier row, which the identity names beside it.
    let Some(entry_id) = owner_identity.get(1).and_then(Value::as_str) else {
        return SpokeResult::Ok(false);
    };
    let entry = match read_entry(transaction, collection, entry_id).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::KnowledgeEntryNotFound => {
            return SpokeResult::Ok(false)
        }
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
        SpokeResult::Ok(visible) => SpokeResult::Ok(!visible.is_empty()),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The orphan rule: a decision whose owner row is **gone** is still this document's review state and
/// is reported; one whose owner row exists but is hidden from this caller is not.
///
/// An orphan is a decision the document retains after the evidence left (`knowledge-derived-views.md`
/// §4.3). Judging it by a live-owner predicate would drop exactly the case the record exists for; a
/// hidden owner, by contrast, must stay indistinguishable from no decision.
async fn orphan_visible(
    transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    scope: &Scope,
    key: &FindingKey,
) -> SpokeResult<bool> {
    // A document-level finding owns no row, so there is no disclosure to judge it by.
    if !matches!(
        key.owner_kind.as_str(),
        "fact" | "adopted_copy" | "cognition_record"
    ) {
        return SpokeResult::Ok(true);
    }
    let Some(entry_id) = key.owner_identity.get(1).and_then(Value::as_str) else {
        return SpokeResult::Ok(false);
    };
    // The storage row decides gone-ness, not the live-row read: a revoked or superseded owner still
    // has a row, so it is a withheld owner and its decision stays out of the listing. Only a row that
    // is not there at all is the orphan the record exists for.
    type Retirement = (Option<String>, Option<String>);
    let stored: Result<Option<Retirement>, sqlx::Error> = sqlx::query_as(
        "SELECT superseded_by, revoked_at FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&key.collection)
    .bind(entry_id)
    .fetch_optional(&mut **transaction)
    .await;
    match stored {
        Ok(None) => SpokeResult::Ok(true),
        Ok(Some((superseded_by, revoked_at)))
            if superseded_by.is_some() || revoked_at.is_some() =>
        {
            SpokeResult::Ok(false)
        }
        Ok(Some(_)) => match read_entry(transaction, &key.collection, entry_id).await {
            SpokeResult::Ok(entry) => {
                match filter_knowledge_entries_by_scope(std::slice::from_ref(&entry), scope) {
                    SpokeResult::Ok(visible) => SpokeResult::Ok(!visible.is_empty()),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        },
        Err(error) => SpokeResult::Reject(spoke_operations::SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: format!("the finding's owner could not be read: {error}"),
            details: None,
        }),
    }
}

/// Refuses an owner row this caller cannot see, as the ordinary put would.
fn visible_to(entry: &KnowledgeEntry, scope: &Scope) -> SpokeResult<()> {
    match filter_knowledge_entries_by_scope(std::slice::from_ref(entry), scope) {
        SpokeResult::Ok(visible) if !visible.is_empty() => SpokeResult::Ok(()),
        SpokeResult::Ok(_) => not_found("the finding's owner is not visible to this caller"),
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

/// The anchor the owner's source carries for this document: its version, its section (none anchors
/// the whole document) and the generation a re-anchor stamped on it.
struct StoredAnchor {
    version: u64,
    section: Option<String>,
    generation: Option<String>,
}

/// The anchor the owner's source carries for this document, if it names it at all.
fn stored_anchor(entry: &KnowledgeEntry, document: &DocumentRef) -> Option<StoredAnchor> {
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
    // An empty generation is no marker at all — an anchor written before the flow stamped one — so it
    // is read as absent rather than making the anchor unreadable.
    let generation = match object.get("generation") {
        None => None,
        Some(Value::String(token)) if !token.is_empty() => Some(token.clone()),
        Some(Value::String(_)) => None,
        Some(_) => return None,
    };
    Some(StoredAnchor {
        version,
        section,
        generation,
    })
}

/// Rewrites the owner's document anchor in place, keeping every other extension it carries.
fn set_anchor(
    entry: &mut KnowledgeEntry,
    document: &DocumentRef,
    target: &AnchorTarget,
    generation: &str,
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
    // The operation's own write marker: the read path ignores it, the record proves it.
    value.insert("generation".to_owned(), json!(generation));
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

/// Requires the target section to exist in the target version: a re-anchor names text the document
/// carries, and a section it never carried would write an anchor that is drift the moment it lands.
async fn require_target_section(
    store: &GitDocumentStore,
    document: &DocumentRef,
    target: &AnchorTarget,
) -> SpokeResult<()> {
    let Some(section) = target.section.as_deref() else {
        return SpokeResult::Ok(());
    };
    let version = mindcore_spi::knowledge::DocumentVersion {
        document: document.clone(),
        version: target.version,
    };
    let bytes = match store.blob(&version).await {
        Ok(bytes) => bytes,
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the target version could not be read: {error}"),
                None,
            )
        }
    };
    let compilation = mindcore_knowledge::compiler::compile(&bytes);
    if compilation
        .sections
        .iter()
        .any(|carried| carried.id == section)
    {
        return SpokeResult::Ok(());
    }
    invalid(
        TARGET_SECTION_MISSING,
        &format!("version {} carries no section {section}", target.version),
    )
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
    let current = match crate::entry::evidence::findings_of_owner(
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

/// The instant before which a claimed write counts as abandoned: one lease behind now.
fn reanchor_cutoff() -> String {
    (Utc::now() - chrono::Duration::seconds(REANCHOR_LEASE_SECONDS))
        .to_rfc3339_opts(SecondsFormat::Nanos, true)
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
    static PARK_POST_WRITE: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
        Mutex::new(None);
    static PARK_BEFORE_GUARD: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
        Mutex::new(None);
    static PARK_AFTER_ADMISSION: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
        Mutex::new(None);
    static PARK_AFTER_FINISH: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
        Mutex::new(None);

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

    /// Arm the next re-anchor between its admission transaction and its probe: `arrived` fires
    /// there, `release` lets it go.
    pub(crate) fn arm_after_admission(
        arrived: UnboundedSender<()>,
        release: UnboundedReceiver<()>,
    ) {
        *PARK_AFTER_ADMISSION.lock().expect("the admission park") = Some((arrived, release));
    }

    /// Park the calling re-anchor after admission when armed, once.
    pub(crate) async fn park_after_admission() {
        let taken = PARK_AFTER_ADMISSION
            .lock()
            .expect("the admission park")
            .take();
        let Some((arrived, mut release)) = taken else {
            return;
        };
        let _ = arrived.send(());
        let _ = release.recv().await;
    }

    /// Arm the next re-anchor's guard entry: `arrived` fires after its probe and before the
    /// transaction opens, `release` lets it go.
    pub(crate) fn arm_before_guard(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
        *PARK_BEFORE_GUARD.lock().expect("the guard park") = Some((arrived, release));
    }

    /// Park the calling guard entry when armed, once.
    pub(crate) async fn park_before_guard() {
        let taken = PARK_BEFORE_GUARD.lock().expect("the guard park").take();
        let Some((arrived, mut release)) = taken else {
            return;
        };
        let _ = arrived.send(());
        let _ = release.recv().await;
    }

    /// Arm the next re-anchor's finish: `arrived` fires after its record is written and before the
    /// boundary commits, `release` lets it go.
    pub(crate) fn arm_after_finish(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
        *PARK_AFTER_FINISH.lock().expect("the after-finish park") = Some((arrived, release));
    }

    /// Park the calling finish when armed, once.
    pub(crate) async fn park_after_finish() {
        let taken = PARK_AFTER_FINISH
            .lock()
            .expect("the after-finish park")
            .take();
        let Some((arrived, mut release)) = taken else {
            return;
        };
        let _ = arrived.send(());
        let _ = release.recv().await;
    }

    /// Arm the next re-anchor's post-write head check: `arrived` fires after its put, `release` lets
    /// it go.
    pub(crate) fn arm_post_write(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
        *PARK_POST_WRITE.lock().expect("the post-write park") = Some((arrived, release));
    }

    /// Park the calling post-write check when armed, once.
    pub(crate) async fn park_post_write() {
        let taken = PARK_POST_WRITE.lock().expect("the post-write park").take();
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
    use sqlx::SqlitePool;

    use super::*;
    use crate::entry::gate::{GateRequest, Target};
    use crate::entry::receipt::Receipt;
    use crate::entry::TenantRepos;
    use crate::{NoGuard, ScopedKnowledgeBoundary};
    use async_trait::async_trait;
    use mindcore_sqlite::ScopedKnowledgePortInTx;
    use spoke_operations::ScopedKnowledgePort;

    const TENANT: &str = "acme";
    const MIND: &str = "spc_wren";
    const OWNER: &str = "p_reviewer";
    /// The gate's attribution, and a lease far enough out that no test races it.
    const SESSION: &str = "1733020800000000000-1";
    const TOOL: &str = "knowledge-port";
    const LEASE: &str = "2030-01-01T00:00:00.000000000Z";

    /// A request identity no other write in this run holds.
    fn request_identity() -> (String, String) {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let ordinal = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        (format!("req-{ordinal}"), format!("{ordinal:064x}"))
    }

    fn bytes(entry_id: &str, alpha: &str) -> Vec<u8> {
        format!(
            "---\ncanonical_path: docs/{entry_id}\nsummary: Fence fixture\n---\n\n\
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
        /// The production order: activate the empty tenant, publish the document's v1 and v2
        /// through the gate, and only then seat the disclosure record review admission reads.
        async fn open() -> Self {
            let fixture = Self::open_tenant().await;
            match crate::entry::activation::activate(&fixture.pool).await {
                SpokeResult::Ok(_) => {}
                SpokeResult::Reject(reject) => panic!("the tenant's activation: {reject:?}"),
            }
            expect_ok(
                fixture
                    .gate_publish(vec![(
                        "spec.source",
                        None,
                        bytes("spec.source", "alpha body"),
                    )])
                    .await,
                "the document's create",
            );
            expect_ok(
                fixture
                    .gate_publish(vec![(
                        "spec.source",
                        Some(1),
                        bytes("spec.source", "alpha body, revised"),
                    )])
                    .await,
                "the document's update",
            );
            // The publish itself seats the disclosure record review admission reads.
            fixture
        }

        /// The tenant alone: no document, no disclosure row, not activated.
        async fn open_tenant() -> Self {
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
            Self {
                _dir: dir,
                authorities,
                repos,
                pool: mind_store.pool(),
                store,
                collection: knowledge_collection_of(&MindId::new(MIND)),
            }
        }

        /// The document's own disclosure record: without one the document is not admitted at all.
        async fn seed_document(&self) {
            if let SpokeResult::Reject(reject) = self.try_seed_document("spec.source").await {
                panic!("the disclosure row: {reject:?}");
            }
        }

        /// One candidate metadata row, in the shape the production entry takes.
        fn metadata_entry(&self, entry_id: &str, entry_type: &str) -> KnowledgeEntry {
            KnowledgeEntry {
                adoption_anchor: None,
                body: KnowledgeEntryBody::default(),
                canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
                    .expect("a canonical name"),
                created_at: None,
                disclosure: None,
                entry_id: entry_id.to_owned(),
                entry_type: entry_type.to_owned(),
                extensions: Default::default(),
                modules: Default::default(),
                owner: None,
                revision: None,
                schema_version: NonZeroU64::new(1).expect("a non-zero schema"),
                source_anchor: None,
                status: "confirmed".to_owned(),
                updated_at: None,
            }
        }

        /// The same row, through the production entry, answering its refusal instead of panicking.
        async fn try_seed_document(&self, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
            crate::entry::review::write_document_metadata(
                &self.pool,
                &self.collection,
                self.metadata_entry(entry_id, "spec"),
            )
            .await
        }

        /// How many `knowledge_entries` rows one id owns.
        async fn rows_of(&self, entry_id: &str) -> i64 {
            sqlx::query_scalar(
                "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
            )
            .bind(&self.collection)
            .bind(entry_id)
            .fetch_one(&self.pool)
            .await
            .expect("the row count")
        }

        /// One head written straight to the repository, taking no publication fence: the
        /// non-cooperating writer the re-anchor's own head checks defend against.
        async fn publish_unfenced(&self, body: &[u8]) {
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

        /// One write through the production gate: the publication fence, the publish and the
        /// settlement are the gate's own.
        async fn gate_publish(
            &self,
            targets: Vec<(&str, Option<u64>, Vec<u8>)>,
        ) -> SpokeResult<Receipt> {
            let (request_id, request_digest) = request_identity();
            self.gate_write(&request_id, &request_digest, targets).await
        }

        /// The same write under a caller-named request, so a test can replay it.
        async fn gate_write(
            &self,
            request_id: &str,
            request_digest: &str,
            targets: Vec<(&str, Option<u64>, Vec<u8>)>,
        ) -> SpokeResult<Receipt> {
            let request = GateRequest {
                principal_id: OWNER,
                session_id: SESSION,
                request_id,
                request_digest,
                tool: TOOL,
                targets: targets
                    .into_iter()
                    .map(|(entry_id, base, bytes)| Target {
                        collection: self.collection.clone(),
                        entry_id: entry_id.to_owned(),
                        base,
                        bytes,
                    })
                    .collect(),
                dependencies: None,
                lease_expires_at: LEASE,
            };
            crate::entry::gate::write(&self.pool, &self.store, &request).await
        }

        /// The id's claim state, as the tenant authority holds it.
        async fn claim_state(&self, entry_id: &str) -> Option<String> {
            sqlx::query_scalar(
                "SELECT state FROM knowledge_claims WHERE collection = ? AND entry_id = ?",
            )
            .bind(&self.collection)
            .bind(entry_id)
            .fetch_optional(&self.pool)
            .await
            .expect("the claim row")
        }

        /// The document's head version, as the repository holds it.
        async fn head(&self, entry_id: &str) -> Option<u64> {
            self.store
                .head(&DocumentRef {
                    collection: self.collection.clone(),
                    entry_id: entry_id.to_owned(),
                })
                .await
                .expect("the document's head")
                .map(|head| head.version)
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

        /// The configured boundary the re-anchor writes through.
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
            self.grant_named(OWNER).await;
        }

        async fn grant_named(&self, principal: &str) {
            sqlx::query(
                "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                  context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
            )
            .bind(format!("grt_{MIND}_{principal}"))
            .bind(MIND)
            .bind(principal)
            .bind(r#"["knowledge_write","knowledge_read"]"#)
            .bind("2026-12-04T09:00:00.000Z")
            .execute(&self.pool)
            .await
            .expect("seed the grant");
        }

        async fn owner_row(&self, entry_id: &str) -> (Value, i64) {
            let (payload, revision): (String, i64) = sqlx::query_as(
                "SELECT payload, revision FROM knowledge_entries \
                 WHERE collection = ? AND entry_id = ?",
            )
            .bind(&self.collection)
            .bind(entry_id)
            .fetch_one(&self.pool)
            .await
            .expect("the owner row");
            (
                serde_json::from_str(&payload).expect("the stored payload is JSON"),
                revision,
            )
        }

        async fn owner_payload(&self) -> Value {
            self.owner_row("ke_fact").await.0
        }

        /// The stored state, revision and claim token of the one operation row, if any.
        async fn operation(&self) -> Option<(String, Option<i64>, Option<String>)> {
            sqlx::query_as(
                "SELECT state, revision, claim_token FROM finding_reanchor_operations \
                 WHERE owner_entry_id = 'ke_fact'",
            )
            .fetch_optional(&self.pool)
            .await
            .expect("the operation row")
        }

        /// Moves the owner's anchor without the review path: another writer's put.
        async fn move_anchor_by_another_writer(&self, anchor: Value) {
            let (mut payload, _) = self.owner_row("ke_fact").await;
            let object = payload["source_anchor"]["extensions"]["mindcore"]
                .as_object_mut()
                .expect("the anchor bag");
            object.insert("document_anchor".to_owned(), anchor);
            sqlx::query(
                "UPDATE knowledge_entries SET payload = ? \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
            )
            .bind(payload.to_string())
            .bind(&self.collection)
            .execute(&self.pool)
            .await
            .expect("the foreign anchor write");
        }

        /// One cognition record beside its carrier row, anchored to this document: the owner kind a
        /// decision must resolve through `cognition_records`, not through the carrier's own anchor.
        async fn seed_cognition_record(&self, host: &str, record_id: &str, anchor: Value) {
            let carrier = json!({
                "body": {"summary": "a cognition carrier"},
                "canonical_name": format!("{host} name"),
                "entry_id": host,
                "entry_type": "claim",
                "extensions": {},
                "modules": {},
                "schema_version": 1,
                "status": "confirmed",
            });
            sqlx::query(
                "INSERT INTO knowledge_entries (collection, entry_id, revision, payload, created_at, \
                 updated_at) VALUES (?, ?, 1, ?, '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
            )
            .bind(&self.collection)
            .bind(host)
            .bind(carrier.to_string())
            .execute(&self.pool)
            .await
            .expect("the cognition carrier");
            let record = json!({
                "kind": "belief",
                "record_id": record_id,
                "holder": {"kind": "knowledge_entry", "id": host, "namespace": "mindcore"},
                "extensions": {"mindcore": {"document_anchor": anchor}},
            });
            sqlx::query(
                "INSERT INTO cognition_records (collection, entry_id, append_seq, record_id, payload) \
                 VALUES (?, ?, 1, ?, ?)",
            )
            .bind(&self.collection)
            .bind(host)
            .bind(record_id)
            .bind(record.to_string())
            .execute(&self.pool)
            .await
            .expect("the cognition record");
        }

        /// The record row removed while its carrier stays.
        async fn remove_cognition_record(&self, record_id: &str) {
            sqlx::query("DELETE FROM cognition_records WHERE collection = ? AND record_id = ?")
                .bind(&self.collection)
                .bind(record_id)
                .execute(&self.pool)
                .await
                .expect("the removed record");
        }

        /// The owner row withdrawn through its own revocation marker, still present in storage.
        async fn revoke_owner(&self) {
            sqlx::query(
                "UPDATE knowledge_entries SET revoked_at = '2026-12-04T10:00:00.000Z' \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
            )
            .bind(&self.collection)
            .execute(&self.pool)
            .await
            .expect("the revoked owner");
        }

        /// The owner row superseded by a successor that exists, still present in storage.
        async fn supersede_owner(&self) {
            sqlx::query(
                "INSERT OR IGNORE INTO knowledge_entries \
                 (collection, entry_id, revision, payload, created_at, updated_at) \
                 VALUES (?, 'ke_successor', 1, '{\"entry_type\": \"claim\"}', \
                         '2026-12-01T00:00:00Z', '2026-12-01T00:00:00Z')",
            )
            .bind(&self.collection)
            .execute(&self.pool)
            .await
            .expect("the successor row");
            sqlx::query(
                "UPDATE knowledge_entries SET superseded_by = 'ke_successor' \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
            )
            .bind(&self.collection)
            .execute(&self.pool)
            .await
            .expect("the superseded owner");
        }

        /// An ordinary owner repair through the shared row writer: the anchor is put to a new value
        /// under the revision the row carries.
        async fn repair_owner(&self, anchor: Value) {
            let (mut payload, revision) = self.owner_row("ke_fact").await;
            payload["source_anchor"]["extensions"]["mindcore"]["document_anchor"] = anchor;
            let mut entry: KnowledgeEntry =
                serde_json::from_value(payload).expect("the owner entry");
            entry.revision = None;
            let mut tx = self.pool.begin().await.expect("begin the owner repair");
            if let SpokeResult::Reject(reject) = mindcore_sqlite::write_entry(
                &mut tx,
                &self.collection,
                entry,
                Some(revision as u64),
            )
            .await
            {
                panic!("the owner repair: {reject:?}");
            }
            tx.commit().await.expect("commit the owner repair");
        }

        /// The owner row removed, with its own history: what an orphan's decision outlives.
        async fn remove_owner_row(&self) {
            sqlx::query(
                "DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'ke_fact'",
            )
            .bind(&self.collection)
            .execute(&self.pool)
            .await
            .expect("the removed owner row");
            sqlx::query(
                "DELETE FROM knowledge_entry_revisions \
                 WHERE collection = ? AND entry_id = 'ke_fact'",
            )
            .bind(&self.collection)
            .execute(&self.pool)
            .await
            .expect("the removed owner history");
        }

        /// One operation row as an upgraded authority leaves it: a migrated generation, no fence.
        async fn insert_pending_operation(
            &self,
            key: &FindingKey,
            target: &AnchorTarget,
            generation: &str,
        ) {
            sqlx::query(
                "INSERT INTO finding_reanchor_operations (\
                     collection, owner_kind, owner_identity, document_collection, \
                     document_entry_id, section_id, finding_kind, document_version, reviewer, \
                     owner_collection, owner_entry_id, target_version, target_section, generation, \
                     state, attempted_at, claim_token, revision, started_at, finished_at\
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'ke_fact', ?, ?, ?, 'pending', NULL, \
                           NULL, NULL, ?, NULL)",
            )
            .bind(&key.collection)
            .bind(&key.owner_kind)
            .bind(key.owner_identity.to_string())
            .bind(&key.document_collection)
            .bind(&key.document_entry_id)
            .bind(&key.section_id)
            .bind(&key.finding_kind)
            .bind(key.document_version)
            .bind(OWNER)
            .bind(&self.collection)
            .bind(i64::try_from(target.version).expect("a version"))
            .bind(target.stored_section())
            .bind(generation)
            .bind("2026-12-04T09:00:00.000000000Z")
            .execute(&self.pool)
            .await
            .expect("the migrated operation row");
        }

        /// One operation row as a call that stopped after claiming its write leaves it.
        async fn insert_writing_operation(&self, key: &FindingKey, target: &AnchorTarget) {
            sqlx::query(
                "INSERT INTO finding_reanchor_operations (\
                     collection, owner_kind, owner_identity, document_collection, \
                     document_entry_id, section_id, finding_kind, document_version, reviewer, \
                     owner_collection, owner_entry_id, target_version, target_section, generation, \
                     state, attempted_at, claim_token, revision, started_at, finished_at\
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'ke_fact', ?, ?, 'rgn_crashed', 'writing', \
                           '2000-01-01T00:00:00.000000000Z', 'clm_crashed', NULL, ?, NULL)",
            )
            .bind(&key.collection)
            .bind(&key.owner_kind)
            .bind(key.owner_identity.to_string())
            .bind(&key.document_collection)
            .bind(&key.document_entry_id)
            .bind(&key.section_id)
            .bind(&key.finding_kind)
            .bind(key.document_version)
            .bind(OWNER)
            .bind(&self.collection)
            .bind(i64::try_from(target.version).expect("a version"))
            .bind(target.stored_section())
            .bind("2026-12-04T09:00:00.000000000Z")
            .bind("2026-12-04T09:00:00.000000000Z")
            .execute(&self.pool)
            .await
            .expect("the crashed operation row");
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
        principal_named(OWNER)
    }

    /// The same scope with the caller's own tenant binding, which the routed adapter selects from.
    fn bound_scope(principal: &str) -> Scope {
        let mut scope: Scope =
            serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches");
        mindcore_sqlite::bind_caller(&mut scope, principal, TENANT, SESSION);
        scope
    }

    fn principal_named(principal: &str) -> Principal {
        serde_json::from_value(json!({
            "principal_id": principal,
            "extensions": { "mindcore": { "tenant": TENANT } },
        }))
        .expect("principal JSON matches the schema")
    }

    fn scope() -> Scope {
        scope_named(OWNER)
    }

    fn scope_named(principal: &str) -> Scope {
        let mut scope: Scope =
            serde_json::from_value(json!({ "scope_id": MIND })).expect("scope JSON matches");
        mindcore_sqlite::bind_caller(&mut scope, principal, TENANT, "1733328000000000000-1");
        scope
    }

    /// One interleaving test at a time: the fault hooks are process-wide statics, and a parallel test
    /// would otherwise steal or release another test's arm. The guard is async because it is held
    /// across awaits.
    static FAULT_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    async fn fault_guard() -> tokio::sync::MutexGuard<'static, ()> {
        FAULT_LOCK.lock().await
    }

    /// The finding a seeded v1 anchor produces at the head, and the target a re-anchor names.
    async fn key_and_target(fixture: &Fixture) -> (FindingKey, AnchorTarget) {
        fixture.seed_owner(anchor(1)).await;
        fixture.grant().await;
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();
        let findings = fixture
            .review()
            .findings(&caller, &request_scope, &document)
            .await;
        let key = match findings {
            SpokeResult::Ok(findings) => {
                assert_eq!(findings.items.len(), 1, "the drifted anchor is the finding");
                findings.items[0].evidence.key.clone()
            }
            SpokeResult::Reject(reject) => panic!("the findings: {reject:?}"),
        };
        (
            key,
            AnchorTarget {
                version: 2,
                section: Some("alpha".to_owned()),
            },
        )
    }

    fn reason_of(reject: &spoke_operations::SpokeReject) -> &str {
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str)
            .unwrap_or_default()
    }

    fn expect_refused<T: std::fmt::Debug>(
        result: SpokeResult<T>,
        context: &str,
    ) -> spoke_operations::SpokeReject {
        match result {
            SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
            SpokeResult::Reject(reject) => reject,
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    /// A publication that lands before the boundary write is answered by a refusal that records
    /// nothing: the claim, the operation row and the write are all inside the rolled-back guard.
    #[tokio::test]
    async fn a_publication_before_the_write_refuses_and_records_nothing() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let review = fixture.review();
        let port = fixture.port();
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm(arrived, parked);
        let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let publish = async {
            let _ = reached.recv().await;
            fixture
                .publish_unfenced(&bytes("spec.source", "alpha body, revised again"))
                .await;
            let _ = release.send(());
        };
        let (answer, ()) = tokio::join!(reanchor, publish);
        let refused = expect_refused(answer, "a re-anchor under a moved head");
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(reason_of(&refused), HEAD_MOVED);
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            1,
            "the owner write never lands"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(
            fixture.count("finding_reanchor_operations").await,
            0,
            "the operation row the call opened is rolled back with it"
        );
    }

    /// A publication that lands after the write rolls the write back: the owner row, the operation and
    /// the decision are one transaction, so a refused call changed nothing.
    #[tokio::test]
    async fn a_publication_after_the_write_rolls_the_write_back() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let review = fixture.review();
        let port = fixture.port();
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_post_write(arrived, parked);
        let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let publish = async {
            let _ = reached.recv().await;
            fixture
                .publish_unfenced(&bytes("spec.source", "alpha body, revised again"))
                .await;
            let _ = release.send(());
        };
        let (answer, ()) = tokio::join!(reanchor, publish);
        let refused = expect_refused(answer, "a re-anchor whose head moved after its write");
        assert_eq!(reason_of(&refused), HEAD_MOVED, "{refused:?}");
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            1,
            "the written row is rolled back, not compensated"
        );
        assert_eq!(
            fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
                ["document_anchor"]["version"],
            json!(1)
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
    }

    /// A crash inside the guard rolls the claim and the owner write back: the operation is absent and
    /// the row untouched, so the retry is the first attempt and writes once.
    #[tokio::test]
    async fn a_crash_rolls_back_the_claim_and_the_owner_write() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let review = fixture.review();
        let port = fixture.port();
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();

        let (arrived, mut reached) = unbounded_channel();
        let (_release, parked) = unbounded_channel();
        faults::arm_post_write(arrived, parked);
        let crash = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            review.reanchor(&port, &caller, &request_scope, &document, &key, &target),
        )
        .await;
        assert!(crash.is_err(), "the call was dropped inside its guard");
        let _ = reached.try_recv();
        // The dropped transaction's rollback is scheduled by the driver; let it settle.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert_eq!(
            fixture.count("finding_reanchor_operations").await,
            0,
            "the claim is rolled back with the crash"
        );
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            1,
            "the write is rolled back with it"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);

        let reanchored = expect_ok(
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the retry after the crash",
        );
        assert_eq!(reanchored.revision, 2, "the retry writes once");
        assert_eq!(fixture.owner_row("ke_fact").await.1, 2);
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None))
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// A second call cannot enter while the holder's transaction is open: it waits, then answers the
    /// receipt the holder committed.
    #[tokio::test]
    async fn a_second_call_waits_for_the_holder_and_then_answers_its_receipt() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm(arrived, parked);
        let first = {
            let review = fixture.review();
            let port = fixture.port();
            let caller = caller.clone();
            let request_scope = request_scope.clone();
            let document = document.clone();
            let key = key.clone();
            let target = target.clone();
            tokio::spawn(async move {
                review
                    .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                    .await
            })
        };
        let _ = reached.recv().await;
        let mut second = {
            let review = fixture.review();
            let port = fixture.port();
            let caller = caller.clone();
            let request_scope = request_scope.clone();
            let document = document.clone();
            let key = key.clone();
            let target = target.clone();
            tokio::spawn(async move {
                review
                    .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                    .await
            })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut second)
                .await
                .is_err(),
            "the second call cannot enter the guard the first one holds"
        );
        let _ = release.send(());
        let first = expect_ok(
            first.await.expect("the first call's task"),
            "the call that held the guard",
        );
        let second = expect_ok(
            second.await.expect("the second call's task"),
            "the call that waited",
        );
        assert_eq!(first.revision, 2);
        assert_eq!(
            second.revision, 2,
            "the waiter answers the committed receipt"
        );
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            2,
            "one write, not two"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None))
        );
    }

    /// The key names a document as well as an owner: a written operation for one document never
    /// answers a call admitted for another, even when the owner's anchor now names the other at the
    /// same version and section.
    #[tokio::test]
    async fn a_key_for_another_document_cannot_answer_this_documents_receipt() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        // A second document with the same shape, so both heads and sections agree.
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.second",
                    None,
                    bytes("spec.second", "alpha body"),
                )])
                .await,
            "the second document's create",
        );
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.second",
                    Some(1),
                    bytes("spec.second", "alpha body, revised"),
                )])
                .await,
            "the second document's update",
        );
        let (key, target) = key_and_target(&fixture).await;
        expect_ok(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "the first document's re-anchor",
        );
        // The owner has since moved to the second document, at the same version and section.
        fixture
            .move_anchor_by_another_writer(json!({
                "collection": fixture.collection,
                "entry_id": "spec.second",
                "version": 2,
                "section": "alpha",
            }))
            .await;
        let before = fixture.owner_row("ke_fact").await;

        let refused = expect_refused(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &DocumentRef {
                        collection: fixture.collection.clone(),
                        entry_id: "spec.second".to_owned(),
                    },
                    &key,
                    &target,
                )
                .await,
            "a key computed for another document",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
        assert_eq!(
            fixture.owner_row("ke_fact").await,
            before,
            "nothing was written"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 1);
    }

    /// A grant withdrawn between admission and the probe refuses there: the probe answers a receipt
    /// and finishes a proven write without a put, so it makes the same three decisions again. The
    /// call under test is a replay — the one path that answers without the guard's own check.
    #[tokio::test]
    async fn a_grant_withdrawn_after_admission_refuses_before_the_probe_writes() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        expect_ok(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "the recorded re-anchor",
        );
        let owner = fixture.owner_row("ke_fact").await;

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_after_admission(arrived, parked);
        let reanchor = {
            let review = fixture.review();
            let port = fixture.port();
            let document = fixture.document();
            let key = key.clone();
            let target = target.clone();
            tokio::spawn(async move {
                review
                    .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                    .await
            })
        };
        let _ = reached.recv().await;
        sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-04T10:00:00.000Z'")
            .execute(&fixture.pool)
            .await
            .expect("the withdrawal");
        let _ = release.send(());

        let refused = expect_refused(
            reanchor.await.expect("the re-anchor's task"),
            "the replay after the grant was withdrawn",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotAuthorized, "{refused:?}");
        assert_eq!(
            fixture.owner_row("ke_fact").await,
            owner,
            "the replay wrote nothing and the receipt was withheld"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 1);
    }

    /// The publish's metadata row is not a knowledge row: it never lists, never consumes the bound,
    /// and a deleted document keeps none — an older non-delete replay cannot bring it back.
    #[tokio::test]
    async fn a_published_documents_metadata_row_is_not_a_listed_row_and_a_delete_keeps_it_gone() {
        let fixture = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&fixture.pool).await,
            "the empty tenant's activation",
        );
        let (first, first_digest) = request_identity();
        expect_ok(
            fixture
                .gate_write(
                    &first,
                    &first_digest,
                    vec![("spec.source", None, bytes("spec.source", "alpha body"))],
                )
                .await,
            "the create",
        );
        let (second, second_digest) = request_identity();
        let revised = bytes("spec.source", "alpha body, revised");
        expect_ok(
            fixture
                .gate_write(
                    &second,
                    &second_digest,
                    vec![("spec.source", Some(1), revised.clone())],
                )
                .await,
            "the update",
        );
        assert_eq!(fixture.rows_of("spec.source").await, 1);

        // The ordinary row list is unchanged by the publish.
        let mut transaction = fixture.pool.begin().await.expect("begin the list");
        let listed = expect_ok(
            mindcore_sqlite::list_entries_in(&mut transaction, &fixture.collection).await,
            "the ordinary list",
        );
        transaction.commit().await.expect("end the list");
        assert!(
            listed.iter().all(|entry| entry.entry_id != "spec.source"),
            "the metadata row is not a knowledge row"
        );

        // The document is deleted: its record goes with it.
        expect_ok(
            fixture
                .gate_publish(vec![("spec.source", Some(2), Vec::new())])
                .await,
            "the delete",
        );
        assert_eq!(
            fixture.rows_of("spec.source").await,
            0,
            "the delete removed it"
        );
        let mut transaction = fixture.pool.begin().await.expect("begin the list");
        let admitted = expect_ok(
            mindcore_sqlite::history_document_admitted_in(
                &mut transaction,
                std::slice::from_ref(&fixture.collection),
                &fixture.document(),
                OWNER,
            )
            .await,
            "the admission read",
        );
        transaction.commit().await.expect("end the read");
        assert!(!admitted, "a deleted document is not admitted");

        // An older non-delete replay cannot recreate it: step 8 reads the host's own head.
        expect_ok(
            fixture
                .gate_write(
                    &second,
                    &second_digest,
                    vec![("spec.source", Some(1), revised)],
                )
                .await,
            "the replay of the update",
        );
        assert_eq!(
            fixture.rows_of("spec.source").await,
            0,
            "the replay did not recreate the row"
        );
    }

    /// A finding that stops being evidence between the probe and the guard refuses there: the guard
    /// recomputes the owner's findings inside its own transaction instead of trusting the probe.
    #[tokio::test]
    async fn a_finding_repaired_between_probe_and_guard_refuses_at_the_guard() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_before_guard(arrived, parked);
        let reanchor = {
            let review = fixture.review();
            let port = fixture.port();
            let document = fixture.document();
            let key = key.clone();
            let target = target.clone();
            tokio::spawn(async move {
                review
                    .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                    .await
            })
        };
        let _ = reached.recv().await;
        // Between the probe and the guard, the owner repairs its own anchor: the drift the key names
        // is gone, so the guard's recompute — a lineage successor acquiring its section would leave
        // the same trace — must refuse instead of recording the decision.
        fixture.repair_owner(anchor(2)).await;
        let repaired = fixture.owner_row("ke_fact").await;
        let _ = release.send(());

        let refused = expect_refused(
            reanchor.await.expect("the re-anchor's task"),
            "a re-anchor whose evidence left between probe and guard",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
        assert_eq!(
            fixture.owner_row("ke_fact").await,
            repaired,
            "the repaired owner is untouched"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
    }

    /// A tombstone published between admission and the written-receipt probe refuses there: the probe
    /// re-admits on its own transaction, so the disclosure row that is still standing admits nothing.
    #[tokio::test]
    async fn a_tombstone_between_admission_and_the_written_probe_refuses() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        expect_ok(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "the recorded re-anchor",
        );
        let owner = fixture.owner_row("ke_fact").await;

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_after_admission(arrived, parked);
        let replay = {
            let review = fixture.review();
            let port = fixture.port();
            let document = fixture.document();
            let key = key.clone();
            let target = target.clone();
            tokio::spawn(async move {
                review
                    .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                    .await
            })
        };
        let _ = reached.recv().await;
        // The document is deleted between admission and the probe, and its disclosure row is put
        // back by the metadata entry itself: only the probe's own head check can refuse this.
        expect_ok(
            fixture
                .gate_publish(vec![("spec.source", Some(2), Vec::new())])
                .await,
            "the delete",
        );
        expect_ok(
            fixture.try_seed_document("spec.source").await,
            "the disclosure row restored over a tombstone",
        );
        assert_eq!(fixture.rows_of("spec.source").await, 1);
        let _ = release.send(());

        let refused = expect_refused(
            replay.await.expect("the replay's task"),
            "the written receipt of a deleted document",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert!(refused.details.is_none(), "the absence carries no details");
        assert_eq!(
            fixture.owner_row("ke_fact").await,
            owner,
            "the replay wrote nothing"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 1);
    }

    /// A cognition record's finding is decided through the record, not through its carrier's own
    /// anchor: a live record validates, and a removed record refuses without a decision.
    #[tokio::test]
    async fn a_cognition_records_finding_is_decided_and_a_removed_record_is_not() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        fixture.grant().await;
        fixture
            .seed_cognition_record("ke_record_host", "rec_belief", anchor(1))
            .await;
        let findings = expect_ok(
            fixture
                .review()
                .findings(&principal(), &scope(), &fixture.document())
                .await,
            "the cognition listing",
        );
        let key = findings
            .items
            .iter()
            .find(|item| item.evidence.key.owner_kind == "cognition_record")
            .map(|item| item.evidence.key.clone())
            .expect("the record's drift is a finding");

        let decided = expect_ok(
            fixture
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    DecisionStatus::Acknowledged,
                    None,
                )
                .await,
            "a decision on a live cognition finding",
        );
        assert_eq!(decided.status, DecisionStatus::Acknowledged);
        assert_eq!(decided.reviewer, "p_reviewer");

        // The record row is what owns the finding: gone, the key names nothing decidable.
        fixture.remove_cognition_record("rec_belief").await;
        let before = fixture.count("finding_review_decisions").await;
        let refused = expect_refused(
            fixture
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    DecisionStatus::Dismissed,
                    None,
                )
                .await,
            "a decision on a removed record",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
        assert_eq!(
            fixture.count("finding_review_decisions").await,
            before,
            "no decision was recorded"
        );
    }

    /// An owner re-cited to a version the head's section matches is no longer the drifted evidence
    /// the key describes, even though its anchor still lags the head.
    #[tokio::test]
    async fn a_decision_on_a_recitation_that_matches_the_head_refuses_without_mutation() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&fixture.pool).await,
            "the empty tenant's activation",
        );
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    None,
                    bytes("spec.source", "alpha one"),
                )])
                .await,
            "the create",
        );
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    Some(1),
                    bytes("spec.source", "alpha two"),
                )])
                .await,
            "the second version",
        );
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    Some(2),
                    bytes("spec.source", "alpha two"),
                )])
                .await,
            "the third version",
        );
        fixture.seed_owner(anchor(1)).await;
        fixture.grant().await;
        let findings = expect_ok(
            fixture
                .review()
                .findings(&principal(), &scope(), &fixture.document())
                .await,
            "the listing",
        );
        assert_eq!(
            findings.items.len(),
            1,
            "the v1 citation drifts from head v3"
        );
        let key = findings.items[0].evidence.key.clone();

        // The owner re-cites v2, whose alpha matches the head: the anchor still lags, the evidence
        // does not.
        fixture.repair_owner(anchor(2)).await;
        let before = fixture.count("finding_review_decisions").await;
        let refused = expect_refused(
            fixture
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    DecisionStatus::Accepted,
                    None,
                )
                .await,
            "a decision on a re-cited owner",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
        assert_eq!(
            fixture.count("finding_review_decisions").await,
            before,
            "no decision was recorded"
        );
    }

    /// A metadata row that outlives its document does not admit it: admission verifies the head and
    /// the claim, not the row.
    #[tokio::test]
    async fn a_metadata_row_that_outlives_its_document_does_not_admit_it() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&fixture.pool).await,
            "the empty tenant's activation",
        );
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    None,
                    bytes("spec.source", "alpha body"),
                )])
                .await,
            "the create",
        );
        expect_ok(
            fixture
                .gate_publish(vec![("spec.source", Some(1), Vec::new())])
                .await,
            "the delete",
        );
        assert_eq!(
            fixture.rows_of("spec.source").await,
            0,
            "the delete removed it"
        );
        // The row the race used to leave behind, written by the metadata entry itself: the claim is
        // still `published`, so the row write succeeds and only admission's head check refuses it.
        expect_ok(
            fixture.try_seed_document("spec.source").await,
            "a metadata row restored over a tombstone",
        );
        assert_eq!(fixture.rows_of("spec.source").await, 1);
        fixture.seed_owner(anchor(1)).await;
        fixture.grant().await;
        let refused = expect_refused(
            fixture
                .review()
                .findings(&principal(), &scope(), &fixture.document())
                .await,
            "the listing of a deleted document",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert!(refused.details.is_none(), "the absence carries no details");
    }

    /// A stale non-delete replay cannot recreate a row after the delete that removed it: step 8 holds
    /// the publication fence from its head observation to its row write, so the delete that would
    /// overtake it cannot land inside that window.
    #[tokio::test]
    async fn a_stale_replays_metadata_row_cannot_outlive_the_delete_that_removed_it() {
        let _guard = fault_guard().await;
        let fixture = Arc::new(Fixture::open().await);
        // v3 through a request we can replay; the document is then deleted.
        let (replayed, digest) = request_identity();
        let third = bytes("spec.source", "alpha body, third");
        expect_ok(
            fixture
                .gate_write(
                    &replayed,
                    &digest,
                    vec![("spec.source", Some(2), third.clone())],
                )
                .await,
            "the third version",
        );

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        crate::entry::gate::faults::arm_metadata_park(arrived, parked);
        // The replay parks inside step 8, holding the fence, after reading the non-deleted head.
        let replay = {
            let fixture = Arc::clone(&fixture);
            tokio::spawn(async move {
                fixture
                    .gate_write(&replayed, &digest, vec![("spec.source", Some(2), third)])
                    .await
            })
        };
        let _ = reached.recv().await;
        assert_eq!(
            fixture.head("spec.source").await,
            Some(3),
            "the replay observed a live head"
        );

        // The delete cannot land inside the replay's fence.
        let mut delete = {
            let fixture = Arc::clone(&fixture);
            tokio::spawn(async move {
                fixture
                    .gate_publish(vec![("spec.source", Some(3), Vec::new())])
                    .await
            })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut delete)
                .await
                .is_err(),
            "the delete waits for the replay's metadata fence"
        );
        assert_eq!(
            fixture.head("spec.source").await,
            Some(3),
            "no head moved inside the fence"
        );
        let _ = release.send(());
        expect_ok(replay.await.expect("the replay's task"), "the replay");
        expect_ok(delete.await.expect("the delete's task"), "the delete");

        // The delete's own step 8 removed the row the replay wrote, because it ran after it.
        assert_eq!(fixture.head("spec.source").await, Some(4));
        assert_eq!(
            fixture.rows_of("spec.source").await,
            0,
            "the row did not outlive the delete"
        );
        assert_eq!(
            fixture.claim_state("spec.source").await.as_deref(),
            Some("published")
        );
    }

    /// A decision whose owner row is gone is still this document's review state; one whose owner is
    /// present but hidden stays invisible, so the orphan rules cannot leak a peer's decision.
    #[tokio::test]
    async fn a_decision_whose_owner_is_gone_is_still_reported_and_a_hidden_one_is_not() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, _target) = key_and_target(&fixture).await;
        expect_ok(
            fixture
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    DecisionStatus::Dismissed,
                    None,
                )
                .await,
            "the decision",
        );

        // The owner row is gone; the decision survives and is reported.
        fixture.remove_owner_row().await;
        let findings = expect_ok(
            fixture
                .review()
                .findings(&principal(), &scope(), &fixture.document())
                .await,
            "the orphaned listing",
        );
        let orphan = findings
            .orphaned
            .iter()
            .find(|decision| decision.key == key)
            .expect("the decision outlives its owner");
        assert_eq!(orphan.status, DecisionStatus::Dismissed);

        // A withdrawn owner still has a storage row: it is withheld, not reported.
        let revoked = Fixture::open().await;
        let (revoked_key, _) = key_and_target(&revoked).await;
        expect_ok(
            revoked
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &revoked.document(),
                    &revoked_key,
                    DecisionStatus::Acknowledged,
                    None,
                )
                .await,
            "the revoked owner's decision",
        );
        revoked.revoke_owner().await;
        let findings = expect_ok(
            revoked
                .review()
                .findings(&principal(), &scope(), &revoked.document())
                .await,
            "the revoked listing",
        );
        assert!(
            findings
                .orphaned
                .iter()
                .all(|decision| decision.key != revoked_key),
            "a revoked owner's decision is withheld"
        );

        // A successor replaced the owner: its row is there, so the decision is withheld too.
        let superseded = Fixture::open().await;
        let (superseded_key, _) = key_and_target(&superseded).await;
        expect_ok(
            superseded
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &superseded.document(),
                    &superseded_key,
                    DecisionStatus::Acknowledged,
                    None,
                )
                .await,
            "the superseded owner's decision",
        );
        superseded.supersede_owner().await;
        let findings = expect_ok(
            superseded
                .review()
                .findings(&principal(), &scope(), &superseded.document())
                .await,
            "the superseded listing",
        );
        assert!(
            findings
                .orphaned
                .iter()
                .all(|decision| decision.key != superseded_key),
            "a superseded owner's decision is withheld"
        );

        // A present but hidden owner keeps its decision out of the listing.
        let hidden = Fixture::open().await;
        let (hidden_key, _) = key_and_target(&hidden).await;
        expect_ok(
            hidden
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &hidden.document(),
                    &hidden_key,
                    DecisionStatus::Accepted,
                    None,
                )
                .await,
            "the hidden owner's decision",
        );
        let (mut payload, _) = hidden.owner_row("ke_fact").await;
        if let Some(object) = payload.as_object_mut() {
            object.remove("owner");
            object.insert("disclosure".to_owned(), json!("owner-private"));
        }
        sqlx::query(
            "UPDATE knowledge_entries SET payload = ? \
             WHERE collection = ? AND entry_id = 'ke_fact'",
        )
        .bind(payload.to_string())
        .bind(&hidden.collection)
        .execute(&hidden.pool)
        .await
        .expect("the owner made hidden");
        let findings = expect_ok(
            hidden
                .review()
                .findings(&principal(), &scope(), &hidden.document())
                .await,
            "the hidden listing",
        );
        assert!(
            findings
                .orphaned
                .iter()
                .all(|decision| decision.key != hidden_key),
            "a hidden owner's decision is not listed"
        );
    }

    /// A key listed before an ordinary owner repair describes evidence the document no longer
    /// carries: the decision refuses without writing, even though the projection still names it.
    #[tokio::test]
    async fn a_decision_on_a_repaired_owner_refuses_without_mutation() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, _target) = key_and_target(&fixture).await;
        let findings = expect_ok(
            fixture
                .review()
                .findings(&principal(), &scope(), &fixture.document())
                .await,
            "the listing",
        );
        assert_eq!(findings.items.len(), 1, "the drifted anchor is listed");

        // The owner repairs itself to the head through the ordinary row writer: no rebuild runs.
        fixture.repair_owner(anchor(2)).await;
        let before = fixture.count("finding_review_decisions").await;

        let refused = expect_refused(
            fixture
                .review()
                .decide(
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    DecisionStatus::Accepted,
                    None,
                )
                .await,
            "a decision on a repaired owner",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotFound, "{refused:?}");
        assert_eq!(reason_of(&refused), FINDING_NOT_FOUND);
        assert_eq!(
            fixture.count("finding_review_decisions").await,
            before,
            "no decision was recorded"
        );
    }

    /// An anchor another writer moved to the target carries no generation of this operation, so a
    /// fresh call refuses it rather than claiming a write nobody recorded.
    #[tokio::test]
    async fn a_foreign_anchor_is_never_claimed_as_the_operations_write() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        fixture.move_anchor_by_another_writer(anchor(2)).await;
        let before = fixture.owner_row("ke_fact").await.1;

        let refused = expect_refused(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "a foreign anchor at the target",
        );
        assert_eq!(reason_of(&refused), ALREADY_AT_TARGET, "{refused:?}");
        assert_eq!(fixture.owner_row("ke_fact").await.1, before);
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
    }

    /// An operation migrated with a generation its anchor never carried cannot prove a write: the
    /// retry writes once under that generation and only then records.
    #[tokio::test]
    async fn a_migrated_operation_without_a_provenance_is_written_again() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        fixture
            .insert_pending_operation(&key, &target, "rgn_migrated")
            .await;
        // The migrated anchor already names the target but carries no generation.
        fixture.move_anchor_by_another_writer(anchor(2)).await;
        let before = fixture.owner_row("ke_fact").await.1;
        assert_eq!(fixture.count("finding_review_decisions").await, 0);

        let reanchored = expect_ok(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "the retry of a migrated operation",
        );
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            before + 1,
            "the unproven write is made again"
        );
        assert_eq!(reanchored.revision, before as u64 + 1);
        assert_eq!(
            fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
                ["document_anchor"]["generation"],
            json!("rgn_migrated"),
            "the written anchor carries the operation's own generation"
        );
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(before + 1), None))
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// How many scoped puts reached one store wrapper.
    #[derive(Default)]
    struct Seen {
        in_tx: std::sync::atomic::AtomicUsize,
    }

    /// One store wrapper that counts the writes reaching it through either entry point.
    struct Recording {
        inner: Arc<dyn ScopedKnowledgeBoundary>,
        seen: Arc<Seen>,
    }

    #[async_trait]
    impl ScopedKnowledgePort for Recording {
        async fn get_scoped_knowledge_entry(
            &self,
            scope: &Scope,
            entry_id: &str,
        ) -> SpokeResult<KnowledgeEntry> {
            self.inner.get_scoped_knowledge_entry(scope, entry_id).await
        }

        async fn put_scoped_knowledge_entry(
            &self,
            scope: &Scope,
            entry: KnowledgeEntry,
            expected_base_revision: Option<u64>,
        ) -> SpokeResult<KnowledgeEntry> {
            // The wrapper's own ordinary put is the guarded method it implements below.
            self.put_scoped_knowledge_entry_guarded(
                scope,
                entry,
                expected_base_revision,
                &mut NoGuard,
            )
            .await
        }

        async fn list_scoped_knowledge_entries(
            &self,
            scope: &Scope,
        ) -> SpokeResult<Vec<KnowledgeEntry>> {
            self.inner.list_scoped_knowledge_entries(scope).await
        }
    }

    #[async_trait]
    impl ScopedKnowledgePortInTx for Recording {
        async fn put_scoped_knowledge_entry_guarded(
            &self,
            scope: &Scope,
            entry: KnowledgeEntry,
            expected_base_revision: Option<u64>,
            guard: &mut dyn ScopedPutGuard,
        ) -> SpokeResult<KnowledgeEntry> {
            self.seen
                .in_tx
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.inner
                .put_scoped_knowledge_entry_guarded(scope, entry, expected_base_revision, guard)
                .await
        }
    }

    /// The re-anchor writes through the configured port's wrapped store: a wrapper around that store
    /// sees the in-transaction write, so the path is the boundary and not a bypass.
    #[tokio::test]
    async fn a_configured_wrapper_observes_the_reanchors_write() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let seen = Arc::new(Seen::default());
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
        let wrapper: Arc<dyn ScopedKnowledgeBoundary> = Arc::new(Recording {
            inner: routed.clone(),
            seen: Arc::clone(&seen),
        });
        let port = MindKnowledgePort::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            wrapper,
            routed.clone(),
        );

        let reanchored = expect_ok(
            fixture
                .review()
                .reanchor(
                    &port,
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "the re-anchor through the configured wrapper",
        );
        assert_eq!(reanchored.revision, 2);
        assert_eq!(
            seen.in_tx.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the configured wrapper's in-transaction write received the re-anchor"
        );
        assert_eq!(fixture.owner_row("ke_fact").await.1, 2);
    }

    /// One store wrapper whose whole policy lives in the guarded method: it refuses every scoped put
    /// and counts the calls, so an ordinary put and a re-anchor meet the same policy once each.
    struct Refusing {
        inner: Arc<dyn ScopedKnowledgeBoundary>,
        seen: Arc<Seen>,
    }

    #[async_trait]
    impl ScopedKnowledgePort for Refusing {
        async fn get_scoped_knowledge_entry(
            &self,
            scope: &Scope,
            entry_id: &str,
        ) -> SpokeResult<KnowledgeEntry> {
            self.inner.get_scoped_knowledge_entry(scope, entry_id).await
        }

        async fn put_scoped_knowledge_entry(
            &self,
            scope: &Scope,
            entry: KnowledgeEntry,
            expected_base_revision: Option<u64>,
        ) -> SpokeResult<KnowledgeEntry> {
            self.put_scoped_knowledge_entry_guarded(
                scope,
                entry,
                expected_base_revision,
                &mut NoGuard,
            )
            .await
        }

        async fn list_scoped_knowledge_entries(
            &self,
            scope: &Scope,
        ) -> SpokeResult<Vec<KnowledgeEntry>> {
            self.inner.list_scoped_knowledge_entries(scope).await
        }
    }

    #[async_trait]
    impl ScopedKnowledgePortInTx for Refusing {
        async fn put_scoped_knowledge_entry_guarded(
            &self,
            _scope: &Scope,
            _entry: KnowledgeEntry,
            _expected_base_revision: Option<u64>,
            _guard: &mut dyn ScopedPutGuard,
        ) -> SpokeResult<KnowledgeEntry> {
            self.seen
                .in_tx
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            spoke_reject(
                SpokeRejectCode::NotAuthorized,
                "the wrapper's audit refused this put",
                None,
            )
        }
    }

    /// A wrapper that implements only the guarded method applies its policy to both write paths: the
    /// ordinary put and the re-anchor meet it once each and answer its refusal, so nothing bypasses it.
    #[tokio::test]
    async fn a_wrapper_policy_covers_the_ordinary_put_and_the_reanchor_once() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let seen = Arc::new(Seen::default());
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
        let wrapper: Arc<dyn ScopedKnowledgeBoundary> = Arc::new(Refusing {
            inner: routed.clone(),
            seen: Arc::clone(&seen),
        });
        let port = MindKnowledgePort::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            wrapper,
            routed.clone(),
        );
        let request_scope = scope();
        let caller = principal();
        let document = fixture.document();

        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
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
            schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": "docs/spec.source",
                    "extensions": {"mindcore": {"document_anchor": anchor(1)}},
                }))
                .expect("the anchor shape parses"),
            ),
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let ordinary = expect_refused(
            port.put_scoped_knowledge_entry(&request_scope, entry, None)
                .await,
            "the ordinary put through the wrapper",
        );
        let reanchored = expect_refused(
            fixture
                .review()
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the re-anchor through the wrapper",
        );
        assert_eq!(
            (ordinary.code, ordinary.message),
            (reanchored.code, reanchored.message),
            "one policy, one refusal, for both write paths"
        );
        assert_eq!(
            seen.in_tx.load(std::sync::atomic::Ordering::SeqCst),
            2,
            "each write path met the guarded method once"
        );
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            1,
            "nothing was written"
        );
    }

    /// A store wrapper that answers every scoped put with a raw storage fault.
    struct Faulting {
        inner: Arc<dyn ScopedKnowledgeBoundary>,
    }

    #[async_trait]
    impl ScopedKnowledgePort for Faulting {
        async fn get_scoped_knowledge_entry(
            &self,
            scope: &Scope,
            entry_id: &str,
        ) -> SpokeResult<KnowledgeEntry> {
            self.inner.get_scoped_knowledge_entry(scope, entry_id).await
        }

        async fn put_scoped_knowledge_entry(
            &self,
            scope: &Scope,
            entry: KnowledgeEntry,
            expected_base_revision: Option<u64>,
        ) -> SpokeResult<KnowledgeEntry> {
            self.put_scoped_knowledge_entry_guarded(
                scope,
                entry,
                expected_base_revision,
                &mut NoGuard,
            )
            .await
        }

        async fn list_scoped_knowledge_entries(
            &self,
            scope: &Scope,
        ) -> SpokeResult<Vec<KnowledgeEntry>> {
            self.inner.list_scoped_knowledge_entries(scope).await
        }
    }

    #[async_trait]
    impl ScopedKnowledgePortInTx for Faulting {
        async fn put_scoped_knowledge_entry_guarded(
            &self,
            _scope: &Scope,
            _entry: KnowledgeEntry,
            _expected_base_revision: Option<u64>,
            _guard: &mut dyn ScopedPutGuard,
        ) -> SpokeResult<KnowledgeEntry> {
            let mut details = serde_json::Map::new();
            details.insert(
                "sqlite".to_owned(),
                json!("database is locked at /raw/path"),
            );
            spoke_reject(
                SpokeRejectCode::InternalError,
                "raw storage detail",
                Some(details),
            )
        }
    }

    /// A guard that turns the entry it was handed into a document.
    struct Documenting;

    #[async_trait]
    impl ScopedPutGuard for Documenting {
        async fn before(
            &mut self,
            _transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
            entry: &mut KnowledgeEntry,
        ) -> SpokeResult<()> {
            entry.entry_type = "spec".to_owned();
            SpokeResult::Ok(())
        }

        async fn after(
            &mut self,
            _transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
            _stored: &KnowledgeEntry,
        ) -> SpokeResult<()> {
            SpokeResult::Ok(())
        }
    }

    /// A target section the version does not carry is refused before the boundary writes anything.
    #[tokio::test]
    async fn a_target_section_the_version_does_not_carry_is_refused() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, _) = key_and_target(&fixture).await;
        let owner = fixture.owner_row("ke_fact").await;

        let refused = expect_refused(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &AnchorTarget {
                        version: 2,
                        section: Some("nope".to_owned()),
                    },
                )
                .await,
            "a target section the version does not carry",
        );
        assert_eq!(reason_of(&refused), TARGET_SECTION_MISSING, "{refused:?}");
        assert_eq!(fixture.owner_row("ke_fact").await, owner);
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
    }

    /// A storage fault on either row-put entry is the port's fixed refusal, with no raw detail.
    #[tokio::test]
    async fn a_storage_fault_on_a_row_put_is_the_fixed_refusal() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
        let port = MindKnowledgePort::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            Arc::new(Faulting {
                inner: routed.clone(),
            }),
            routed.clone(),
        );
        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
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
            schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": "docs/spec.source",
                    "extensions": {"mindcore": {"document_anchor": anchor(1)}},
                }))
                .expect("the anchor shape parses"),
            ),
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let ordinary = expect_refused(
            port.put_scoped_knowledge_entry(&scope(), entry, None).await,
            "a faulting ordinary row put",
        );
        assert_eq!(ordinary.code, SpokeRejectCode::InternalError);
        assert_eq!(ordinary.message, "knowledge storage is unavailable");
        assert!(ordinary.details.is_none(), "{ordinary:?}");

        let reanchored = expect_refused(
            fixture
                .review()
                .reanchor(
                    &port,
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "a faulting re-anchor",
        );
        assert_eq!(reanchored.message, "knowledge storage is unavailable");
        assert!(reanchored.details.is_none(), "{reanchored:?}");
    }

    /// A replay answers the recorded receipt and never rewrites an existing decision.
    #[tokio::test]
    async fn a_replay_never_rewrites_an_existing_decision() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let review = fixture.review();
        let port = fixture.port();
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();
        let first = expect_ok(
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the re-anchor",
        );
        // A later manual decision on the same key (an operator's override) must survive a replay.
        sqlx::query(
            "UPDATE finding_review_decisions SET status = 'dismissed', reviewer = 'p_manual'",
        )
        .execute(&fixture.pool)
        .await
        .expect("the manual decision");
        let replay = expect_ok(
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the replay",
        );
        assert_eq!(replay.revision, first.revision);
        assert_eq!(replay.decision.status, DecisionStatus::Reanchored);
        let (status, reviewer): (String, String) =
            sqlx::query_as("SELECT status, reviewer FROM finding_review_decisions")
                .fetch_one(&fixture.pool)
                .await
                .expect("the decision row");
        assert_eq!(
            (status.as_str(), reviewer.as_str()),
            ("dismissed", "p_manual"),
            "the replay wrote no decision"
        );
    }

    /// The write port must be bound to the root the review face reads.
    #[tokio::test]
    async fn a_write_port_on_another_root_is_refused() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let other = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let document = fixture.document();

        let refused = expect_refused(
            fixture
                .review()
                .reanchor(
                    &other.port(),
                    &principal(),
                    &scope(),
                    &document,
                    &key,
                    &target,
                )
                .await,
            "a re-anchor through another root's port",
        );
        assert_eq!(reason_of(&refused), REANCHOR_ROOT_MISMATCH, "{refused:?}");
        assert_eq!(fixture.owner_row("ke_fact").await.1, 1);
    }

    /// A withdrawal between the probe and the boundary leaves no mutation: the guard re-checks the
    /// caller's live grant in the transaction that would record the decision.
    #[tokio::test]
    async fn a_withdrawal_before_the_boundary_leaves_no_mutation() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let review = fixture.review();
        let port = fixture.port();
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();
        let owner = fixture.owner_row("ke_fact").await;

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_before_guard(arrived, parked);
        let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let withdraw = async {
            let _ = reached.recv().await;
            sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-04T10:00:00.000Z'")
                .execute(&fixture.pool)
                .await
                .expect("the withdrawal");
            let _ = release.send(());
        };
        let (answer, ()) = tokio::join!(reanchor, withdraw);
        let refused = expect_refused(answer, "a re-anchor after the grant was withdrawn");
        assert_eq!(refused.code, SpokeRejectCode::NotAuthorized, "{refused:?}");
        assert_eq!(
            fixture.owner_row("ke_fact").await,
            owner,
            "nothing was written"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
        assert_eq!(fixture.count("finding_reanchor_operations").await, 0);
    }

    /// The routed put adapter answers a failed statement with the fixed refusal: a direct caller of
    /// `RoutedKnowledgeStore` never receives the local store's table names, and the outer port's
    /// sanitization is not what stands between them.
    #[tokio::test]
    async fn a_routed_put_fault_is_the_fixed_storage_refusal() {
        let fixture = Fixture::open().await;
        let routed = RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities));
        sqlx::query("ALTER TABLE knowledge_entries RENAME TO knowledge_entries_hidden")
            .execute(&fixture.pool)
            .await
            .expect("the fault");
        let refused = expect_refused(
            routed
                .put_scoped_knowledge_entry(
                    &bound_scope(OWNER),
                    fixture.metadata_entry("ke_fact", "claim"),
                    None,
                )
                .await,
            "a routed put over a failed statement",
        );
        assert_eq!(refused.code, SpokeRejectCode::InternalError);
        assert_eq!(refused.message, "knowledge storage is unavailable");
        assert!(refused.details.is_none(), "{refused:?}");
    }

    /// A guard cannot turn a row write into a document write: the final row boundary refuses it.
    #[tokio::test]
    async fn a_guard_cannot_write_a_document_through_the_row_boundary() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        fixture.grant().await;
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&fixture.authorities)));
        let entry = KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody::default(),
            canonical_name: KnowledgeEntryCanonicalName::try_from("ke_row name".to_owned())
                .expect("a canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: "ke_row".to_owned(),
            entry_type: "claim".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: None,
            schema_version: std::num::NonZeroU64::new(1).expect("a non-zero schema"),
            source_anchor: Some(
                serde_json::from_value(json!({
                    "schema_version": 1,
                    "source_id": "docs/spec.source",
                    "extensions": {"mindcore": {"document_anchor": anchor(1)}},
                }))
                .expect("the anchor shape parses"),
            ),
            status: "confirmed".to_owned(),
            updated_at: None,
        };
        let refused = expect_refused(
            mindcore_sqlite::ScopedKnowledgePortInTx::put_scoped_knowledge_entry_guarded(
                routed.as_ref(),
                &scope(),
                entry,
                None,
                &mut Documenting,
            )
            .await,
            "a guard that documents a row write",
        );
        assert_eq!(
            reason_of(&refused),
            "DOCUMENT_IN_TRANSACTION",
            "{refused:?}"
        );
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id = 'ke_row'")
                .fetch_one(&fixture.pool)
                .await
                .expect("the row count");
        assert_eq!(rows, 0, "no row was written");
    }

    /// A publish is what gives a document its metadata row: the gate ensures it after the receipt,
    /// the row moves neither claim nor head, a later publish meets the row it already has, and the
    /// review face admits the document through it.
    #[tokio::test]
    async fn a_gate_publish_creates_the_metadata_row_review_admission_reads() {
        let fixture = Fixture::open().await;
        assert_eq!(
            fixture.rows_of("spec.source").await,
            1,
            "the publish created the row"
        );
        let (payload, revision) = fixture.owner_row("spec.source").await;
        assert_eq!(revision, 1, "the row is at its first revision");
        assert_eq!(payload["entry_type"], json!("spec"));
        assert_eq!(
            fixture.claim_state("spec.source").await.as_deref(),
            Some("published"),
            "the row write left the claim to the gate"
        );
        assert_eq!(fixture.head("spec.source").await, Some(2));

        // A later publish meets the row it already has: nothing is duplicated and nothing is
        // rewritten.
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.source",
                    Some(2),
                    bytes("spec.source", "alpha body, third"),
                )])
                .await,
            "the third version",
        );
        assert_eq!(fixture.rows_of("spec.source").await, 1, "no second row");
        assert_eq!(
            fixture.owner_row("spec.source").await.1,
            1,
            "the existing row is not rewritten"
        );
        assert_eq!(fixture.head("spec.source").await, Some(3));

        // The row is the disclosure record admission reads: the drift finding is reachable.
        fixture.seed_owner(anchor(1)).await;
        fixture.grant().await;
        let findings = expect_ok(
            fixture
                .review()
                .findings(&principal(), &scope(), &fixture.document())
                .await,
            "the review face over the published document",
        );
        assert_eq!(findings.items.len(), 1, "the drifted anchor is the finding");
    }

    /// A publish that committed its receipt can still lose the metadata row — a crash between I2 and
    /// step 8, or a failed row write. The replay is what repairs it, without touching claim or head.
    #[tokio::test]
    async fn a_replay_restores_a_metadata_row_the_publish_committed() {
        let fixture = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&fixture.pool).await,
            "the empty tenant's activation",
        );
        let (request_id, request_digest) = request_identity();
        let body = bytes("spec.source", "alpha body");
        let targets = || vec![("spec.source", None, body.clone())];
        expect_ok(
            fixture
                .gate_write(&request_id, &request_digest, targets())
                .await,
            "the gate's create",
        );
        assert_eq!(
            fixture.rows_of("spec.source").await,
            1,
            "the publish seated the row"
        );

        // The row the publish committed is gone: what a crash between I2 and step 8 leaves behind.
        sqlx::query(
            "DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.source'",
        )
        .bind(&fixture.collection)
        .execute(&fixture.pool)
        .await
        .expect("the removed row");
        assert_eq!(fixture.rows_of("spec.source").await, 0);
        assert_eq!(
            fixture.claim_state("spec.source").await.as_deref(),
            Some("published")
        );
        assert_eq!(fixture.head("spec.source").await, Some(1));

        let replayed = expect_ok(
            fixture
                .gate_write(&request_id, &request_digest, targets())
                .await,
            "the replay of the committed request",
        );
        let Receipt::Committed(outcomes) = replayed else {
            panic!("the replay answers the committed receipt: {replayed:?}");
        };
        assert_eq!(outcomes.len(), 1, "one target, one published outcome");
        assert!(outcomes[0].published, "{:?}", outcomes[0]);
        assert_eq!(
            fixture.rows_of("spec.source").await,
            1,
            "the replay restored the row"
        );
        assert_eq!(
            fixture.claim_state("spec.source").await.as_deref(),
            Some("published"),
            "the repair left the claim to the gate"
        );
        assert_eq!(
            fixture.head("spec.source").await,
            Some(1),
            "the repair moved no head"
        );

        // Admission reads the restored row.
        let mut transaction = fixture
            .pool
            .begin()
            .await
            .expect("begin the admission read");
        let admitted = expect_ok(
            mindcore_sqlite::history_document_admitted_in(
                &mut transaction,
                std::slice::from_ref(&fixture.collection),
                &fixture.document(),
                OWNER,
            )
            .await,
            "the admission read",
        );
        transaction.rollback().await.expect("end the read");
        assert!(admitted, "review admission sees the document again");
    }

    /// The metadata entry's whole surface: a `published` claim admits the document's own `spec` row
    /// and the row leaves the claim and the head untouched; a non-document row under that same id is
    /// refused before the write; `absent` and `reserved` stay `DOCUMENT_NAMESPACE_RESERVED`; and
    /// `legacy_occupied` keeps the gate's own refusal.
    #[tokio::test]
    async fn a_published_claim_admits_the_documents_metadata_row_and_no_other_claim_does() {
        use mindcore_sqlite::entry::{reserve_claim_row, ClaimTarget, LEGACY_OCCUPIED};
        use mindcore_sqlite::DOCUMENT_NAMESPACE_RESERVED;

        // `published`: the gate's own publish wrote the row through this entry, so the entry's next
        // call meets its own write — the idempotency every later publish relies on.
        let published = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&published.pool).await,
            "the empty tenant's activation",
        );
        expect_ok(
            published
                .gate_publish(vec![(
                    "spec.source",
                    None,
                    bytes("spec.source", "alpha body"),
                )])
                .await,
            "the gate's create",
        );
        assert_eq!(
            published.rows_of("spec.source").await,
            1,
            "the publish wrote the metadata row"
        );
        let refused = expect_refused(
            published.try_seed_document("spec.source").await,
            "the same metadata row a second time",
        );
        assert_eq!(
            refused.code,
            SpokeRejectCode::KnowledgeEntryAlreadyExists,
            "{refused:?}"
        );
        assert_eq!(
            published.owner_row("spec.source").await.1,
            1,
            "the existing row is not rewritten"
        );
        assert_eq!(
            published.claim_state("spec.source").await.as_deref(),
            Some("published"),
            "the metadata row never changes the claim"
        );
        assert_eq!(
            published.head("spec.source").await,
            Some(1),
            "the metadata row never moves the head"
        );

        // A non-document row under the same published id is not a metadata row: the entry refuses it
        // before anything is written, and neither the row, the claim nor the head moves.
        let refused = expect_refused(
            crate::entry::review::write_document_metadata(
                &published.pool,
                &published.collection,
                published.metadata_entry("spec.source", "claim"),
            )
            .await,
            "a dynamic row under a published document's id",
        );
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(reason_of(&refused), "DOCUMENT_LABEL_INVALID");
        assert_eq!(
            published.rows_of("spec.source").await,
            1,
            "only the metadata row exists"
        );
        assert_eq!(
            published.claim_state("spec.source").await.as_deref(),
            Some("published")
        );
        assert_eq!(published.head("spec.source").await, Some(1));

        // `absent`: an activated tenant with no claim and no row refuses exactly as before.
        let absent = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&absent.pool).await,
            "the second tenant's activation",
        );
        let refused = expect_refused(
            absent.try_seed_document("spec.absent").await,
            "a metadata row with no claim behind it",
        );
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(reason_of(&refused), DOCUMENT_NAMESPACE_RESERVED);
        assert_eq!(absent.rows_of("spec.absent").await, 0, "no row was written");
        assert_eq!(absent.claim_state("spec.absent").await, None);

        // `reserved`: an attempt holds the id, and the row is still refused.
        let reserved = Fixture::open_tenant().await;
        expect_ok(
            crate::entry::activation::activate(&reserved.pool).await,
            "the third tenant's activation",
        );
        let mut tx = reserved.pool.begin().await.expect("begin the claim");
        expect_ok(
            reserve_claim_row(
                &mut tx,
                "p_reviewer",
                "req-reserved",
                &ClaimTarget {
                    collection: reserved.collection.as_str(),
                    entry_id: "spec.reserved",
                },
            )
            .await,
            "the reserved claim",
        );
        tx.commit().await.expect("commit the claim");
        let refused = expect_refused(
            reserved.try_seed_document("spec.reserved").await,
            "a metadata row under a reserved claim",
        );
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(reason_of(&refused), DOCUMENT_NAMESPACE_RESERVED);
        assert_eq!(
            reserved.rows_of("spec.reserved").await,
            0,
            "no row was written"
        );
        assert_eq!(
            reserved.claim_state("spec.reserved").await.as_deref(),
            Some("reserved"),
            "the claim the entry refused against is untouched"
        );

        // `legacy_occupied`: the seeded row keeps its id, and the gate refuses its head move.
        let legacy = Fixture::open_tenant().await;
        legacy.seed_document().await;
        expect_ok(
            crate::entry::activation::activate(&legacy.pool).await,
            "the legacy tenant's activation",
        );
        let refused = expect_refused(
            legacy
                .gate_publish(vec![(
                    "spec.source",
                    None,
                    bytes("spec.source", "alpha body"),
                )])
                .await,
            "the gate's write to a row-owned document",
        );
        assert_eq!(
            refused.code,
            SpokeRejectCode::KnowledgeEntryAlreadyExists,
            "{refused:?}"
        );
        assert_eq!(reason_of(&refused), LEGACY_OCCUPIED);
    }

    /// A gate publication of the reviewed document cannot land inside a re-anchor's transaction:
    /// the gate's admission waits for the guarded write's commit, so the target the re-anchor
    /// records is that document's head at commit, and the publication follows it. The batch also
    /// settles after its fence on the tenant's single connection, so the post-publish work the
    /// fence must not cover is exercised rather than assumed.
    #[tokio::test]
    async fn a_gate_publication_waits_for_the_reanchors_transaction_and_lands_after_its_commit() {
        let _guard = fault_guard().await;
        let fixture = Arc::new(Fixture::open().await);
        // The batch's second target, so the gate settles after its publish (a settlement takes the
        // fence again). The reviewed document is the batch's first target.
        expect_ok(
            fixture
                .gate_publish(vec![(
                    "spec.second",
                    None,
                    bytes("spec.second", "second body"),
                )])
                .await,
            "the sibling document",
        );
        let (key, target) = key_and_target(&fixture).await;
        let caller = principal();
        let request_scope = scope();
        let document = fixture.document();

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_after_finish(arrived, parked);
        let reanchor = {
            let review = fixture.review();
            let port = fixture.port();
            tokio::spawn(async move {
                review
                    .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                    .await
            })
        };
        let _ = reached.recv().await;
        assert_eq!(
            fixture.head("spec.source").await,
            Some(2),
            "the reviewed head while the guarded write is held"
        );

        let mut publish = {
            let fixture = Arc::clone(&fixture);
            tokio::spawn(async move {
                fixture
                    .gate_publish(vec![
                        (
                            "spec.source",
                            Some(2),
                            bytes("spec.source", "alpha body, published after the commit"),
                        ),
                        (
                            "spec.second",
                            Some(1),
                            bytes("spec.second", "second body, revised"),
                        ),
                    ])
                    .await
            })
        };
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut publish)
                .await
                .is_err(),
            "the gate waits for the guarded write's transaction"
        );
        assert_eq!(
            fixture.head("spec.source").await,
            Some(2),
            "the reviewed head did not move inside the transaction"
        );

        let _ = release.send(());
        let reanchored = expect_ok(
            reanchor.await.expect("the re-anchor's task"),
            "the re-anchor under a waiting publication",
        );
        assert_eq!(
            reanchored.revision, 2,
            "the target was the reviewed document's head at commit"
        );
        assert_eq!(
            fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
                ["document_anchor"]["version"],
            json!(2),
            "the anchor the re-anchor wrote names the commit-time head"
        );

        let published = tokio::time::timeout(std::time::Duration::from_secs(30), publish)
            .await
            .expect("the gate must not deadlock on its own fence")
            .expect("the publication's task");
        let Receipt::Committed(outcomes) = expect_ok(published, "the gate's batch") else {
            panic!("the batch committed every target");
        };
        let moved = outcomes
            .iter()
            .find(|outcome| outcome.entry_id == "spec.source")
            .expect("the reviewed document's own target");
        assert!(moved.published, "{moved:?}");
        assert_eq!(
            moved.version,
            Some(3),
            "the publication landed after the commit: {moved:?}"
        );
        assert_eq!(fixture.head("spec.source").await, Some(3));
        assert_eq!(fixture.head("spec.second").await, Some(2));
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// Two reviewers that both probe before the operation exists: the one that enters the guard first
    /// opens it, and the other — whose probe saw nothing — is refused by the recorded reviewer and
    /// records nothing.
    #[tokio::test]
    async fn two_reviewers_probing_before_the_operation_exists_leave_one_operation() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        fixture.grant_named("p_other").await;
        let review = fixture.review();
        let port = fixture.port();
        let document = fixture.document();

        let (arrived, mut reached) = unbounded_channel();
        let (release, parked) = unbounded_channel();
        faults::arm_before_guard(arrived, parked);
        let caller = principal();
        let request_scope = scope();
        let first = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let second = async {
            let _ = reached.recv().await;
            let answer = review
                .reanchor(
                    &port,
                    &principal_named("p_other"),
                    &scope_named("p_other"),
                    &document,
                    &key,
                    &target,
                )
                .await;
            let _ = release.send(());
            answer
        };
        let (first, second) = tokio::join!(first, second);
        let second = expect_ok(second, "the caller that entered the guard first");
        assert_eq!(second.revision, 2);
        let refused = expect_refused(first, "the caller whose probe saw no operation");
        assert_eq!(reason_of(&refused), REANCHOR_OWNED_ELSEWHERE, "{refused:?}");

        let reviewer: String = sqlx::query_scalar(
            "SELECT reviewer FROM finding_reanchor_operations WHERE owner_entry_id = 'ke_fact'",
        )
        .fetch_one(&fixture.pool)
        .await
        .expect("the operation's reviewer");
        assert_eq!(reviewer, "p_other", "one operation, owned by its opener");
        let deciders: Vec<String> =
            sqlx::query_scalar("SELECT reviewer FROM finding_review_decisions")
                .fetch_all(&fixture.pool)
                .await
                .expect("the decision reviewers");
        assert_eq!(
            deciders,
            vec!["p_other".to_owned()],
            "one decision, by its owner"
        );
        assert_eq!(fixture.owner_row("ke_fact").await.1, 2, "one write");
    }

    /// A recorded operation is bound to its target: the same reviewer naming another target refuses
    /// instead of rewriting the row.
    #[tokio::test]
    async fn a_different_target_on_a_recorded_operation_is_refused() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        let review = fixture.review();
        let port = fixture.port();
        let document = fixture.document();
        expect_ok(
            review
                .reanchor(&port, &principal(), &scope(), &document, &key, &target)
                .await,
            "the recorded re-anchor",
        );
        let owner = fixture.owner_row("ke_fact").await;

        let refused = expect_refused(
            review
                .reanchor(
                    &port,
                    &principal(),
                    &scope(),
                    &document,
                    &key,
                    &AnchorTarget {
                        version: 2,
                        section: Some("beta".to_owned()),
                    },
                )
                .await,
            "a second target on a recorded operation",
        );
        assert_eq!(reason_of(&refused), REANCHOR_RECORDED, "{refused:?}");
        assert_eq!(fixture.owner_row("ke_fact").await, owner);
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// A crashed operation whose document advanced cannot be completed: it refuses and keeps the
    /// record, because the write it may have made is the only evidence of it.
    #[tokio::test]
    async fn a_crashed_operation_whose_head_advanced_refuses_with_the_operation_intact() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        fixture.insert_writing_operation(&key, &target).await;
        fixture
            .publish_unfenced(&bytes("spec.source", "alpha body, revised again"))
            .await;

        let refused = expect_refused(
            fixture
                .review()
                .reanchor(
                    &fixture.port(),
                    &principal(),
                    &scope(),
                    &fixture.document(),
                    &key,
                    &target,
                )
                .await,
            "a crashed operation whose head advanced",
        );
        assert_eq!(reason_of(&refused), TARGET_NOT_HEAD, "{refused:?}");
        assert_eq!(
            fixture.operation().await.map(|row| row.0),
            Some("writing".to_owned()),
            "the operation is kept until its write is proven finished or restored"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);
    }
}
