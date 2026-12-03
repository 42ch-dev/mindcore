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
use mindcore_base::ids::{mint, SpaceId};
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore};
use mindcore_sqlite::derived_views::{
    begin_reanchor, claim_reanchor, clear_reanchor, finish_reanchor, read_reanchor,
    read_review_items, release_reanchor, write_decision, Decision, DecisionStatus, FindingKey,
    ReanchorOperation, ReanchorState, ReviewItem,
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

/// `details.reason` of a re-anchor another call is writing right now: the caller stands back.
pub const REANCHOR_IN_FLIGHT: &str = "REANCHOR_IN_FLIGHT";

/// `details.reason` of a call whose claim was taken over while it waited: it must not write into its
/// successor's operation.
pub const REANCHOR_TAKEN_OVER: &str = "REANCHOR_TAKEN_OVER";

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
        let reviewer = crate::principal_id(principal).to_owned();
        let operation = match read_reanchor(&admitted.db.pool, key).await {
            SpokeResult::Ok(operation) => operation,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let generation = match operation {
            Some(operation) => {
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
                if operation.state == ReanchorState::Written {
                    let entry = match read_owner(&admitted.db.pool, &owner).await {
                        SpokeResult::Ok(entry) => entry,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    let Some(stored) = stored_anchor(&entry, document) else {
                        return not_found(
                            "the finding's owner no longer carries this document's anchor",
                        );
                    };
                    if stored.version != target.version || stored.section != target.section {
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
                    // The replay answers the operation's own receipt: it re-states the decision with
                    // the operation's timestamp, so a repeated call neither re-stamps nor writes.
                    return match write_decision(&admitted.db.pool, &decision).await {
                        SpokeResult::Ok(()) => SpokeResult::Ok(Reanchored {
                            owner,
                            revision: operation.revision.unwrap_or(0),
                            decision,
                        }),
                        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                    };
                }
                operation.generation
            }
            None => {
                // First attempt: the finding must still be evidence of the document (a forged key can
                // never open an operation) and the anchor must not already name the target (no
                // operation proves that write).
                if !admitted.collections.contains(&key.collection) {
                    return not_found(
                        "no finding of this document carries the key the re-anchor names",
                    );
                }
                if let SpokeResult::Reject(reject) =
                    require_finding(&admitted.db.pool, document, key).await
                {
                    return SpokeResult::Reject(reject);
                }
                let entry = match read_owner(&admitted.db.pool, &owner).await {
                    SpokeResult::Ok(entry) => entry,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                let Some(stored) = stored_anchor(&entry, document) else {
                    return not_found(
                        "the finding's owner no longer carries this document's anchor",
                    );
                };
                if stored.version == target.version && stored.section == target.section {
                    return invalid(
                        ALREADY_AT_TARGET,
                        "the owner already names the target and no re-anchor recorded that write",
                    );
                }
                let generation = mint("rgn");
                let opened = ReanchorOperation {
                    key: key.clone(),
                    reviewer: reviewer.clone(),
                    owner_collection: owner.collection.clone(),
                    owner_entry_id: owner.entry_id.clone(),
                    target_version: target.version,
                    target_section: target.stored_section(),
                    generation: generation.clone(),
                    state: ReanchorState::Pending,
                    attempted_at: None,
                    claim_token: None,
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
                generation
            }
        };

        // The write is claimed before anything is finished or written: only the holder of the live
        // claim may do either, and the claim is the fence a delayed holder is refused by.
        let cutoff = reanchor_cutoff();
        let token = match claim_reanchor(&admitted.db.pool, key, &reviewer, &cutoff).await {
            SpokeResult::Ok(Some(token)) => token,
            SpokeResult::Ok(None) => {
                return invalid(
                    REANCHOR_IN_FLIGHT,
                    "another call is writing this re-anchor; retry once it settles",
                )
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The owner is read again after the claim: another writer may have moved the anchor while this
        // call waited, and that move is exactly what decides whether this operation's write landed.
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
        // The operation's own write, proven by its marker: the anchor names the target *and* carries
        // this operation's generation. An anchor that names the target without it was moved by some
        // other path and proves nothing.
        let proven = stored.version == target.version
            && stored.section == target.section
            && stored.generation.as_deref() == Some(generation.as_str());
        if proven {
            // A write exists, so it must be finished only against the head it was written at.
            if let SpokeResult::Reject(reject) =
                require_head(&admitted.store, document, target, HEAD_MOVED).await
            {
                return SpokeResult::Reject(reject);
            }
            return finish(
                &admitted.db.pool,
                key,
                &token,
                &reviewer,
                revision,
                owner,
                decided_at(),
            )
            .await;
        }
        self.write_and_finish(
            port,
            scope,
            &admitted,
            document,
            key,
            target,
            &reviewer,
            &token,
            &generation,
            entry,
            revision,
        )
        .await
    }

    /// Writes the owner under the claim, verifies the head, and finishes.
    ///
    /// The claim is re-validated immediately before the write, because a lease can expire while this
    /// call waits: a caller whose claim was taken over must not write into its successor's operation.
    /// The head is checked before the write and read again after it — the two stores cannot share a
    /// transaction — and a publication that landed between them is compensated. The operation is only
    /// ever removed by the holder that compensated it, and only a landed compensation removes it; a
    /// failed compensation and a boundary refusal keep the record, which is the only evidence of a
    /// write that may have landed.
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
        token: &str,
        generation: &str,
        mut entry: KnowledgeEntry,
        revision: u64,
    ) -> SpokeResult<Reanchored> {
        if let SpokeResult::Reject(reject) =
            require_head(&admitted.store, document, target, TARGET_NOT_HEAD).await
        {
            return SpokeResult::Reject(reject);
        }
        #[cfg(test)]
        faults::park().await;
        match read_reanchor(&admitted.db.pool, key).await {
            SpokeResult::Ok(Some(operation)) if operation.claim_token.as_deref() == Some(token) => {
            }
            SpokeResult::Ok(_) => {
                return invalid(
                    REANCHOR_TAKEN_OVER,
                    "this re-anchor's claim was taken over; retry to continue it afresh",
                )
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        let previous = entry.clone();
        if let SpokeResult::Reject(reject) = set_anchor(&mut entry, document, target, generation) {
            return SpokeResult::Reject(reject);
        }
        let written = match port
            .put_scoped_knowledge_entry(scope, entry, Some(revision))
            .await
        {
            SpokeResult::Ok(written) => written.revision.unwrap_or(revision + 1),
            SpokeResult::Reject(reject) => {
                // Nothing landed, so the claim is released and the operation stays for a retry.
                let _ = release_reanchor(&admitted.db.pool, key, token).await;
                return SpokeResult::Reject(reject);
            }
        };
        #[cfg(test)]
        faults::park_post_write().await;
        if let SpokeResult::Reject(reject) =
            require_head(&admitted.store, document, target, HEAD_MOVED).await
        {
            // The document advanced under the write. A compensation restores a payload, so it is only
            // the claim holder's to make: a holder whose claim was taken over leaves the successor's
            // write alone and refuses.
            if let SpokeResult::Reject(reject) = self.holds_claim(admitted, key, token).await {
                return SpokeResult::Reject(reject);
            }
            #[cfg(test)]
            let expected = if faults::restore_stale() {
                revision
            } else {
                written
            };
            #[cfg(not(test))]
            let expected = written;
            let restored = port
                .put_scoped_knowledge_entry(scope, previous, Some(expected))
                .await;
            match restored {
                SpokeResult::Ok(_) => {
                    let _ = clear_reanchor(&admitted.db.pool, key, token).await;
                    return SpokeResult::Reject(reject);
                }
                SpokeResult::Reject(_) => {}
            }
            return invalid(
                HEAD_MOVED,
                "the document advanced under the write and the owner could not be put back; \
                 the operation is kept for a retry",
            );
        }
        #[cfg(test)]
        faults::park_finish().await;
        finish(
            &admitted.db.pool,
            key,
            token,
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

    /// Requires `token` to be the operation's live claim right now.
    ///
    /// Read immediately before a boundary write and again before a compensating write: a lease can
    /// expire while a call waits, and a caller that lost its claim must not write — or restore — into
    /// its successor's operation.
    async fn holds_claim(
        &self,
        admitted: &Admitted,
        key: &FindingKey,
        token: &str,
    ) -> SpokeResult<()> {
        match read_reanchor(&admitted.db.pool, key).await {
            SpokeResult::Ok(Some(operation)) if operation.claim_token.as_deref() == Some(token) => {
                SpokeResult::Ok(())
            }
            SpokeResult::Ok(_) => invalid(
                REANCHOR_TAKEN_OVER,
                "this re-anchor's claim was taken over; retry to continue it afresh",
            ),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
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
    claim_token: &str,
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
    match finish_reanchor(pool, key, claim_token, revision, &decision).await {
        SpokeResult::Ok(true) => SpokeResult::Ok(Reanchored {
            owner,
            revision,
            decision,
        }),
        // The claim was taken over (or the operation already finished) between the write and the
        // record: the successor owns the receipt now, and this call writes nothing.
        SpokeResult::Ok(false) => invalid(
            REANCHOR_TAKEN_OVER,
            "this re-anchor's claim was taken over; the operation belongs to another call",
        ),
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
    static PARK_FINISH: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
        Mutex::new(None);
    static PARK_POST_WRITE: Mutex<Option<(UnboundedSender<()>, UnboundedReceiver<()>)>> =
        Mutex::new(None);
    static RESTORE_STALE: Mutex<bool> = Mutex::new(false);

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

    /// Arm the next re-anchor's finish (after its write, before its record), once.
    pub(crate) fn arm_finish(arrived: UnboundedSender<()>, release: UnboundedReceiver<()>) {
        *PARK_FINISH.lock().expect("the re-anchor finish park") = Some((arrived, release));
    }

    /// Park the calling finish when armed, once.
    pub(crate) async fn park_finish() {
        let taken = PARK_FINISH
            .lock()
            .expect("the re-anchor finish park")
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

    /// Make the next compensating write name the pre-write revision, so its CAS genuinely refuses:
    /// the owner moved under the compensation.
    pub(crate) fn arm_restore_stale() {
        *RESTORE_STALE.lock().expect("the restore fault") = true;
    }

    /// Whether the compensating write must fail its fence, consuming the arm.
    pub(crate) fn restore_stale() -> bool {
        let mut armed = RESTORE_STALE.lock().expect("the restore fault");
        let was = *armed;
        *armed = false;
        was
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

        /// Ages the live claim so a retry may take it over, as sixty seconds of staleness would.
        async fn age_claim(&self) {
            sqlx::query(
                "UPDATE finding_reanchor_operations SET attempted_at = '2000-01-01T00:00:00.000000000Z' \
                 WHERE owner_entry_id = 'ke_fact'",
            )
            .execute(&self.pool)
            .await
            .expect("the aged claim");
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

    /// A publication that lands between the head check and the boundary write must not leave the
    /// anchor citing a version that is no longer the head: the write is compensated, the operation is
    /// cleared by the claim that compensated it, and the call refuses.
    #[tokio::test]
    async fn a_publication_inside_the_write_window_compensates_the_reanchor() {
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
            fixture.publish(&bytes("alpha body, revised again")).await;
            let _ = release.send(());
        };
        let (answer, ()) = tokio::join!(reanchor, publish);
        let refused = expect_refused(answer, "a re-anchor under a moved head");
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(reason_of(&refused), HEAD_MOVED);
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
            "a landed compensation clears the operation"
        );
    }

    /// A crash after the boundary put and before the record leaves the operation claimed and the
    /// anchor carrying the operation's own generation: once the claim is old enough to take over, the
    /// retry proves that write and finishes it, with no second put.
    #[tokio::test]
    async fn a_crash_after_the_put_finishes_without_a_second_write() {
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
        faults::arm_finish(arrived, parked);
        let crash = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            review.reanchor(&port, &caller, &request_scope, &document, &key, &target),
        )
        .await;
        assert!(crash.is_err(), "the call was dropped before its record");
        let _ = reached.try_recv();
        let (state, revision, token) = fixture.operation().await.expect("the operation");
        assert_eq!(state, "writing", "the claim survives the crash");
        assert!(revision.is_none());
        assert!(token.is_some());
        let (payload, owner_revision) = fixture.owner_row("ke_fact").await;
        assert_eq!(owner_revision, 2, "the put landed");
        assert_eq!(
            payload["source_anchor"]["extensions"]["mindcore"]["document_anchor"]["version"],
            json!(2)
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);

        fixture.age_claim().await;
        let reanchored = expect_ok(
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the retry after the crash",
        );
        assert_eq!(reanchored.revision, 2, "the retry writes nothing new");
        assert_eq!(fixture.owner_row("ke_fact").await.1, 2);
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None)),
            "the record now names the write it proved"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// Two retries of one operation: the second stands back while the first holds the claim, and only
    /// one boundary put happens.
    #[tokio::test]
    async fn two_concurrent_retries_enter_the_write_branch_once() {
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
        let first = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let second = async {
            let _ = reached.recv().await;
            let answer = review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await;
            let _ = release.send(());
            answer
        };
        let (first, second) = tokio::join!(first, second);
        let first = expect_ok(first, "the call that holds the claim");
        assert_eq!(first.revision, 2);
        let refused = expect_refused(second, "the concurrent retry");
        assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
        assert_eq!(reason_of(&refused), REANCHOR_IN_FLIGHT);
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            2,
            "one boundary put, not two"
        );
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None))
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// A live claim is never finished by another call, even when the owner already names the target:
    /// only the holder finishes.
    #[tokio::test]
    async fn a_live_claim_cannot_be_finished_even_at_the_target() {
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
        faults::arm_finish(arrived, parked);
        let holder = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let elsewhere = async {
            let _ = reached.recv().await;
            let answer = review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await;
            let _ = release.send(());
            answer
        };
        let (holder, elsewhere) = tokio::join!(holder, elsewhere);
        let refused = expect_refused(elsewhere, "a second call beside a live claim");
        assert_eq!(reason_of(&refused), REANCHOR_IN_FLIGHT);
        let holder = expect_ok(holder, "the claim holder");
        assert_eq!(holder.revision, 2);
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None))
        );
    }

    /// A failed compensation is not turned into success by a retry: once the head has advanced, the
    /// retry refuses with the operation intact and never records `reanchored` for the stale target.
    #[tokio::test]
    async fn a_failed_compensation_is_not_finished_once_the_head_advances() {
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
        faults::arm_restore_stale();
        let reanchor = review.reanchor(&port, &caller, &request_scope, &document, &key, &target);
        let publish = async {
            let _ = reached.recv().await;
            fixture.publish(&bytes("alpha body, revised again")).await;
            let _ = release.send(());
        };
        let (answer, ()) = tokio::join!(reanchor, publish);
        let refused = expect_refused(answer, "a re-anchor whose compensation fails");
        assert_eq!(reason_of(&refused), HEAD_MOVED, "{refused:?}");
        let (state, revision, token) = fixture.operation().await.expect("the operation");
        assert_eq!(state, "writing", "a failed compensation keeps the record");
        assert!(revision.is_none());
        assert!(token.is_some());
        assert_eq!(
            fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
                ["document_anchor"]["version"],
            json!(2),
            "the write stands; only a landed compensation puts it back"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 0);

        let owner = fixture.owner_row("ke_fact").await;
        fixture.age_claim().await;
        let refused = expect_refused(
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the retry over a compensated operation after the head advanced",
        );
        assert_eq!(reason_of(&refused), HEAD_MOVED, "{refused:?}");
        assert_eq!(
            fixture.operation().await.map(|row| row.0),
            Some("writing".to_owned()),
            "the operation is not finished for a stale target"
        );
        assert_eq!(fixture.owner_row("ke_fact").await, owner);
        assert_eq!(
            fixture.count("finding_review_decisions").await,
            0,
            "no decision is recorded for a stale target"
        );
    }

    /// An anchor another writer moved to the target carries no generation of this operation, so a
    /// retry never finishes on it: the call writes its own anchor before it records anything.
    #[tokio::test]
    async fn a_retry_never_finishes_on_another_writers_anchor() {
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
        faults::arm(arrived, parked);
        let crash = tokio::time::timeout(
            std::time::Duration::from_millis(50),
            review.reanchor(&port, &caller, &request_scope, &document, &key, &target),
        )
        .await;
        assert!(crash.is_err(), "the call was dropped before its write");
        let _ = reached.try_recv();

        // Another writer lands the very target, without this operation's generation.
        fixture.move_anchor_by_another_writer(anchor(2)).await;
        let (_, before) = fixture.owner_row("ke_fact").await;
        assert_eq!(fixture.count("finding_review_decisions").await, 0);

        fixture.age_claim().await;
        let reanchored = expect_ok(
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await,
            "the retry over another writer's anchor",
        );
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            before + 1,
            "the retry writes its own anchor instead of claiming the foreign one"
        );
        assert_eq!(reanchored.revision, before as u64 + 1);
        let generation = fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
            ["document_anchor"]["generation"]
            .as_str()
            .expect("the anchor carries a generation")
            .to_owned();
        let recorded: String = sqlx::query_scalar(
            "SELECT generation FROM finding_reanchor_operations WHERE owner_entry_id = 'ke_fact'",
        )
        .fetch_one(&fixture.pool)
        .await
        .expect("the operation's generation");
        assert_eq!(
            generation, recorded,
            "the anchor now carries the operation's own generation"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// A caller whose claim was taken over cannot touch the successor's operation: it refuses before
    /// it writes, and the successor's record stands.
    #[tokio::test]
    async fn a_delayed_holder_cannot_touch_the_successors_operation() {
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
        let delayed = async {
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await
        };
        let take_over = async {
            let _ = reached.recv().await;
            fixture.age_claim().await;
            let successor = review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await;
            let _ = release.send(());
            successor
        };
        let (delayed, successor) = tokio::join!(delayed, take_over);
        let successor = expect_ok(successor, "the call that took the claim over");
        assert_eq!(successor.revision, 2);
        let refused = expect_refused(delayed, "the delayed holder");
        assert_eq!(reason_of(&refused), REANCHOR_TAKEN_OVER, "{refused:?}");
        assert_eq!(
            fixture.owner_row("ke_fact").await.1,
            2,
            "the delayed holder never wrote"
        );
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None)),
            "the successor's record stands"
        );
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
    }

    /// A former holder never compensates the successor's write: A's put lands, A stalls past its
    /// lease, B takes the claim over and finishes, the document advances, and A — resuming at its
    /// post-write check — refuses instead of restoring the anchor B recorded.
    #[tokio::test]
    async fn a_former_holder_never_compensates_the_successors_write() {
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
        let delayed = async {
            review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await
        };
        let take_over = async {
            let _ = reached.recv().await;
            fixture.age_claim().await;
            let successor = review
                .reanchor(&port, &caller, &request_scope, &document, &key, &target)
                .await;
            fixture.publish(&bytes("alpha body, revised again")).await;
            let _ = release.send(());
            successor
        };
        let (delayed, successor) = tokio::join!(delayed, take_over);
        let successor = expect_ok(successor, "the successor finishing the proved write");
        assert_eq!(successor.revision, 2);

        let refused = expect_refused(delayed, "the former holder resuming");
        assert_eq!(reason_of(&refused), REANCHOR_TAKEN_OVER, "{refused:?}");
        let anchor = fixture.owner_payload().await["source_anchor"]["extensions"]["mindcore"]
            ["document_anchor"]
            .clone();
        assert_eq!(
            anchor["version"],
            json!(2),
            "the former holder restored nothing: {anchor}"
        );
        assert_eq!(fixture.owner_row("ke_fact").await.1, 2);
        assert_eq!(fixture.count("finding_review_decisions").await, 1);
        assert_eq!(
            fixture.operation().await,
            Some(("written".to_owned(), Some(2), None))
        );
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

    /// A crashed operation whose document advanced cannot be completed: it refuses and keeps the
    /// record, because the write it may have made is the only evidence of it.
    #[tokio::test]
    async fn a_crashed_operation_whose_head_advanced_refuses_with_the_operation_intact() {
        let _guard = fault_guard().await;
        let fixture = Fixture::open().await;
        let (key, target) = key_and_target(&fixture).await;
        fixture.insert_writing_operation(&key, &target).await;
        fixture.publish(&bytes("alpha body, revised again")).await;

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
