//! Settlement and recovery.
//!
//! Settlement is the five-step order the layout spec fixes. Its point is the ordering
//! of durability: the settled record is written **before** any credential is removed,
//! so a later head advance can never turn a published target into a failure, or an
//! unpublished one into a success.
//!
//! ```text
//! 1 read the batch record; roll forward every target, in input order
//! 2 write settled/<op>                      MustNotExist
//! 3 rewrite attempts/<a> to revoked         MustExistAndMatch(live)
//! 4 delete every staging ref of that attempt
//! 5 delete batch/<op>                       MustExistAndMatch(batch commit)
//! ```
//!
//! Step 1 aborts the whole pass without writing when a target stays `RefBusy`: that
//! answer is never terminal. A rerun from any point after step 2 completes steps 3 to 5
//! and writes nothing else.
//!
//! `open()` runs [`recover`], which is idempotent and costs one listing per namespace
//! when nothing is pending.

use mindcore_spi::knowledge::{
    BatchCredential, BatchOutcome, DocumentRef, KnowledgeError, PublishOutcome, UnpublishedReason,
};

use super::batch::{self, BatchRecord, BatchTarget};
use super::objects;
use super::refs;
use super::stage::{self, AttemptState};
use super::{Cas, Precondition, Repo};

/// What a settled operation ended as.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettledState {
    Committed,
    Incomplete,
}

/// One `settled/<op>` record.
///
/// `{"operation_id", "attempt", "state": "committed" | "incomplete", "outcomes":
/// [{"collection", "entry_id", "published", "version", "commit", "reason"}]}` with
/// `reason` one of `head_moved`, `not_found` or null.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettledRecord {
    pub operation_id: String,
    pub attempt: String,
    pub state: SettledState,
    pub outcomes: Vec<SettledOutcome>,
}

#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SettledOutcome {
    pub collection: String,
    pub entry_id: String,
    pub published: bool,
    pub version: u64,
    pub commit: Option<String>,
    pub reason: Option<String>,
}

impl SettledRecord {
    /// The `BatchOutcome` this record reports, in target order.
    pub fn outcome(&self, operation_id: &str) -> BatchOutcome {
        BatchOutcome {
            batch: BatchCredential(operation_id.to_owned()),
            outcomes: self
                .outcomes
                .iter()
                .map(|outcome| {
                    let document = DocumentRef {
                        collection: outcome.collection.clone(),
                        entry_id: outcome.entry_id.clone(),
                    };
                    if outcome.published {
                        PublishOutcome::Published {
                            document,
                            version: outcome.version,
                            commit: mindcore_spi::knowledge::CommitRef(
                                outcome.commit.clone().unwrap_or_default(),
                            ),
                        }
                    } else {
                        PublishOutcome::Unpublished {
                            document,
                            reason: match outcome.reason.as_deref() {
                                Some("not_found") => UnpublishedReason::NotFound,
                                Some("ref_busy") => UnpublishedReason::RefBusy,
                                _ => UnpublishedReason::HeadMoved,
                            },
                        }
                    }
                })
                .collect(),
        }
    }
}

/// `settle_pending`: settle every decided batch that has no settled record.
///
/// Returns the operations this pass settled, in the order it processed them. A batch
/// whose roll-forward stays busy is left decided for the next pass.
pub fn settle_pending(repo: &Repo) -> Result<Vec<String>, KnowledgeError> {
    let mut settled = Vec::new();
    for (name, batch_commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        let Some(operation_id) = name.rsplit('/').next().map(refs::dec) else {
            continue;
        };
        let operation_id = String::from_utf8_lossy(&operation_id).into_owned();
        if settle(repo, &operation_id, batch_commit)?.is_some() {
            settled.push(operation_id);
        }
    }
    Ok(settled)
}

