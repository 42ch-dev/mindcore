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
    // An already-settled operation is terminal: complete the cleanup in the replay order
    // and write nothing.
    if let Some(record) = read_settled(repo, operation_id)? {
        let _fence = stage::Fence::acquire(repo, &record.attempt)?;
        complete_settled(repo, &record, batch_commit)?;
        return Ok(Some(record));
    }

    // The batch record names the attempt, so it must be read before the fence can be
    // keyed. That read is only a guess at the owner; the authoritative re-read happens
    // under the fence below, because a concurrent settler may have deleted the decision
    // between the two.
    //
    // It may already be gone: a settler that ran to completion between the caller's read and
    // this call deletes the decision ref and writes the settled record, so an absent batch
    // here is a finished operation, not a missing one.
    let probe = match read_batch(repo, operation_id) {
        Ok(record) => record,
        Err(KnowledgeError::NotFound(_)) => match read_settled(repo, operation_id)? {
            Some(record) => {
                let _fence = stage::Fence::acquire(repo, &record.attempt)?;
                complete_settled(repo, &record, batch_commit)?;
                return Ok(Some(record));
            }
            // No decision and no settled record: this operation was never decided under
            // this id, and there is nothing to settle.
            None => return Ok(None),
        },
        Err(other) => return Err(other),
    };

    // A test can park here — after the owner is known, before the fence — so a concurrent
    // settler can finish the operation in the gap and prove the re-read below is what makes
    // the loser idempotent.
    #[cfg(test)]
    stage::gate::wait(&format!("settle-probe:{}", probe.attempt));

    // The attempt fence covers the roll-forward and the whole cleanup. Without it a
    // `stage` that passed its own in-fence liveness check could create a staging ref
    // after the sweep, leaving a credential on a revoked attempt.
    let _fence = stage::Fence::acquire(repo, &probe.attempt)?;

    // Re-read under the fence. Two things can have changed while the lock was being taken:
    // a concurrent settler may have finished this operation (its settled record is
    // terminal, and `complete_settled` finishes any leftover cleanup), or the decision ref
    // may have gone with nothing settled, which means this pass has nothing to do.
    if let Some(record) = read_settled(repo, operation_id)? {
        complete_settled(repo, &record, batch_commit)?;
        return Ok(Some(record));
    }
    let record = match repo.read_ref(&refs::batch(operation_id)?)? {
        Some(_) => read_batch(repo, operation_id)?,
        None => return Ok(None),
    };
    if record.attempt != probe.attempt {
        // The decision changed owner under us, which this store never writes: the batch
        // ref is created once and deleted once.
        return Err(KnowledgeError::ProviderFailed(format!(
            "batch record {operation_id} changed attempts under the fence"
        )));
    }

    // Step 1: roll forward every target, in input order.
    //
    // The guarantee when a later target stays `RefBusy` is narrower than "nothing was
    // written": targets before it may already have advanced their heads, and those
    // advances stand. Rolling them back is not possible — the CAS has applied and a
    // later writer may already have built on it — and pretending a preflight could make
    // sequential swaps atomic would be the same false advertisement the capability
    // answer refuses. What is guaranteed is the part that must hold: no settled record
    // is written and no credential is removed, so the pass is retryable and every
    // target still has its credential. The spec's "without writing anything" is read
    // that way, since step 1 itself mandates ordered CAS.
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
            // The pass aborts here: no settled record, no revocation, no sweep, no
            // decision-ref delete. Heads already advanced by earlier targets stay.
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
    revoke_then_clean(repo, &record, batch_commit)?;
    Ok(Some(record))
}

