//! The drift review flow: the explicit decisions a human leaves on a finding, and the one repair
//! that writes a document (`knowledge-derived-views.md` §4, drift review OD-6).
//!
//! **Evidence and a decision stay apart.** A review read rebuilds the finding evidence and joins
//! the decisions on the seven-member key; a decision is authoritative SQLite state that no rebuild
//! drops, reopens or loses. Nothing here is automatic: the projection, the refresh and the rebuild
//! never call this module, so no finding is ever dismissed, accepted or re-anchored without a human
//! asking for it.
//!
//! **A re-anchor is a decision plus an ordinary write.** The reviewer states the anchor the owner
//! should carry — the document's current version and section — and this face writes the owner
//! through the boundary that already owns it (`ScopedKnowledgePort::put_scoped_knowledge_entry`,
//! CAS-fenced on the revision the reviewer read), then records the `reanchored` decision on the
//! finding's own key. No fifth writer exists: a re-anchor is one Fact write plus one decision row,
//! and the write's own answer (the row and the revision it settled at) is its receipt.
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
    read_review_items, write_decision, Decision, DecisionStatus, FindingKey, ReviewItem,
};
use mindcore_sqlite::{
    bound_caller, bound_tenant, principal_tenant, read_entry, TenantAuthorities, TenantDb,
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

/// What one re-anchor did: the ordinary boundary write's answer and the decision it recorded.
#[derive(Debug)]
pub struct Reanchored {
    /// The owner row the boundary wrote.
    pub owner: DocumentRef,
    /// The revision that row settled at — the stored one when the anchor already named the target,
    /// which is what makes a replay of one re-anchor write nothing new.
    pub revision: u64,
    /// The authoritative decision, on the finding's own key.
    pub decision: Decision,
}

/// The served review face: the caller's own grant, then the tenant's review state.
///
/// The wrapped authority and document-store caches are the same pair the history face reads, so a
/// review is judged once against one root (`MindHistoryReads`' construction rule).
pub struct MindReviewDecisions {
    authorities: Arc<TenantAuthorities>,
    repos: Option<Arc<TenantRepos>>,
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
    /// anchors and compiles the source from its own history; it writes only derived rows.
    pub async fn findings(
        &self,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
    ) -> SpokeResult<Findings> {
        let (pool, store) = match self.admit(principal, scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let records = match retained(store.as_ref()) {
            SpokeResult::Ok(records) => records,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let rebuilt = match rebuild(&pool.pool, store.as_ref(), document, &records).await {
            SpokeResult::Ok(rebuilt) => rebuilt,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(Findings {
            items: rebuilt.items,
            orphaned: rebuilt.orphaned,
            unclassifiable: rebuilt.unclassifiable,
        })
    }

    /// Records one explicit decision on one finding, attributed to the admitted caller.
    ///
    /// The reviewer is the principal the request names — never a caller-supplied string — and the
    /// timestamp is this call's. The finding must still be evidence of `document`: a decision about
    /// a key no row carries is refused, and an existing decision on the same key is replaced.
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
        let (pool, _) = match self
            .admit(principal, scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
            .await
        {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = require_finding(&pool.pool, document, key).await {
            return SpokeResult::Reject(reject);
        }
        let decision = Decision {
            key: key.clone(),
            status,
            reviewer: crate::principal_id(principal).to_owned(),
            decided_at: decided_at(),
            note: note.map(str::to_owned),
        };
        match write_decision(&pool.pool, &decision).await {
            SpokeResult::Ok(()) => SpokeResult::Ok(decision),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Re-anchors one finding's owner to the document's current text, explicitly.
    ///
    /// Three facts decide the call. The finding must be evidence of `document`; the target must name
    /// the document's current head (a review answers the text that moved, not a pinned version it
    /// already read); and the owner must be a row whose anchor an ordinary boundary rewrites — a
    /// Fact or an adopted copy. The boundary write is
    /// [`ScopedKnowledgePort::put_scoped_knowledge_entry`] under the scope's bound caller, fenced on
    /// the revision this call read, so the write is attributed and cannot overwrite a concurrent
    /// edit. Only after it publishes is the `reanchored` decision recorded, on the finding's own
    /// key: a replayed call whose anchor already names the target writes nothing and returns the
    /// stored revision.
    pub async fn reanchor(
        &self,
        port: &MindKnowledgePort,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
        key: &FindingKey,
        target: &AnchorTarget,
    ) -> SpokeResult<Reanchored> {
        let (pool, store) = match self
            .admit(principal, scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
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
        match head_of(store.as_ref(), document).await {
            SpokeResult::Ok(Some(head)) if head.version == target.version => {}
            SpokeResult::Ok(Some(head)) => {
                return invalid(
                    TARGET_NOT_HEAD,
                    &format!(
                        "the document's head is version {}; a re-anchor names the current text",
                        head.version
                    ),
                )
            }
            SpokeResult::Ok(None) => {
                return not_found("the document the finding is about has no live version")
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }

        let mut tx = match pool.pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let mut entry = match read_entry(&mut tx, &owner.collection, &owner.entry_id).await {
            SpokeResult::Ok(entry) => entry,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if tx.commit().await.is_err() {
            return storage_unavailable();
        }
        let Some(revision) = entry.revision else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the owner row carries no revision",
                None,
            );
        };

        // The owner's anchor as it stands: `None` means the row no longer carries this document's
        // anchor, so the review's subject moved under it and there is nothing to re-anchor.
        let Some(stored) = stored_anchor(&entry, document) else {
            return not_found("the finding's owner no longer carries this document's anchor");
        };
        // A replay of one re-anchor: the owner already names the target, so the ordinary write is
        // skipped, the same receipt is answered, and the decision is recorded even though the write
        // has already consumed the evidence row this key named — that is what lets a call that
        // published and then failed to record complete on its retry.
        let revision = if stored == (target.version, target.section.clone()) {
            revision
        } else {
            if let SpokeResult::Reject(reject) = require_finding(&pool.pool, document, key).await {
                return SpokeResult::Reject(reject);
            }
            if let SpokeResult::Reject(reject) = set_anchor(&mut entry, document, target) {
                return SpokeResult::Reject(reject);
            }
            match port
                .put_scoped_knowledge_entry(scope, entry, Some(revision))
                .await
            {
                SpokeResult::Ok(stored) => stored.revision.unwrap_or(revision + 1),
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            }
        };
        let decision = Decision {
            key: key.clone(),
            status: DecisionStatus::Reanchored,
            reviewer: crate::principal_id(principal).to_owned(),
            decided_at: decided_at(),
            note: None,
        };
        match write_decision(&pool.pool, &decision).await {
            SpokeResult::Ok(()) => SpokeResult::Ok(Reanchored {
                owner,
                revision,
                decision,
            }),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Selection, then the caller's own live grant covering every named capability.
    async fn admit(
        &self,
        principal: &Principal,
        scope: &Scope,
        capabilities: &[&str],
    ) -> SpokeResult<(Arc<TenantDb>, Arc<GitDocumentStore>)> {
        if let SpokeResult::Reject(reject) = mindcore_sqlite::validate_admission_scope(scope) {
            return SpokeResult::Reject(reject);
        }
        let Some(tenant) = principal_tenant(principal) else {
            return refuse();
        };
        let Some(repos) = self.repos.as_ref() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the review face holds no document store for this authority root",
                None,
            );
        };
        let selected = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(selected) => selected,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let store = match repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let space = SpaceId::new(scope.scope_id.as_str());
        let mut tx = match selected.pool.begin().await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        match authorize_knowledge(
            &mut tx,
            crate::principal_id(principal),
            &space,
            capabilities,
        )
        .await
        {
            SpokeResult::Ok(()) => match tx.commit().await {
                Ok(()) => SpokeResult::Ok((selected, store)),
                Err(_) => storage_unavailable(),
            },
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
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