/// `settled_outcome`: the retained settlement record for `operation_id`, if any.
pub fn settled_outcome(
    repo: &Repo,
    operation_id: &str,
) -> Result<Option<SettledRecord>, KnowledgeError> {
    let Some(commit) = repo.read_ref(&refs::settled(operation_id)?)? else {
        return Ok(None);
    };
    let bytes = objects::read_document(&repo.local(), commit)?;
    let record: SettledRecord = serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("settled record {operation_id}: {error}"))
    })?;
    Ok(Some(record))
}

/// Settle one decided operation. `Ok(None)` means this pass aborted on a busy target
/// and wrote nothing; the batch stays decided for the next pass.
pub fn settle(
    repo: &Repo,
    operation_id: &str,
    batch_commit: gix::hash::ObjectId,
) -> Result<Option<SettledRecord>, KnowledgeError> {
    // An already-settled operation is terminal: complete steps 3–5 and write nothing.
    if let Some(record) = read_settled(repo, operation_id)? {
        finish(repo, &record, batch_commit)?;
        return Ok(Some(record));
    }

    let record = read_batch(repo, operation_id)?;

    // Step 1: roll forward every target, in input order. A busy target aborts the pass
    // before anything is written.
    let mut outcomes = Vec::with_capacity(record.targets.len());
    for target in &record.targets {
        let outcome = roll_forward(repo, target)?;
        if matches!(
            outcome,
            PublishOutcome::Unpublished {
                reason: UnpublishedReason::RefBusy,
                ..
            }
        ) {
            return Ok(None);
        }
        outcomes.push(to_settled(
            &target.document(),
            &target.commit_name(),
            outcome,
            target.version,
        ));
    }
    let state = if outcomes.iter().all(|outcome| outcome.published) {
        SettledState::Committed
    } else {
        SettledState::Incomplete
    };
    let record = SettledRecord {
        operation_id: operation_id.to_owned(),
        attempt: record.attempt.clone(),
        state,
        outcomes,
    };

    // Step 2: the durable outcome, before any credential is touched.
    write_settled(repo, &record)?;
    // Steps 3–5.
    finish(repo, &record, batch_commit)?;
    Ok(Some(record))
}

/// Steps 3 to 5, in order, for one settled record.
fn finish(
    repo: &Repo,
    record: &SettledRecord,
    batch_commit: gix::hash::ObjectId,
) -> Result<(), KnowledgeError> {
    // Step 3: the marker, live → revoked.
    let name = refs::attempt(&record.attempt)?;
    if let Some(target) = repo.read_ref(&name)? {
        let sentinels = repo.sentinels();
        if sentinels.classify(&target) == Some(true) {
            match repo.cas_advance(&name, sentinels.live, sentinels.revoked)? {
                Cas::Applied | Cas::Refused(Precondition::Mismatch) => {}
                Cas::Refused(other) => return Err(stage::busy(other)),
            }
        }
    }

    // Step 4: every staging ref of that attempt.
    stage::sweep_staging(repo, &record.attempt)?;

    // Step 5: the decision ref, compared against the record it was created with.
    match repo.cas_delete(&refs::batch(&record.operation_id)?, batch_commit)? {
        Cas::Applied | Cas::Refused(Precondition::Mismatch | Precondition::Missing) => Ok(()),
        Cas::Refused(other) => Err(stage::busy(other)),
    }
}

/// Step 1 for one target: the same compare-and-swap a publish-time swap performs.
fn roll_forward(repo: &Repo, target: &BatchTarget) -> Result<PublishOutcome, KnowledgeError> {
    let document = target.document();
    let commit = parse_commit(&target.commit, &document)?;
    let parent = match &target.expected_parent {
        Some(parent) => Some(parse_commit(parent, &document)?),
        None => None,
    };
    batch::publish_target(
        repo,
        &document,
        target.version,
        &target.commit,
        commit,
        parent,
    )
}