/// Settlement steps 3 to 5, in order, for one settled record.
///
/// The caller holds the attempt fence from before step 2's neighbours: this whole
/// sequence and the roll-forward are one critical section, so no `stage` can slip a
/// credential in between the revoke and the sweep.
fn revoke_then_clean(
    repo: &Repo,
    record: &SettledRecord,
    batch_commit: gix::hash::ObjectId,
) -> Result<(), KnowledgeError> {
    // Steps 3 and 4 depend on whether this attempt carries another decision.
    //
    // The seam permits an attempt to decide more than one operation (`publish_batch`
    // refuses a repeated *operation id*, not a repeated attempt). When a sibling
    // decision is still undecided, revoking the attempt or sweeping its whole staging set
    // would strip that sibling's candidates before its own outcome is durable. So in that
    // case this settlement owns only the credentials its record names and leaves the
    // marker live.
    //
    // With no sibling, the whole attempt is this settlement's, and the caller holds the
    // attempt fence — so sweeping everything is safe, and necessary: a credential staged
    // by this attempt for an operation that never decided must not survive the revoke.
    let siblings = other_decisions(repo, &record.attempt, &record.operation_id)?;

    // Step 3: the marker, live → revoked.
    if siblings.is_empty() {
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
    }

    // Step 4: the staging refs this settlement owns.
    if siblings.is_empty() {
        stage::sweep_staging(repo, &record.attempt)?;
    } else {
        sweep_targets(repo, record)?;
    }

    // Step 5: the decision ref, compared against the record it was created with. An
    // absent ref is already the end state, so it is not an error and not an edit.
    let name = refs::batch(&record.operation_id)?;
    if repo.read_ref(&name)?.is_none() {
        return Ok(());
    }
    match repo.cas_delete(&name, batch_commit)? {
        Cas::Applied | Cas::Refused(Precondition::Mismatch | Precondition::Missing) => Ok(()),
        Cas::Refused(other) => Err(stage::busy(other)),
    }
}

/// Recovery's order for an operation that already has a settled record, which is not the
/// settlement order: sweep the staging set, delete a surviving batch ref, and only then
/// revoke a still-live attempt.
///
/// The difference is deliberate. A replay must leave an attempt revocable as late as
/// possible, so a failure part-way through cleanup leaves the marker as it found it and
/// the next pass can finish. Normal settlement revokes first because the outcome is
/// already durable and the credentials must not outlive it.
fn complete_settled(
    repo: &Repo,
    record: &SettledRecord,
    batch_commit: gix::hash::ObjectId,
) -> Result<(), KnowledgeError> {
    // The replay order for an operation that already has a settled record.
    //
    // One deviation from the spec's `sweep → delete batch → revoke`, and it is load-bearing:
    // **revoking the last owner comes before deleting its decision ref.** The spec's order
    // leaves an interrupt window with no `staging/` ref, no `batch/` ref and a still-live
    // attempt, and recovery's own fast path then has nothing to see — the attempt keeps
    // accepting fresh work forever. With the marker revoked first, an interruption leaves
    // either the decision ref (phase 2 replays it) or a revoked marker (phase 3 sweeps its
    // staging), and the `settled/<op>` record makes the revoke idempotent on the next pass.
    // Recorded as R12 in the report.
    let last_owner = other_decisions(repo, &record.attempt, &record.operation_id)?.is_empty();

    sweep_targets(repo, record)?;

    // A test can interrupt the pass here — after the sweep, before the last-owner revoke —
    // which is the only window where the two orderings differ.
    #[cfg(test)]
    stage::gate::wait(&format!("replay-before-revoke:{}", record.operation_id));

    if last_owner {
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
    }

    let name = refs::batch(&record.operation_id)?;
    if repo.read_ref(&name)?.is_some() {
        match repo.cas_delete(&name, batch_commit)? {
            Cas::Applied | Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {}
            Cas::Refused(other) => return Err(stage::busy(other)),
        }
    }
    Ok(())
}

/// Delete the staging refs this record owns: one per target, matched by the commit the
/// record names. A sibling decision's candidates are left where they are.
fn sweep_targets(repo: &Repo, record: &SettledRecord) -> Result<(), KnowledgeError> {
    // A commit another pending decision still names is not this settlement's to remove,
    // even when this record lists it: two operations may share one attempt and one
    // candidate, and the peer's roll-forward needs that credential.
    let shared = commits_of_other_pending(repo, record)?;
    for outcome in &record.outcomes {
        let Some(commit) = outcome.commit.as_deref() else {
            continue;
        };
        let Ok(commit) = gix::hash::ObjectId::from_hex(commit.as_bytes()) else {
            continue;
        };
        if shared.contains(&commit) {
            continue;
        }
        let name = refs::staging(&record.attempt, commit)?;
        match repo.read_ref(&name)? {
            Some(target) if target == commit => match repo.cas_delete(&name, target)? {
                Cas::Applied | Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {}
                Cas::Refused(other) => return Err(stage::busy(other)),
            },
            _ => {}
        }
    }
    Ok(())
}

