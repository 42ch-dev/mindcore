use super::admission::{admitted_on, visible_to};
use super::*;

impl MindReviewDecisions {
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
        let reviewer = crate::spoke::principal_id(principal).to_owned();
        #[cfg(test)]
        let park_root = admitted.db.repo_path.display().to_string();

        #[cfg(test)]
        faults::park(faults::AFTER_ADMISSION, &park_root).await;

        // The probe: one immediate transaction answers the calls that write no owner row — a replay of
        // a written operation, and the finish of this operation's proven write — and rolls back for the
        // one that must put. The put itself runs in the boundary's transaction (`ScopedKnowledgeTx`),
        // whose guard re-reads and re-validates the operation before it writes.
        let mut lease = match admitted.db.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut probe = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(probe) => probe,
            Err(_) => return storage_unavailable(),
        };
        /// What the probe answered before the boundary's write.
        enum ProbeAnswer {
            /// A replay answers the operation's own receipt and writes nothing.
            Replayed(Reanchored),
            /// The operation's own write landed: the probe finishes its record and commits.
            Finished(Reanchored),
            /// Nothing was written yet; the boundary's put answers it.
            Put { owner: DocumentRef, revision: u64 },
        }
        let mut pending_entry = None;
        let answer = async {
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
                        return SpokeResult::Ok(ProbeAnswer::Replayed(Reanchored {
                            owner,
                            revision: settled,
                            decision,
                        }));
                    }
                    if proven(&stored, target, &operation.generation) {
                        // The operation's own write landed and only its record is missing. A write exists,
                        // so it finishes only against the head it was written at.
                        if let SpokeResult::Reject(reject) =
                            require_head(&admitted.store, document, target, HEAD_MOVED).await
                        {
                            return SpokeResult::Reject(reject);
                        }
                        let decision = Decision {
                            key: key.clone(),
                            status: DecisionStatus::Reanchored,
                            reviewer: reviewer.clone(),
                            decided_at: decided_at(),
                            note: None,
                        };
                        match finish_reanchor(&mut probe, key, revision, &decision).await {
                            SpokeResult::Ok(true) => {}
                            SpokeResult::Ok(false) => {
                                return spoke_reject(
                                    SpokeRejectCode::InternalError,
                                    "the operation moved inside its own transaction",
                                    None,
                                )
                            }
                            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                        }
                        return SpokeResult::Ok(ProbeAnswer::Finished(Reanchored {
                            owner,
                            revision,
                            decision,
                        }));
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
            pending_entry = Some(entry);
            SpokeResult::Ok(ProbeAnswer::Put { owner, revision })
        }
        .await;
        let answer = match answer {
            SpokeResult::Ok(answer) => answer,
            SpokeResult::Reject(reject) => {
                let _ = probe.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        let (owner, revision) = match answer {
            ProbeAnswer::Replayed(reanchored) => {
                let _ = probe.rollback().await;
                return SpokeResult::Ok(reanchored);
            }
            ProbeAnswer::Finished(reanchored) => {
                if probe.commit().await.is_err() {
                    return storage_unavailable();
                }
                return SpokeResult::Ok(reanchored);
            }
            ProbeAnswer::Put { owner, revision } => {
                let _ = probe.rollback().await;
                (owner, revision)
            }
        };
        let Some(entry) = pending_entry else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the probe answered a put with no entry",
                None,
            );
        };
        // The put below runs in the boundary's own transaction, which acquires this same tenant
        // connection: the probe's lease must be back in the handle before the boundary asks for it.
        drop(lease);

        #[cfg(test)]
        faults::park(faults::BEFORE_GUARD, &park_root).await;
        let mut guard = ReanchorGuard {
            store: &admitted.store,
            #[cfg(test)]
            park_root,
            scope,
            document,
            key,
            target,
            reviewer,
            owner: owner.clone(),
            expected_revision: revision,
            generation: None,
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
}

/// One re-anchor's own work inside the boundary's transaction: re-validate the operation (opening it
/// when there is none), stamp the owner's anchor with the operation's generation, and mark it written
/// with its decision before the boundary commits.
struct ReanchorGuard<'a> {
    store: &'a GitDocumentStore,
    /// The tenant's root, so this guard's parks are its own test's and no other's.
    #[cfg(test)]
    park_root: String,
    scope: &'a Scope,
    document: &'a DocumentRef,
    key: &'a FindingKey,
    target: &'a AnchorTarget,
    reviewer: String,
    owner: DocumentRef,
    /// The revision the probe read: the put fences against it and a row that moved refuses here.
    expected_revision: u64,
    generation: Option<String>,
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
        if let SpokeResult::Reject(reject) =
            set_anchor(entry, self.document, self.target, &generation)
        {
            return SpokeResult::Reject(reject);
        }
        self.generation = Some(generation);
        #[cfg(test)]
        faults::park(faults::WRITE, &self.park_root).await;
        SpokeResult::Ok(())
    }

    async fn after(
        &mut self,
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        stored: &KnowledgeEntry,
    ) -> SpokeResult<()> {
        #[cfg(test)]
        faults::park(faults::POST_WRITE, &self.park_root).await;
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
        match finish_reanchor(transaction, self.key, revision, &decision).await {
            SpokeResult::Ok(true) => {}
            SpokeResult::Ok(false) => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    "the operation moved inside its own transaction",
                    None,
                )
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.revision = Some(revision);
        self.decision = Some(decision);
        #[cfg(test)]
        faults::park(faults::AFTER_FINISH, &self.park_root).await;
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
/// under the write is a publication that refuses `HEAD_MOVED`: the boundary rolls the owner write
/// back before the commit; the concurrent publication's head move remains and is not compensated.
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
    let compilation = crate::knowledge::compiler::compile(&bytes);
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