/// `open()` recovery. Idempotent; leaves live attempts alone.
pub fn recover(repo: &Repo) -> Result<(), KnowledgeError> {
    // 1. Settled operations complete their own settlement and are never re-decided.
    for (name, _) in repo.list_refs(&format!("{}/settled/", refs::ROOT))? {
        let Some(operation_id) = name.rsplit('/').next().map(refs::dec) else {
            continue;
        };
        let operation_id = String::from_utf8_lossy(&operation_id).into_owned();
        let Some(record) = read_settled(repo, &operation_id)? else {
            continue;
        };
        let batch_commit = match repo.read_ref(&refs::batch(&operation_id)?)? {
            Some(commit) => commit,
            None => gix::hash::ObjectId::null(gix::hash::Kind::Sha1),
        };
        finish(repo, &record, batch_commit)?;
    }

    // 2. Decided, unsettled operations roll forward.
    settle_pending(repo)?;

    // 3. A revoked attempt's remaining staging refs belong to an interrupted discard.
    for (name, _) in repo.list_refs(&format!("{}/attempts/", refs::ROOT))? {
        let Some(attempt) = name.rsplit('/').next().map(refs::dec) else {
            continue;
        };
        let attempt = String::from_utf8_lossy(&attempt).into_owned();
        let credential = mindcore_spi::knowledge::AttemptCredential(attempt.clone());
        if matches!(
            stage::state(repo, &credential)?,
            Some(AttemptState::Revoked)
        ) {
            stage::sweep_staging(repo, &attempt)?;
        }
    }

    // 4. Live attempts are left alone: revoking one would kill an operation another
    //    process is running this instant.
    Ok(())
}

fn read_batch(repo: &Repo, operation_id: &str) -> Result<BatchRecord, KnowledgeError> {
    let commit = repo
        .read_ref(&refs::batch(operation_id)?)?
        .ok_or_else(|| KnowledgeError::NotFound(format!("batch {operation_id}")))?;
    let bytes = objects::read_document(&repo.local(), commit)?;
    serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("batch record {operation_id}: {error}"))
    })
}

fn read_settled(repo: &Repo, operation_id: &str) -> Result<Option<SettledRecord>, KnowledgeError> {
    settled_outcome(repo, operation_id)
}

fn write_settled(repo: &Repo, record: &SettledRecord) -> Result<(), KnowledgeError> {
    let bytes = serde_json::to_vec(record).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("serialising settled record: {error}"))
    })?;
    let blob = repo
        .local()
        .write_blob(&bytes)
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))?
        .detach();
    let tree = objects::single_entry_tree(&repo.local(), "settled.json", blob)?;
    let commit = objects::record_commit_with_tree(&repo.local(), "mindcore settled\n", tree)?;
    match repo.cas_create(&refs::settled(&record.operation_id)?, commit)? {
        Cas::Applied => Ok(()),
        // An identical record is the idempotent answer; a different one is corruption
        // of a terminal state, which this store never writes.
        Cas::Refused(Precondition::Exists) => match read_settled(repo, &record.operation_id)? {
            Some(existing) if existing == *record => Ok(()),
            _ => Err(KnowledgeError::ProviderFailed(format!(
                "settled record {} already exists with different content",
                record.operation_id
            ))),
        },
        Cas::Refused(other) => Err(stage::busy(other)),
    }
}

fn parse_commit(
    value: &str,
    document: &DocumentRef,
) -> Result<gix::hash::ObjectId, KnowledgeError> {
    gix::hash::ObjectId::from_hex(value.as_bytes()).map_err(|_| {
        KnowledgeError::ProviderFailed(format!(
            "batch record names a malformed commit for {}: {value}",
            stage::label(document)
        ))
    })
}