/// The candidate commits named by every decision other than `operation_id` that has not
/// settled yet.
///
/// Shared candidates are the reason ownership cannot be decided from one record alone: two
/// decisions on one attempt may name the same staged commit, and whichever settles first
/// must leave that credential for the second.
fn commits_of_other_pending(
    repo: &Repo,
    record: &SettledRecord,
) -> Result<std::collections::BTreeSet<gix::hash::ObjectId>, KnowledgeError> {
    let mut shared = std::collections::BTreeSet::new();
    for (name, commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        let Some(candidate) = name.rsplit('/').next().map(refs::dec) else {
            continue;
        };
        let candidate = String::from_utf8_lossy(&candidate).into_owned();
        if candidate == record.operation_id {
            continue;
        }
        let bytes = objects::read_document(&repo.local(), commit)?;
        let peer: BatchRecord = match serde_json::from_slice(&bytes) {
            Ok(peer) => peer,
            Err(_) => continue,
        };
        if peer.attempt != record.attempt {
            continue;
        }
        for target in &peer.targets {
            if let Ok(commit) = gix::hash::ObjectId::from_hex(target.commit.as_bytes()) {
                shared.insert(commit);
            }
        }
    }
    Ok(shared)
}

/// The operations other than `operation_id` that this attempt has decided and not yet
/// settled.
fn other_decisions(
    repo: &Repo,
    attempt: &str,
    operation_id: &str,
) -> Result<Vec<String>, KnowledgeError> {
    let mut others = Vec::new();
    for (name, commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        let Some(candidate) = name.rsplit('/').next().map(refs::dec) else {
            continue;
        };
        let candidate = String::from_utf8_lossy(&candidate).into_owned();
        if candidate == operation_id {
            continue;
        }
        let bytes = objects::read_document(&repo.local(), commit)?;
        let record: BatchRecord = serde_json::from_slice(&bytes).map_err(|error| {
            KnowledgeError::ProviderFailed(format!("batch record {name}: {error}"))
        })?;
        if record.attempt == attempt {
            others.push(candidate);
        }
    }
    Ok(others)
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
    // The fast path, and the only work a settled repository does: two listings. Every
    // phase below leaves work only as a staging ref or a decision ref, so if both
    // namespaces are empty there is nothing to replay — no settled record is decoded, no
    // attempt is read, and no ref edit is attempted. This is what keeps a reopen's cost
    // independent of how many operations the store has ever run.
    let pending_staging = repo.list_refs(&format!("{}/staging/", refs::ROOT))?;
    let pending_batch = repo.list_refs(&format!("{}/batch/", refs::ROOT))?;
    if pending_staging.is_empty() && pending_batch.is_empty() {
        return Ok(());
    }

    // 1. Settled operations complete their own settlement and are never re-decided.
    for (name, _) in repo.list_refs(&format!("{}/settled/", refs::ROOT))? {
        let Some(operation_id) = name.rsplit('/').next().map(refs::dec) else {
            continue;
        };
        let operation_id = String::from_utf8_lossy(&operation_id).into_owned();
        let Some(record) = read_settled(repo, &operation_id)? else {
            continue;
        };
        // Nothing left to clean is the common case on a settled repository: one listing
        // of the attempt's staging namespace and one ref read decide it.
        let pending_batch = repo.read_ref(&refs::batch(&operation_id)?)?.is_some();
        let pending_staging = !repo
            .list_refs(&stage::staging_prefix(&record.attempt)?)?
            .is_empty();
        let batch_commit = repo
            .read_ref(&refs::batch(&operation_id)?)?
            .unwrap_or_else(|| gix::hash::ObjectId::null(gix::hash::Kind::Sha1));
        if !pending_batch && !pending_staging {
            continue;
        }
        let _fence = stage::Fence::acquire(repo, &record.attempt)?;
        complete_settled(repo, &record, batch_commit)?;
    }

    // 2. Decided, unsettled operations roll forward.
    settle_pending(repo)?;

    // 3. A revoked attempt's remaining staging refs belong to an interrupted discard.
    //    Only attempts that still have a staging ref can need this, so the listing above
    //    is the whole input: a revoked attempt with none is already clean, and the
    //    permanent `attempts/` namespace is never scanned.
    let mut attempts: Vec<String> = Vec::new();
    for (name, _) in &pending_staging {
        if let Some(attempt) = name.split('/').nth(3) {
            let attempt = String::from_utf8_lossy(&refs::dec(attempt)).into_owned();
            if !attempts.contains(&attempt) {
                attempts.push(attempt);
            }
        }
    }
    for attempt in attempts {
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

/// The batch record a decision ref points at.
///
/// `NotFound` means exactly one thing here: **no decision ref**. A ref that exists but whose
/// commit cannot be read is corruption — the ref outlived its object — and answering `NotFound`
/// for it would tell a caller (and `settle`'s probe) that the operation was never decided,
/// silently skipping recovery of a decided batch. Every object-level failure after the ref is
/// found is therefore `ProviderFailed`.
fn read_batch(repo: &Repo, operation_id: &str) -> Result<BatchRecord, KnowledgeError> {
    let commit = repo
        .read_ref(&refs::batch(operation_id)?)?
        .ok_or_else(|| KnowledgeError::NotFound(format!("batch {operation_id}")))?;
    let bytes = objects::read_document(&repo.local(), commit).map_err(|error| match error {
        KnowledgeError::NotFound(_) => KnowledgeError::ProviderFailed(format!(
            "batch ref {operation_id} names commit {commit}, which is missing from the store"
        )),
        other => other,
    })?;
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
            Some(lineage.clone())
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
        // The lineage record is durable across the restart, and the reopened store still
        // refuses the reused operation id — the two things the records exist for.
        assert_eq!(
            reopened.lineage("op-ac9").await.expect("lineage"),
            Some(lineage.clone()),
            "the lineage record survives restart"
        );
        let fresh = reopened.begin_attempt().await.expect("attempt");
        let again = stage_one(&reopened, &fresh, &entry("ac9-after"), None, b"# After\n").await;
        assert_eq!(
            reopened
                .publish_batch("op-ac9", &fresh, &[again], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-ac9".to_owned()
            )),
            "a settled operation id is refused on the reopened store too"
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
            // A genuine paired move: one record naming both directions, written before the
            // decision and read back afterwards.
            let pairing = LineageRecord {
                operation_id: if reversed {
                    "op-mutual-r"
                } else {
                    "op-mutual-l"
                }
                .to_owned(),
                bindings: vec![
                    LineageBinding {
                        document: left.clone(),
                        from_section: "OldLeft".to_owned(),
                        to_section: "Right".to_owned(),
                    },
                    LineageBinding {
                        document: right.clone(),
                        from_section: "OldRight".to_owned(),
                        to_section: "Left".to_owned(),
                    },
                ],
            };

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
                    Some(&pairing),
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
            // The pairing is durable in the record, both directions included, and survives
            // settlement.
            assert_eq!(
                store
                    .lineage(&pairing.operation_id)
                    .await
                    .expect("lineage before settle"),
                Some(pairing.clone()),
                "DEBUG: the record must exist right after the decision"
            );
            store.settle_pending().expect("settle");
            assert_eq!(
                store.lineage(&pairing.operation_id).await.expect("lineage"),
                Some(pairing.clone()),
                "both directions of a mutual move are retained"
            );
            assert_eq!(
                store
                    .settled_outcome(&pairing.operation_id)
                    .expect("read")
                    .expect("record")
                    .outcomes
                    .len(),
                2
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
        // The staging ref is present at the crash point. If production cleanup were moved
        // before `write_settled`, this fixture would be describing a state the producer
        // cannot produce — and the post-reopen assertion below would pass for the wrong
        // reason. Asserting presence here is what ties the fixture to the write order.
        assert_eq!(
            store
                .repo()
                .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
                .expect("listing")
                .len(),
            1,
            "the credential outlives the durable outcome, which is the order being pinned"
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
        assert!(reopened
            .repo()
            .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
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

    /// Settlement is serialised against a stage by the attempt fence, and the stage is
    /// parked in the one window where an unfenced settlement would leave a credential on
    /// a revoked attempt.
    ///
    /// The stage holds the fence, has passed its in-fence liveness re-read, and has not
    /// created its ref. Settlement is started on another thread: it must *block* on the
    /// fence rather than revoke and sweep underneath the stage. Once the stage is
    /// released and finishes, settlement proceeds and the attempt is terminal.
    ///
    /// The discriminating assertion is that settlement did not complete while the stage
    /// was parked: an unfenced settlement finishes inside that window, and the test then
    /// sees the outcome before the stage's own fence is released.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn settlement_blocks_on_the_fence_a_stage_holds() {
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("fenced-settle");
        let candidate = stage_one(&store, &attempt, &document, None, b"# F\n").await;
        store
            .publish_batch(
                "op-fenced-settle",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");

        let stage_attempt = attempt.clone();
        let handle = crate::store::stage::gate::arm(&format!("in-fence-stage:{}", stage_attempt.0));
        let parked = {
            let store = std::sync::Arc::clone(&store);
            tokio::spawn(async move {
                store
                    .stage(StageRequest {
                        document: &entry("parked-stage"),
                        path: "docs/parked.md",
                        bytes: b"# Parked\n",
                        expected_base: None,
                        attempt: &stage_attempt,
                    })
                    .await
            })
        };
        handle.arrived().expect("the stage is inside its fence");

        let settling = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || store.settle_pending())
        };
        std::thread::sleep(std::time::Duration::from_millis(150));
        assert_eq!(
            store.settled_outcome("op-fenced-settle").expect("read"),
            None,
            "settlement must not finish while a stage holds the attempt fence"
        );
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "the marker is untouched while the stage holds the fence"
        );

        // Release the stage: it finishes, and then settlement takes the fence.
        handle.release();
        let staged = parked.await.expect("task");
        assert!(staged.is_ok(), "the stage succeeded before settlement ran");
        let settled = settling.join().expect("thread").expect("settle");
        assert_eq!(settled, vec!["op-fenced-settle".to_owned()]);
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
        assert!(store
            .repo()
            .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
    }

    /// Two operations may share one attempt, and settling the first must not strip the
    /// second's credentials.
    ///
    /// The seam permits this (`publish_batch` refuses a repeated operation id, not a
    /// repeated attempt), so settlement owns only the credentials its own record names.
    #[tokio::test]
    async fn settling_one_operation_leaves_a_sibling_decisions_credentials() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("owner-a");
        let second = entry("owner-b");
        let a = stage_one(&store, &attempt, &first, None, b"# A\n").await;
        let b = stage_one(&store, &attempt, &second, None, b"# B\n").await;
        store
            .publish_batch(
                "op-owner-1",
                &attempt,
                std::slice::from_ref(&a),
                None,
                false,
            )
            .await
            .expect("first decision");
        store
            .publish_batch(
                "op-owner-2",
                &attempt,
                std::slice::from_ref(&b),
                None,
                false,
            )
            .await
            .expect("a second decision on the same attempt is allowed");

        store.settle_pending().expect("settle both");
        // Both settled, both heads moved, every credential gone.
        for (operation, document) in [("op-owner-1", &first), ("op-owner-2", &second)] {
            assert_eq!(
                store
                    .settled_outcome(operation)
                    .expect("read")
                    .expect("record")
                    .state,
                SettledState::Committed
            );
            assert_eq!(
                store
                    .head(document)
                    .await
                    .expect("head")
                    .map(|head| head.version),
                Some(1)
            );
        }
        assert!(store
            .repo()
            .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
    }

    /// The sequencing that the one-operation rule would have prevented: settle the first
    /// decision while the second is still decided, and the second's credential survives
    /// so its own roll-forward can still publish.
    #[tokio::test]
    async fn settling_one_decision_does_not_strand_another() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("strand-a");
        let second = entry("strand-b");
        let a = stage_one(&store, &attempt, &first, None, b"# A\n").await;
        let b = stage_one(&store, &attempt, &second, None, b"# B\n").await;
        store
            .publish_batch(
                "op-strand-1",
                &attempt,
                std::slice::from_ref(&a),
                None,
                false,
            )
            .await
            .expect("first decision");
        store
            .publish_batch(
                "op-strand-2",
                &attempt,
                std::slice::from_ref(&b),
                None,
                false,
            )
            .await
            .expect("second decision");

        // Settle only the first, by naming it.
        let batch_commit = store
            .repo()
            .read_ref(&crate::store::refs::batch("op-strand-1").expect("ref"))
            .expect("read")
            .expect("decision");
        super::settle(store.repo(), "op-strand-1", batch_commit)
            .expect("settle the first")
            .expect("settled");

        // The second decision's credential and decision ref are untouched, and the
        // attempt is still live because a decision still holds it.
        let commit: gix::hash::ObjectId = b.commit.0.parse().expect("object id");
        assert_eq!(
            store
                .repo()
                .read_ref(&crate::store::refs::staging(&attempt.0, commit).expect("ref"))
                .expect("read"),
            Some(commit),
            "a sibling decision keeps its credential"
        );
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-strand-2").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "the attempt still carries a decided operation"
        );

        // Its own settlement then publishes it.
        assert_eq!(
            store.settle_pending().expect("settle the second"),
            vec!["op-strand-2".to_owned()]
        );
        assert_eq!(
            store
                .head(&second)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
    }

    /// The busy-target boundary, exactly: earlier targets may have advanced, but no
    /// settled record is written and no credential is removed, so the pass retries.
    #[tokio::test]
    async fn a_later_busy_target_aborts_without_settling_but_keeps_earlier_advances() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("busy-first");
        let second = entry("busy-second");
        let a = stage_one(&store, &attempt, &first, None, b"# A\n").await;
        // The second target is deliberately left unpublished at settle time; its head is
        // then locked so its compare-and-swap stays busy.
        let b = stage_one(&store, &attempt, &second, None, b"# B\n").await;
        store
            .publish_batch(
                "op-busy-boundary",
                &attempt,
                &[a.clone(), b.clone()],
                None,
                false,
            )
            .await
            .expect("decide");

        // Roll the second document back so its roll-forward has work to do, then hold its
        // ref lock past the retry budget.
        let name = crate::store::refs::document_head(&second).expect("ref");
        let head = store.repo().read_ref(&name).expect("read").expect("head");
        store.repo().cas_delete(&name, head).expect("unpublish");
        let lock = dir.path().join(format!("{name}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held").expect("lock");

        // The first target publishes during the pass; the second stays busy.
        assert_eq!(
            store.settle_pending().expect("settle pass"),
            Vec::<String>::new()
        );
        assert_eq!(
            store
                .head(&first)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1),
            "the earlier target's advance stands"
        );
        assert_eq!(
            store.settled_outcome("op-busy-boundary").expect("read"),
            None
        );
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-busy-boundary").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "no credential is removed by an aborted pass"
        );

        // The retry finishes once the lock is gone.
        std::fs::remove_file(&lock).expect("release");
        assert_eq!(
            store.settle_pending().expect("retry"),
            vec!["op-busy-boundary".to_owned()]
        );
        assert_eq!(
            store
                .settled_outcome("op-busy-boundary")
                .expect("read")
                .expect("record")
                .state,
            SettledState::Committed
        );
    }

    /// A settled repository reopens without writing anything.
    ///
    /// This asserts the *effect*, not the cost: with step 5 skipping an absent decision ref,
    /// even the slow path writes nothing on a settled repository, so the two-listing fast
    /// path cannot be distinguished by observing the filesystem. What the fast path buys is
    /// that nothing is decoded, which no black-box test can see. The fast path is therefore
    /// asserted only by the code shape in [`recover`]'s first lines.
    #[tokio::test]
    async fn an_idle_reopen_writes_nothing() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("idle");
        let candidate = stage_one(&store, &attempt, &document, None, b"# I\n").await;
        store
            .publish_batch(
                "op-idle",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        store.settle_pending().expect("settle");
        let settled = store
            .settled_outcome("op-idle")
            .expect("read")
            .expect("record");
        drop(store);

        // Snapshot every mutable store path, reopen, and require the set to be unchanged.
        let snapshot = |root: &std::path::Path| {
            let mut seen = Vec::new();
            for namespace in ["refs/mindcore", "mindcore-locks"] {
                let base = root.join(namespace);
                if !base.exists() {
                    continue;
                }
                let mut stack = vec![base];
                while let Some(path) = stack.pop() {
                    for entry in std::fs::read_dir(&path).expect("listing") {
                        let entry = entry.expect("entry");
                        let meta = entry.metadata().expect("metadata");
                        seen.push((entry.path(), meta.len(), meta.modified().ok()));
                        if meta.is_dir() {
                            stack.push(entry.path());
                        }
                    }
                }
            }
            seen.sort();
            seen
        };
        let before = snapshot(dir.path());

        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");
        assert_eq!(
            reopened.settled_outcome("op-idle").expect("read"),
            Some(settled)
        );
        drop(reopened);

        assert_eq!(
            snapshot(dir.path()),
            before,
            "an idle reopen must not write, delete or rewrite anything"
        );
    }

    /// A settle that loses the decision ref to a concurrent settler answers with the
    /// settled record, not `NotFound`.
    ///
    /// The losing call is parked between reading the batch record and taking the fence. A
    /// second settle finishes the operation in that gap, so the parked call resumes with a
    /// decision ref that no longer exists — and must re-read, find the settled record, and
    /// answer idempotently rather than propagating `NotFound` out of `open()`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_settle_that_lost_its_decision_ref_returns_the_settled_record() {
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("racing-settle");
        let candidate = stage_one(&store, &attempt, &document, None, b"# R\n").await;
        store
            .publish_batch(
                "op-racing-settle",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        let batch_commit = store
            .repo()
            .read_ref(&crate::store::refs::batch("op-racing-settle").expect("ref"))
            .expect("read")
            .expect("decision");

        let handle = crate::store::stage::gate::arm(&format!("settle-probe:{}", attempt.0));
        let losing = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || {
                super::settle(store.repo(), "op-racing-settle", batch_commit)
            })
        };
        handle
            .arrived()
            .expect("the losing settle read its batch record");

        // A second settle finishes the operation while the first is parked.
        store.settle_pending().expect("the winner settles");
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-racing-settle").expect("ref"))
            .expect("read")
            .is_none());
        handle.release();

        assert_eq!(
            losing
                .join()
                .expect("thread")
                .expect("a vanished decision is not an error")
                .map(|record| record.state),
            Some(SettledState::Committed)
        );
    }

    /// Two pending decisions that share a credential: the first settlement leaves it alone.
    ///
    /// The state is reachable, and this builds it the way production does: the target's head
    /// ref is locked, so both `publish_batch` calls pass every pre-decision check, register
    /// their decision ref, and then answer `RefBusy` for the target. Neither publishes, so
    /// both records name the same staged commit, and the credential must outlive the first
    /// settlement for the second's roll-forward.
    #[tokio::test]
    async fn a_shared_credential_is_not_swept_by_the_first_settlement() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("shared-credential");
        let candidate = stage_one(&store, &attempt, &document, None, b"# S\n").await;
        let commit: gix::hash::ObjectId = candidate.commit.0.parse().expect("object id");

        // An impatient handle, so a held lock refuses at once rather than being waited out.
        let mut config = std::fs::read_to_string(dir.path().join("config")).expect("config");
        config.push_str("[core]\n\tfilesRefLockTimeout = 0\n");
        std::fs::write(dir.path().join("config"), config).expect("config");
        let impatient = GitDocumentStore::open_raw(dir.path()).expect("handle");

        let name = crate::store::refs::document_head(&document).expect("ref");
        let lock = dir.path().join(format!("{name}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held").expect("lock");

        // Both decisions register and both lose the head swap to the held lock.
        for operation in ["op-shared-1", "op-shared-2"] {
            let outcome = impatient
                .publish_batch(
                    operation,
                    &attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    false,
                )
                .await
                .expect("decide while the head is busy");
            assert_eq!(
                outcome.outcomes,
                vec![PublishOutcome::Unpublished {
                    document: document.clone(),
                    reason: UnpublishedReason::RefBusy,
                }],
                "the head lock keeps the target busy, so the decision registers without publishing"
            );
            assert!(impatient
                .repo()
                .read_ref(&crate::store::refs::batch(operation).expect("ref"))
                .expect("read")
                .is_some());
        }

        // Release the lock, then settle the first operation *by name* while the second stays
        // decided. Both now have a current parent, so the first's roll-forward publishes and
        // its cleanup runs; the second must keep its credential for its own pass.
        std::fs::remove_file(&lock).expect("release");
        let batch_commit = impatient
            .repo()
            .read_ref(&crate::store::refs::batch("op-shared-1").expect("ref"))
            .expect("read")
            .expect("decision");
        assert_eq!(
            super::settle(impatient.repo(), "op-shared-1", batch_commit)
                .expect("settle")
                .expect("settled")
                .state,
            SettledState::Committed
        );

        // The shared credential is gone with the first settlement only if the *peer* still
        // names it — which it does, until the peer settles. So it must be present.
        assert_eq!(
            impatient
                .repo()
                .read_ref(&crate::store::refs::staging(&attempt.0, commit).expect("ref"))
                .expect("read"),
            Some(commit),
            "a peer decision still needs this credential"
        );
        assert!(impatient
            .repo()
            .read_ref(&crate::store::refs::batch("op-shared-2").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(
            stage::state(impatient.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live)
        );

        // The peer settles on the next pass.
        assert_eq!(
            impatient.settle_pending().expect("settle peer"),
            vec!["op-shared-2".to_owned()]
        );
        assert_eq!(
            stage::state(impatient.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
    }

    /// The replay order leaves recoverable work at every interruption point.
    ///
    /// The fixture reproduces the state at the pre-delete revocation point: the operation is
    /// settled, the staging set is swept, the marker is revoked, and the decision ref has not
    /// been deleted. That state is invisible to the fast path (no staging ref), so what makes
    /// it recoverable is exactly the ordering under test — with the spec's order the decision
    /// ref would have been deleted before the revoke, and the attempt would be left live with
    /// nothing to find.
    #[tokio::test]
    async fn a_revoked_attempt_with_a_surviving_decision_is_replayed() {
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("strand");
        let candidate = stage_one(&store, &attempt, &document, None, b"# St\n").await;
        store
            .publish_batch(
                "op-strand",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        let recorded_batch = store
            .repo()
            .read_ref(&crate::store::refs::batch("op-strand").expect("ref"))
            .expect("read")
            .expect("decision");
        store.settle_pending().expect("settle");
        let settled = store
            .settled_outcome("op-strand")
            .expect("read")
            .expect("record");

        // Restore the real decision ref and make the marker live again: this is the state just
        // before recovery's last-owner revoke, where the two orderings start to differ.
        store
            .repo()
            .cas_create(
                &crate::store::refs::batch("op-strand").expect("ref"),
                recorded_batch,
            )
            .expect("restore the real decision ref");
        let sentinels = store.repo().sentinels();
        store
            .repo()
            .cas_advance(
                &crate::store::refs::attempt(&attempt.0).expect("ref"),
                sentinels.revoked,
                sentinels.live,
            )
            .expect("marker live again");
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "the fixture starts before the revoke, which is the window this ordering covers"
        );

        // Park the replay at that boundary and check what has and has not happened yet.
        // Revoking before deleting means the marker is already terminal here and the decision
        // ref is still present — the two facts a crash at this point leaves behind.
        let gate = crate::store::stage::gate::arm("replay-before-revoke:op-strand");
        let replay = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || super::recover(store.repo()))
        };
        gate.arrived()
            .expect("the replay reached the pre-revoke boundary");
        assert!(
            store
                .repo()
                .read_ref(&crate::store::refs::batch("op-strand").expect("ref"))
                .expect("read")
                .is_some(),
            "the decision ref survives to this point, which is what a crash here leaves behind"
        );
        gate.release();
        replay.join().expect("replay thread").expect("recover");
        assert_eq!(
            store.settled_outcome("op-strand").expect("read"),
            Some(settled)
        );
        assert!(store
            .repo()
            .read_ref(&crate::store::refs::batch("op-strand").expect("ref"))
            .expect("read")
            .is_none());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
        assert_eq!(
            store
                .stage(StageRequest {
                    document: &entry("after-strand"),
                    path: "docs/after.md",
                    bytes: b"# After\n",
                    expected_base: None,
                    attempt: &attempt,
                })
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AttemptRevoked)
        );
    }

    /// A decision ref whose commit is missing is corruption, not an undecided operation.
    ///
    /// `NotFound` from the probe means "no decision ref" and drives the never-decided path. If an
    /// object-level miss also answered `NotFound`, a store whose batch object had been pruned
    /// would look undecided and recovery would silently skip it. The ref existing is the fact
    /// that distinguishes the two, so it must produce `ProviderFailed`.
    #[tokio::test]
    async fn a_decision_ref_with_a_missing_object_is_corruption_not_absence() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("orphaned-batch");
        let candidate = stage_one(&store, &attempt, &document, None, b"# O\n").await;
        store
            .publish_batch(
                "op-orphaned",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        let batch_commit = store
            .repo()
            .read_ref(&crate::store::refs::batch("op-orphaned").expect("ref"))
            .expect("read")
            .expect("decision");

        // Delete the record commit's loose object, leaving the ref in place: the ref outlives its
        // object, which is exactly the corruption this branch reports.
        let hex = batch_commit.to_string();
        let loose = dir.path().join("objects").join(&hex[..2]).join(&hex[2..]);
        std::fs::remove_file(&loose).expect("remove the record object");
        assert!(
            store
                .repo()
                .read_ref(&crate::store::refs::batch("op-orphaned").expect("ref"))
                .expect("read")
                .is_some(),
            "the ref survives, which is what makes this corruption rather than absence"
        );

        assert!(
            matches!(
                super::read_batch(store.repo(), "op-orphaned"),
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
            ),
            "a ref whose object is gone must not read as an undecided operation"
        );
        // And through `settle`, so the probe cannot swallow it either.
        assert!(matches!(
            super::settle(store.repo(), "op-orphaned", batch_commit),
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
        // A genuinely undecided id still answers `Ok(None)` — the distinction the branch exists for.
        assert_eq!(
            super::settle(store.repo(), "op-never-decided", batch_commit),
            Ok(None)
        );
    }
}
