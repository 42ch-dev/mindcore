use super::*;

impl MindReviewDecisions {
    /// Selection, the scope's shape, the caller's own live grant, the Mind's read set and the
    /// named document's disclosure — on one transaction, then the tenant's store.
    pub(super) async fn admit(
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
        if db.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return crate::spoke::reject::read_only_secondary();
        }
        let store = match repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match db.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let admitted = async {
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
            let writable = match mindcore_sqlite::minds::registered_collection(
                &mut **tx,
                scope.scope_id.as_str(),
            )
            .await
            {
                SpokeResult::Ok(writable) => writable,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            SpokeResult::Ok((collections, writable))
        }
        .await;
        let (collections, writable) = match admitted {
            SpokeResult::Ok(admitted) => {
                if tx.commit().await.is_err() {
                    return storage_unavailable();
                }
                admitted
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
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
pub(super) async fn admitted_on(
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
        crate::spoke::principal_id(principal),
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
        crate::spoke::principal_id(principal),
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

/// Whether this caller may see the row that owns one finding: the same disclosure predicate the
/// re-anchor applies before it writes. An owner row that is gone is not visible.
pub(super) async fn owner_visible(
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
pub(super) async fn owner_visible_in(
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
pub(super) async fn orphan_visible(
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
pub(super) fn visible_to(entry: &KnowledgeEntry, scope: &Scope) -> SpokeResult<()> {
    match filter_knowledge_entries_by_scope(std::slice::from_ref(entry), scope) {
        SpokeResult::Ok(visible) if !visible.is_empty() => SpokeResult::Ok(()),
        SpokeResult::Ok(_) => not_found("the finding's owner is not visible to this caller"),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The boundary write runs as the scope's bound caller, so a review whose scope names another
/// principal would attribute the owner's write to that principal.
pub(super) fn attributed_to_reviewer(principal: &Principal, scope: &Scope) -> SpokeResult<()> {
    let caller = crate::spoke::principal_id(principal);
    let tenant = principal_tenant(principal);
    if bound_caller(scope) == Some(caller) && bound_tenant(scope) == tenant {
        return SpokeResult::Ok(());
    }
    invalid(
        CALLER_MISMATCH,
        "the scope is bound to another principal or tenant than the reviewer",
    )
}