fn to_settled(
    document: &DocumentRef,
    commit: &str,
    outcome: PublishOutcome,
    version: u64,
) -> SettledOutcome {
    match outcome {
        PublishOutcome::Published { .. } => SettledOutcome {
            collection: document.collection.clone(),
            entry_id: document.entry_id.clone(),
            published: true,
            version,
            commit: Some(commit.to_owned()),
            reason: None,
        },
        PublishOutcome::Unpublished { reason, .. } => SettledOutcome {
            collection: document.collection.clone(),
            entry_id: document.entry_id.clone(),
            published: false,
            version,
            commit: Some(commit.to_owned()),
            reason: Some(
                match reason {
                    UnpublishedReason::HeadMoved => "head_moved",
                    UnpublishedReason::NotFound => "not_found",
                    UnpublishedReason::RefBusy => "ref_busy",
                }
                .to_owned(),
            ),
        },
    }
}

impl BatchTarget {
    /// The target's address.
    pub fn document(&self) -> DocumentRef {
        DocumentRef {
            collection: self.collection.clone(),
            entry_id: self.entry_id.clone(),
        }
    }

    /// The candidate commit's canonical spelling, as recorded.
    fn commit_name(&self) -> String {
        self.commit.clone()
    }
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{
        AttemptCredential, BatchOutcome, DocumentRef, DocumentStore, LineageBinding, LineageRecord,
        PublishOutcome, StageRequest, StagedCandidate,
    };

    use super::super::GitDocumentStore;
    use super::*;

    fn entry(id: &str) -> DocumentRef {
        DocumentRef {
            collection: "mind:contract".to_owned(),
            entry_id: id.to_owned(),
        }
    }

    async fn store() -> (tempfile::TempDir, GitDocumentStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        (dir, store)
    }

    async fn stage_one(
        store: &GitDocumentStore,
        attempt: &AttemptCredential,
        document: &DocumentRef,
        base: Option<u64>,
        bytes: &[u8],
    ) -> StagedCandidate {
        store
            .stage(StageRequest {
                document,
                path: "docs/a.md",
                bytes,
                expected_base: base,
                attempt,
            })
            .await
            .expect("stage")
    }

    fn record(operation_id: &str, document: &DocumentRef) -> LineageRecord {
        LineageRecord {
            operation_id: operation_id.to_owned(),
            bindings: vec![LineageBinding {
                document: document.clone(),
                from_section: "A".to_owned(),
                to_section: "B".to_owned(),
            }],
        }
    }

    /// AC9: decision, settlement, and the retained records after a restart.
    ///
    /// The batch decides; the settled record is durable before `batch/<op>` and every
    /// credential are removed; a reopen sees the same settled content and a re-decision
    /// answers `AlreadyExists`; the batch's attempt and targets are readable from the
    /// retained records alone.
    #[tokio::test]
    async fn ac9_settlement_persists_before_credentials_and_survives_restart() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("ac9-a");
        let second = entry("ac9-b");
        let a = stage_one(&store, &attempt, &first, None, b"# A\n").await;
        let b = stage_one(&store, &attempt, &second, None, b"# B\n").await;
        let lineage = record("op-ac9", &first);

        let decided = store
            .publish_batch(
                "op-ac9",
                &attempt,
                &[a.clone(), b.clone()],
                Some(&lineage),
                false,
            )
            .await
            .expect("decide");
        assert!(decided.is_committed());

        // The decision ref and every credential are retained until settlement.
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-ac9").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(store.settled_outcome("op-ac9").expect("read"), None);

        let settled = store.settle_pending().expect("settle");
        assert_eq!(settled, vec!["op-ac9".to_owned()]);
        let record = store
            .settled_outcome("op-ac9")
            .expect("read")
            .expect("settled record");
        assert_eq!(record.state, SettledState::Committed);
        assert_eq!(record.attempt, attempt.0);
        assert_eq!(record.outcomes.len(), 2);
        assert!(record.outcomes.iter().all(|outcome| outcome.published));

        // Everything after settlement is gone: the decision ref, the staging set, and
        // the live marker. The lineage record stays, forever.
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-ac9").expect("ref"))
            .expect("read")
            .is_none());
        assert!(store
            .repo()
            .list_refs(&crate::store::stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
        assert_eq!(
            store.lineage("op-ac9").await.expect("lineage"),
            Some(lineage)
        );

        // A re-decision after settlement is refused by the settled record.
        let later = store.begin_attempt().await.expect("attempt");
        let again = stage_one(&store, &later, &entry("ac9-c"), None, b"# C\n").await;
        assert_eq!(
            store
                .publish_batch("op-ac9", &later, &[again], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-ac9".to_owned()
            ))
        );

        // Restart: recovery completes whatever is pending and never re-decides, and the
        // settled content is byte-identical to what was read above.
        drop(store);
        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");
        assert_eq!(
            reopened.settled_outcome("op-ac9").expect("read"),
            Some(record),
            "the settled record content is unchanged across a restart"
        );
    }

    /// AC14: a decided batch that never settled rolls forward to the same end state.
    ///
    /// The settlement pass is interrupted by simulating the crash window: the decision
    /// exists, the staging refs and the live marker still exist, and no settled record
    /// has been written. Reopening rolls the heads forward, writes the settled record,
    /// revokes the attempt and removes the decision ref, once.
    #[tokio::test]
    async fn ac14_a_decided_batch_rolls_forward_to_the_same_state_after_restart() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("ac14");
        let candidate = stage_one(&store, &attempt, &document, None, b"# A14\n").await;
        store
            .publish_batch(
                "op-ac14",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");

        // Simulate the crash: restore the pre-decision head so the target is unpublished
        // and every credential is still present. This is the state a crash between the
        // decision ref and step 11 leaves.
        let name = crate::store::refs::document_head(&document).expect("ref");
        let head = store.repo().read_ref(&name).expect("read").expect("head");
        store.repo().cas_delete(&name, head).expect("unpublish");
        assert_eq!(store.settled_outcome("op-ac14").expect("read"), None);

        drop(store);
        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");

        let record = reopened
            .settled_outcome("op-ac14")
            .expect("read")
            .expect("settled after replay");
        assert_eq!(record.state, SettledState::Committed);
        assert_eq!(
            reopened
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1),
            "recovery rolled the head forward"
        );
        assert!(reopened
            .repo()
            .read_ref(&crate::store::refs::batch("op-ac14").expect("ref"))
            .expect("read")
            .is_none());
        let outcome = record.outcome("op-ac14");
        assert_eq!(
            outcome.outcomes,
            vec![PublishOutcome::Published {
                document,
                version: 1,
                commit: candidate.commit.clone(),
            }]
        );
        let _: BatchOutcome = outcome;
    }

    /// AC14: a second recovery pass writes nothing and reports the same record.
    #[tokio::test]
    async fn ac14_recovery_is_idempotent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("idempotent");
        let candidate = stage_one(&store, &attempt, &document, None, b"# I\n").await;
        store
            .publish_batch(
                "op-idempotent",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        let first = store.settle_pending().expect("settle");
        assert_eq!(first, vec!["op-idempotent".to_owned()]);
        let settled = store
            .settled_outcome("op-idempotent")
            .expect("read")
            .expect("record");

        let second = store.settle_pending().expect("settle again");
        assert!(second.is_empty(), "nothing is pending a second time");
        assert_eq!(
            store.settled_outcome("op-idempotent").expect("read"),
            Some(settled.clone())
        );
        super::recover(store.repo()).expect("recover");
        assert_eq!(
            store.settled_outcome("op-idempotent").expect("read"),
            Some(settled)
        );
    }

    /// AC9: a lineage write that is refused leaves no decision ref, moves no head, and
    /// keeps the staging set.
    #[tokio::test]
    async fn ac9_a_refused_lineage_write_leaves_decision_head_and_credentials_alone() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("lineage-refused");
        let candidate = stage_one(&store, &attempt, &document, None, b"# L\n").await;

        // A stored record for this id that differs from the one the batch is handed.
        let stored = record("op-refused", &document);
        store.write_lineage(&stored).await.expect("seed");
        let conflicting = record("op-refused", &entry("other"));

        assert_eq!(
            store
                .publish_batch(
                    "op-refused",
                    &attempt,
                    std::slice::from_ref(&candidate),
                    Some(&conflicting),
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-refused".to_owned()
            ))
        );
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-refused").expect("ref"))
            .expect("read")
            .is_none());
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert_eq!(store.head(&entry("other")).await.expect("head"), None);
        // The credential survives, so the retry under the correct record can decide.
        let decided = store
            .publish_batch(
                "op-refused",
                &attempt,
                std::slice::from_ref(&candidate),
                Some(&stored),
                false,
            )
            .await
            .expect("the retry decides");
        assert!(decided.is_committed());
    }

    /// AC8: both publication orders of a mutual move are constructible — neither commit
    /// names the other, so the decision ref carries the pairing instead.
    #[tokio::test]
    async fn ac8_a_mutual_move_publishes_in_either_order() {
        for reversed in [false, true] {
            let (_dir, store) = store().await;
            let attempt = store.begin_attempt().await.expect("attempt");
            let left = entry(&format!("mutual-left-{reversed}"));
            let right = entry(&format!("mutual-right-{reversed}"));
            let left_candidate = stage_one(&store, &attempt, &left, None, b"# Left\n").await;
            let right_candidate = stage_one(&store, &attempt, &right, None, b"# Right\n").await;

            let pair = if reversed {
                vec![right_candidate.clone(), left_candidate.clone()]
            } else {
                vec![left_candidate.clone(), right_candidate.clone()]
            };
            let outcome = store
                .publish_batch(
                    if reversed {
                        "op-mutual-r"
                    } else {
                        "op-mutual-l"
                    },
                    &attempt,
                    &pair,
                    None,
                    false,
                )
                .await
                .expect("decide");
            assert!(outcome.is_committed());
            assert_eq!(
                store
                    .head(&left)
                    .await
                    .expect("head")
                    .map(|head| head.version),
                Some(1)
            );
            assert_eq!(
                store
                    .head(&right)
                    .await
                    .expect("head")
                    .map(|head| head.version),
                Some(1)
            );
            // No commit names the other document's candidate: the pairing lives in the
            // batch record, not in a trailer.
            let left_commit = store
                .repo()
                .read_ref(&crate::store::refs::document_head(&left).expect("ref"))
                .expect("read")
                .expect("head");
            let left_message = store
                .repo()
                .local()
                .find_commit(left_commit)
                .expect("commit")
                .message_raw()
                .expect("message")
                .to_vec();
            let left_message = String::from_utf8(left_message).expect("utf-8");
            assert!(!left_message.contains(&right_candidate.commit.0));
        }
    }

    /// AC14: the settled record is durable before any credential is removed, so a
    /// restart in the middle of settlement completes the removal rather than losing the
    /// outcome.
    ///
    /// The crash window is simulated at its worst point: the settled record exists and
    /// the attempt, staging and decision refs are all still there. Recovery must then
    /// leave the outcome exactly as recorded — never re-deciding, never turning a
    /// published target into a failure.
    #[tokio::test]
    async fn ac14_a_settled_record_survives_an_interrupted_credential_removal() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("interrupted");
        let candidate = stage_one(&store, &attempt, &document, None, b"# I\n").await;
        store
            .publish_batch(
                "op-interrupted",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");

        // Write the outcome and stop there: steps 3–5 have not run. This is the window
        // between step 2 and step 3, so every credential is still present.
        let operation_id = "op-interrupted";
        // The decision ref is still present here; only the outcome has been written.
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch(operation_id).expect("ref"))
            .expect("read")
            .is_some());
        let record = SettledRecord {
            operation_id: operation_id.to_owned(),
            attempt: attempt.0.clone(),
            state: SettledState::Committed,
            outcomes: vec![SettledOutcome {
                collection: document.collection.clone(),
                entry_id: document.entry_id.clone(),
                published: true,
                version: 1,
                commit: Some(candidate.commit.0.clone()),
                reason: None,
            }],
        };
        super::write_settled(store.repo(), &record).expect("durable outcome");
        assert_eq!(
            store.settled_outcome(operation_id).expect("read"),
            Some(record.clone())
        );
        // The credentials really are still present at this point.
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live)
        );
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch(operation_id).expect("ref"))
            .expect("read")
            .is_some());

        drop(store);
        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");

        // Recovery completed steps 3–5 without changing the outcome.
        assert_eq!(
            reopened.settled_outcome(operation_id).expect("read"),
            Some(record),
            "an interrupted settlement keeps the outcome it already wrote"
        );
        assert_eq!(
            stage::state(reopened.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
        assert!(reopened
            .repo()
            .read_ref(&crate::store::refs::batch(operation_id).expect("ref"))
            .expect("read")
            .is_none());
    }

    /// Recovery's fourth step: a live attempt is another process's operation in flight,
    /// so the replay must not revoke it or sweep its candidates.
    #[tokio::test]
    async fn recovery_leaves_a_live_attempt_alone() {
        let (_dir, store) = store().await;
        let live = store.begin_attempt().await.expect("attempt");
        let document = entry("live");
        let candidate = stage_one(&store, &live, &document, None, b"# Live\n").await;

        super::recover(store.repo()).expect("recover");

        assert_eq!(
            stage::state(store.repo(), &live).expect("state"),
            Some(stage::AttemptState::Live),
            "a live attempt belongs to whoever is running it"
        );
        assert!(
            store
                .repo()
                .read_ref(
                    &crate::store::refs::staging(
                        &live.0,
                        candidate.commit.0.parse().expect("object id")
                    )
                    .expect("ref")
                )
                .expect("read")
                .is_some(),
            "its candidate must survive the replay"
        );
        // And the credential still publishes, which is what "live" is for.
        assert_eq!(
            store.publish(&live, &candidate).await.expect("publish"),
            mindcore_spi::knowledge::DocumentVersion {
                document,
                version: 1
            }
        );
    }

    /// The spec's guarantee, pinned: `open` recovers, so crash recovery is transparent
    /// rather than something a caller must know to ask for.
    #[tokio::test]
    async fn open_runs_recovery_and_open_raw_does_not() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("transparent");
        let candidate = stage_one(&store, &attempt, &document, None, b"# T\n").await;
        store
            .publish_batch(
                "op-transparent",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        // Roll the head back so the target is unpublished: a decided, unsettled batch
        // whose replay has real work to do.
        let name = crate::store::refs::document_head(&document).expect("ref");
        let head = store.repo().read_ref(&name).expect("read").expect("head");
        store.repo().cas_delete(&name, head).expect("unpublish");
        drop(store);

        // A diagnostic handle neither replays nor settles.
        let raw = GitDocumentStore::open_raw(dir.path()).expect("raw handle");
        assert_eq!(raw.settled_outcome("op-transparent").expect("read"), None);
        assert_eq!(raw.head(&document).await.expect("head"), None);
        assert!(raw
            .repo()
            .read_ref(&crate::store::refs::batch("op-transparent").expect("ref"))
            .expect("read")
            .is_some());
        drop(raw);

        // `open` does, with no extra call.
        let opened = GitDocumentStore::open(dir.path()).expect("open");
        assert!(opened
            .settled_outcome("op-transparent")
            .expect("read")
            .is_some());
        assert_eq!(
            opened
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
        assert!(opened
            .repo()
            .read_ref(&crate::store::refs::batch("op-transparent").expect("ref"))
            .expect("read")
            .is_none());
    }
}
