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
//! Step 1's targets are published by ordered compare-and-swap, so the guarantee when a later
//! target stays `RefBusy` is **not** "nothing was written": earlier targets may already have
//! advanced their heads, and those advances stand — rolling them back is impossible once the
//! swap has applied, and pretending a preflight could make sequential swaps atomic is the same
//! false advertisement the capability answer refuses. What the abort does guarantee is the part
//! that matters: **no settled record, no revocation, no sweep and no decision-ref delete**, so
//! the pass is retryable and every target keeps its credential. `RefBusy` is never terminal.
//!
//! A rerun from any point after step 2 completes steps 3 to 5 and writes nothing else.
//!
//! `open()` runs [`recover`], which is idempotent and costs one listing per namespace
//! when nothing is pending.
//!
//! # What recovery does not do
//!
//! **It does not clear a ref lock left behind by a killed process.** A Git ref edit takes an
//! on-disk `.lock`; if a process dies while holding one, every attempt to take that ref reports
//! contention until someone removes the file, and `recover` cannot tell that from a live holder
//! without guessing. Both `gix` and `git` treat a stale lock as an operator's decision for exactly
//! this reason: removing one while another process holds it corrupts the ref. The bound is
//! therefore explicit — **a crashed ref edit needs operator attention**, the failure surfaces as a
//! bounded `ProviderFailed` (the fence wait and the ref-lock override both expire), and recovery
//! leaves the decision recoverable so the retry after the lock is cleared completes. The attempt
//! fence, by contrast, is an OS file lock: it is released by the kernel on process exit and needs
//! no such attention.

#[cfg(test)]
use mindcore_spi::knowledge::{BatchCredential, BatchOutcome};
use mindcore_spi::knowledge::{DocumentRef, KnowledgeError, PublishOutcome, UnpublishedReason};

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
    ///
    /// `cfg(test)`: a settled record is a retained fact, and this projection exists only so
    /// recovery's own tests can read it back as the seam's outcome. Nothing in the provider calls
    /// it, and a public projection would be a second outcome contract beside the seam's.
    #[cfg(test)]
    pub(crate) fn outcome(&self, operation_id: &str) -> BatchOutcome {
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
                            // A record is terminal state. `ref_busy` is a retryable answer that
                            // settlement never writes, so a stored one is corruption rather than a
                            // reason to report.
                            reason: match outcome.reason.as_deref() {
                                Some("not_found") => UnpublishedReason::NotFound,
                                // `head_moved` is the only other terminal reason a record can
                                // carry; anything else — including a persisted `ref_busy` — reads as
                                // a moved head rather than as a retryable answer.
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
pub fn settle_pending(repo: &Repo) -> Result<Vec<refs::OperationId>, KnowledgeError> {
    let mut pending = PendingDecisions::read(repo)?;
    settle_pending_with(repo, &mut pending)
}

/// [`settle_pending`] against a caller's cache, so `recover` decodes each record once.
pub(crate) fn settle_pending_with(
    repo: &Repo,
    cache: &mut PendingDecisions,
) -> Result<Vec<refs::OperationId>, KnowledgeError> {
    // Every pending decision is listed and decoded **once** for the whole pass, so a backlog of `B`
    // independent decisions costs `B` decodes, not `B(B-1)/2` — the ownership question is then
    // answered from this snapshot instead of by re-reading the namespace per settlement.
    // The snapshot is taken before any settlement; a decision created while the pass runs is simply
    // not in it, and its own settlement happens on the next pass.
    cache.refresh(repo)?;
    // Collected first: settlement needs `&mut cache` to refresh the namespace under its fence,
    // so it cannot iterate the snapshot borrowingly at the same time.
    let order: Vec<(refs::OperationId, gix::hash::ObjectId)> = cache
        .entries()
        .map(|(operation, commit)| (operation.clone(), *commit))
        .collect();
    let mut settled = Vec::new();
    for (operation_id, batch_commit) in order {
        if settle_with(repo, cache, &operation_id, batch_commit)?.is_some() {
            settled.push(operation_id);
        }
    }
    Ok(settled)
}

/// Every pending decision, decoded at most once per settlement pass.
///
/// Two different questions need different views of the namespace, and conflating them was the
/// last-owner race:
///
/// - The **sweep targets** a settled operation owns come from the pass snapshot. A peer that
///   decides during the pass has no credential this settlement may remove, so missing it there is
///   correct.
/// - The **last-owner determination** re-lists under the attempt fence (`attempt_ownership`): a
///   batch writer creates its decision ref while holding the same fence, so any decision that will
///   exist is already visible there. The listing's cost is accepted (§5.2, D34).
///
/// Decoding is deduplicated: `records` caches the decode per commit, so re-listing costs one
/// `read_ref` per ref and no second decode for anything already seen.
pub(crate) struct PendingDecisions {
    entries: Vec<(refs::OperationId, gix::hash::ObjectId)>,
    records: std::collections::HashMap<gix::hash::ObjectId, BatchRecord>,
}

impl PendingDecisions {
    fn read(repo: &Repo) -> Result<Self, KnowledgeError> {
        let mut pending = Self {
            entries: Vec::new(),
            records: std::collections::HashMap::new(),
        };
        pending.refresh(repo)?;
        Ok(pending)
    }

    /// Re-list the namespace and decode anything not already decoded.
    fn refresh(&mut self, repo: &Repo) -> Result<(), KnowledgeError> {
        self.entries.clear();
        for (name, commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
            let Some(operation_id) = refs::operation_of(&name, "batch") else {
                continue;
            };
            if let std::collections::hash_map::Entry::Vacant(slot) = self.records.entry(commit) {
                let record = batch::read_record(repo, commit).map_err(|error| {
                    KnowledgeError::ProviderFailed(format!("batch record {name}: {error}"))
                })?;
                slot.insert(record);
            }
            self.entries.push((operation_id, commit));
        }
        Ok(())
    }

    fn record(&self, commit: &gix::hash::ObjectId) -> &BatchRecord {
        self.records
            .get(commit)
            .expect("every listed commit was decoded")
    }

    fn entries(&self) -> impl Iterator<Item = (&refs::OperationId, &gix::hash::ObjectId)> {
        self.entries
            .iter()
            .map(|(operation, commit)| (operation, commit))
    }

    /// The record for `operation_id`'s decision ref, decoded through the cache.
    ///
    /// `NotFound` means **no decision ref**; a ref whose object is unreadable is `ProviderFailed`
    /// (the reader owns that distinction).
    fn record_for(
        &mut self,
        repo: &Repo,
        operation: &refs::OperationId,
    ) -> Result<&BatchRecord, KnowledgeError> {
        let name = refs::batch_of(operation)?;
        let commit = repo
            .read_ref(&name)?
            .ok_or_else(|| KnowledgeError::NotFound(format!("batch {}", operation.key())))?;
        if let std::collections::hash_map::Entry::Vacant(slot) = self.records.entry(commit) {
            let record = batch::read_record(repo, commit).map_err(|error| {
                KnowledgeError::ProviderFailed(format!("batch record {name}: {error}"))
            })?;
            slot.insert(record);
        }
        Ok(self
            .records
            .get(&commit)
            .expect("just inserted or already present"))
    }

    /// Peers of `operation_id` on `attempt`, from the current listing without re-listing.
    fn peers_from_listing(
        &self,
        attempt: &str,
        operation: &refs::OperationId,
    ) -> Vec<refs::OperationId> {
        self.entries
            .iter()
            .filter(|(candidate, commit)| {
                *candidate != *operation && self.record(commit).attempt == attempt
            })
            .map(|(candidate, _)| candidate.clone())
            .collect()
    }

    /// Every candidate commit named by a peer of `operation_id` on `attempt`, from the current
    /// listing.
    fn shared_from_listing(
        &self,
        attempt: &str,
        operation: &refs::OperationId,
    ) -> Result<std::collections::BTreeSet<gix::hash::ObjectId>, KnowledgeError> {
        let mut shared = std::collections::BTreeSet::new();
        for (candidate, commit) in &self.entries {
            if candidate == operation || self.record(commit).attempt != attempt {
                continue;
            }
            for target in &self.record(commit).targets {
                let named =
                    gix::hash::ObjectId::from_hex(target.commit.as_bytes()).map_err(|_| {
                        KnowledgeError::ProviderFailed(format!(
                            "batch record for {} names a malformed candidate id: {}",
                            candidate.key(),
                            target.commit
                        ))
                    })?;
                shared.insert(named);
            }
        }
        Ok(shared)
    }
}

/// `settled_outcome`: the retained settlement record for `operation_id`, if any.
pub fn settled_outcome(
    repo: &Repo,
    operation: &refs::OperationId,
) -> Result<Option<SettledRecord>, KnowledgeError> {
    let name = refs::settled_of(operation)?;
    let Some(commit) = repo.read_ref(&name)? else {
        return Ok(None);
    };
    let bytes = objects::read_record_bytes(&repo.local(), &name, commit)?;
    let record: SettledRecord = serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("settled record {}: {error}", operation.key()))
    })?;
    Ok(Some(record))
}

/// Settle one decided operation.
///
/// `Ok(None)` has exactly two causes, and neither is an error:
///
/// - **Nothing to settle.** No decision ref and no settled record: the id was never decided
///   under this operation (or its decision ref has already been deleted with its outcome
///   durable, in which case `Ok(Some(record))` is returned instead). Nothing was read that
///   could be settled and nothing was written.
/// - **Aborted on a busy target.** A target's head compare-and-swap stayed `RefBusy` through
///   the retry budget. **That is not "wrote nothing"**: targets before the busy one may already
///   have advanced their heads, and those advances stand — the CAS applied and cannot be rolled
///   back. What the abort guarantees is that **no settled record and no revocation were written
///   and no credential was swept**, so the pass is retryable and the batch stays decided for
///   the next one.
///
/// Test-only: the provider reaches settlement through `settle_pending` and `recover`, so this
/// one-operation entry exists for the tests that drive it directly.
#[cfg(test)]
pub fn settle(
    repo: &Repo,
    operation: &refs::OperationId,
    batch_commit: gix::hash::ObjectId,
) -> Result<Option<SettledRecord>, KnowledgeError> {
    let mut pending = PendingDecisions::read(repo)?;
    settle_with(repo, &mut pending, operation, batch_commit)
}

/// [`settle`] against a caller's snapshot of the pending decisions.
fn settle_with(
    repo: &Repo,
    pending: &mut PendingDecisions,
    operation: &refs::OperationId,
    batch_commit: gix::hash::ObjectId,
) -> Result<Option<SettledRecord>, KnowledgeError> {
    // An already-settled operation is terminal: complete the cleanup in the replay order
    // and write nothing.
    if let Some(record) = settled_outcome(repo, operation)? {
        let _fence = stage::Fence::acquire(repo, &record.attempt)?;
        complete_settled(repo, pending, &record, operation, batch_commit)?;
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
    // A test can park here — before the probe — so a settler that finishes the whole operation
    // in this window exercises the absent-batch path rather than the in-fence one.
    #[cfg(test)]
    stage::gate::wait(&format!("settle-pre-probe:{}", operation.key()));

    let probe_attempt = match pending.record_for(repo, operation) {
        Ok(record) => record.attempt.clone(),
        Err(KnowledgeError::NotFound(_)) => match settled_outcome(repo, operation)? {
            Some(record) => {
                let _fence = stage::Fence::acquire(repo, &record.attempt)?;
                complete_settled(repo, pending, &record, operation, batch_commit)?;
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
    stage::gate::wait(&format!("settle-probe:{}", probe_attempt));

    // A test can park here — before the fence — so a peer can register its decision in the window
    // between this pass's snapshot and this settlement's ownership check. Anything written in that
    // window is visible to the re-list under the fence.
    #[cfg(test)]
    stage::gate::wait(&ownership_gate_key(repo, &operation.key()));

    // The attempt fence covers the roll-forward and the whole cleanup. Without it a
    // `stage` that passed its own in-fence liveness check could create a staging ref
    // after the sweep, leaving a credential on a revoked attempt.
    let _fence = stage::Fence::acquire(repo, &probe_attempt)?;

    // Re-read under the fence. Two things can have changed while the lock was being taken:
    // a concurrent settler may have finished this operation (its settled record is
    // terminal, and `complete_settled` finishes any leftover cleanup), or the decision ref
    // may have gone with nothing settled, which means this pass has nothing to do.
    if let Some(record) = settled_outcome(repo, operation)? {
        complete_settled(repo, pending, &record, operation, batch_commit)?;
        return Ok(Some(record));
    }
    let record = match repo.read_ref(&refs::batch_of(operation)?)? {
        Some(_) => pending.record_for(repo, operation)?,
        None => return Ok(None),
    };
    if record.attempt != probe_attempt {
        // The decision changed owner under us, which this store never writes: the batch
        // ref is created once and deleted once.
        return Err(KnowledgeError::ProviderFailed(format!(
            "batch record {} changed attempts under the fence",
            operation.key()
        )));
    }

    // Step 1: roll forward every target, in input order.
    //
    // A later target that stays `RefBusy` aborts the pass. The amended contract says exactly
    // what that leaves: no settlement artefact — no settled record, no revocation, no staging
    // sweep, no decision delete — and every target keeps its credential, so the pass is
    // retryable. Targets *before* the busy one may already have advanced their heads, and those
    // swaps stand; rolling them back is impossible once the CAS has applied, and pretending a
    // preflight could make sequential swaps atomic is the same false advertisement the
    // capability answer refuses.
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
            &target.commit,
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
        operation_id: operation.key(),
        attempt: record.attempt.clone(),
        state,
        outcomes,
    };

    // Step 2: the durable outcome, before any credential is touched.
    write_settled(repo, &record, operation)?;

    // A test can stop the producer between the outcome and the cleanup — the crash window the
    // ordering exists for. It asserts the settled record is already durable while every
    // credential is still present, which is what a fixture calling `write_settled` itself could
    // not show: that fixture would describe a state production might never reach.
    //
    // The gate also detects a reordered producer the only way a test can: cleanup-before-outcome
    // never reaches it. The failure then names the wait, not the durability assertion, because a
    // reordered pass has already destroyed the state the assertion is about — there is nothing
    // left to inspect.
    #[cfg(test)]
    stage::gate::wait(&format!("settle-after-outcome:{}", record.operation_id));

    // Steps 3–5.
    revoke_then_clean(repo, pending, &record, operation, batch_commit)?;
    Ok(Some(record))
}

/// Settlement steps 3 to 5, in order, for one settled record.
///
/// The caller holds the attempt fence from before step 2's neighbours: this whole
/// sequence and the roll-forward are one critical section, so no `stage` can slip a
/// credential in between the revoke and the sweep.
#[cfg(test)]
pub(crate) fn ownership_gate_key(repo: &Repo, operation_id: &str) -> String {
    format!("settle-ownership:{}:{operation_id}", repo.path().display())
}

fn revoke_then_clean(
    repo: &Repo,
    pending: &mut PendingDecisions,
    record: &SettledRecord,
    operation: &refs::OperationId,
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
    // Ownership is decided from the namespace as it is **now**, under the attempt fence: a batch
    // writer creates its decision ref while holding the same fence, so any decision that will
    // exist is already visible here. The pass snapshot was taken before the fence and can miss a
    // peer that decided in between, which is the last-owner race.
    let last_owner = attempt_ownership(repo, pending, &record.attempt, operation)?;

    // Step 3: the marker, live → revoked.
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

    // Step 4: the staging refs this settlement owns.
    if last_owner {
        stage::sweep_staging(repo, &record.attempt)?;
    } else {
        let shared = shared_candidates(pending, &record.attempt, operation)?;
        sweep_targets(repo, record, &shared)?;
    }

    // Step 5: the decision ref, compared against the record it was created with. An
    // absent ref is already the end state, so it is not an error and not an edit.
    let name = refs::batch_of(operation)?;
    if repo.read_ref(&name)?.is_none() {
        return Ok(());
    }
    match repo.cas_delete(&name, batch_commit)? {
        Cas::Applied | Cas::Refused(Precondition::Mismatch | Precondition::Missing) => Ok(()),
        Cas::Refused(other) => Err(stage::busy(other)),
    }
}

/// Recovery's order for an operation that already has a settled record, which is not the
/// settlement order: sweep the staging set, revoke a still-live attempt, then delete a
/// surviving batch ref.
///
/// The difference is deliberate. A replay must leave a discoverable artefact at every
/// interruption point, so the marker is revoked before the decision ref disappears: a
/// failure part-way leaves either the ref (replayed next pass) or the revoked marker (whose
/// staging the sweep phase removes). Normal settlement revokes first because the outcome is
/// already durable and the credentials must not outlive it.
fn complete_settled(
    repo: &Repo,
    pending: &mut PendingDecisions,
    record: &SettledRecord,
    operation: &refs::OperationId,
    batch_commit: gix::hash::ObjectId,
) -> Result<(), KnowledgeError> {
    // The replay order, as the spec fixes it: **sweep → revoke → delete the decision**.
    //
    // The last owner sweeps the attempt's *whole* staging set, not just this record's targets:
    // a credential staged for an operation that never decided belongs to no record and must
    // not outlive the revoke. A non-last owner sweeps only its own targets, because the peer's
    // candidates are still needed.
    //
    // The revoke precedes the decision delete, now part of the spec: an interruption must
    // always leave a discoverable artefact. Revoking first means a crash leaves either the
    // decision ref, which phase 1 replays, or the revoked marker, whose staging phase 3 sweeps —
    // never a live attempt with no evidence at all.
    //
    // Sweeping the *whole* attempt for the last owner is what makes the phase-3 sweep afterwards
    // a no-op instead of the only sweep.
    // Same rule as `revoke_then_clean`: the ownership decision re-lists under this call's fence,
    // and **one** listing answers both questions — a second refresh would add neither visibility
    // nor a decode.
    let last_owner = attempt_ownership(repo, pending, &record.attempt, operation)?;

    if last_owner {
        stage::sweep_staging(repo, &record.attempt)?;
    } else {
        let shared = shared_candidates(pending, &record.attempt, operation)?;
        sweep_targets(repo, record, &shared)?;
    }

    // A test can interrupt the pass here — after the sweep, before the last-owner revoke —
    // which is the only window where the two orderings differ. It also shows whether the sweep
    // covered an unclaimed credential, which phase 3 would otherwise clean up invisibly.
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

    let name = refs::batch_of(operation)?;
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
fn sweep_targets(
    repo: &Repo,
    record: &SettledRecord,
    shared: &std::collections::BTreeSet<gix::hash::ObjectId>,
) -> Result<(), KnowledgeError> {
    // `shared` comes from the attempt's one ownership scan: a commit another pending decision
    // names is not this settlement's to remove, even when this record lists it.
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

/// What an attempt's other pending decisions are, from one scan of the pending namespace.
///
/// Superseded by `PendingDecisions` for settlement, but kept because the ownership scan is a
/// question worth asking on its own — and it is what the malformed-id regression exercises.
#[cfg(test)]
pub(crate) struct AttemptPending {
    /// The operations other than the one being settled that this attempt has decided.
    pub(crate) operations: Vec<String>,
    /// Every candidate commit those peers name.
    pub(crate) shared: std::collections::BTreeSet<gix::hash::ObjectId>,
}

/// One attempt-scoped ownership view: every pending decision on `attempt` except `operation_id`.
///
/// Both questions settlement asks — "is this the last owner?" and "does a peer still name this
/// commit?" — are answered here from a single pass, so a settlement performs one scan of the
/// pending namespace rather than two.
///
/// **True attempt scoping needs an attempt-keyed record**, which the layout does not have: the
/// `batch/<op>` ref name carries the operation id only, and the record's `attempt` field is inside
/// the object. So a settlement must still *reach* each pending decision to learn whose it is; what
/// it need not do is decode a record twice or scan twice, and it does neither. What the scan is
/// bounded by is the undecided backlog (`batch/` holds only decisions awaiting settlement), not
/// lifetime history — a settled operation's ref is already gone. Making this O(this attempt's
/// decisions) would mean a decision ref keyed by attempt, a layout change the spec owns.
///
/// The caller holds the attempt fence, and a concurrent sibling decision still retains its
/// credentials because the scan reads the live refs, not a pre-fence snapshot.
#[cfg(test)]
fn attempt_pending(
    repo: &Repo,
    attempt: &str,
    operation: &refs::OperationId,
) -> Result<AttemptPending, KnowledgeError> {
    let mut pending = AttemptPending {
        operations: Vec::new(),
        shared: std::collections::BTreeSet::new(),
    };
    for (name, commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        let Some(candidate) = refs::operation_of(&name, "batch") else {
            continue;
        };
        if &candidate == operation {
            continue;
        }
        let peer = batch::read_record(repo, commit).map_err(|error| {
            KnowledgeError::ProviderFailed(format!("batch record {name}: {error}"))
        })?;
        if peer.attempt != attempt {
            continue;
        }
        for target in &peer.targets {
            // A candidate id the store cannot parse is a malformed record, and the ownership check
            // must not read it as "no shared commit" — that would sweep a credential the peer names.
            // Same discipline as the typed reader: fail closed at the boundary.
            let commit = gix::hash::ObjectId::from_hex(target.commit.as_bytes()).map_err(|_| {
                KnowledgeError::ProviderFailed(format!(
                    "batch record {name} names a malformed candidate id: {}",
                    target.commit
                ))
            })?;
            pending.shared.insert(commit);
        }
        pending.operations.push(candidate.key());
    }
    Ok(pending)
}

/// The attempt's other decisions and the candidate commits they name, from one listing of the
/// tenant's live `batch/` namespace taken under the caller's attempt fence.
///
/// The listing is authoritative and its cost is accepted (`write-entry-orchestration.md` §5.2):
/// a batch writer creates its decision ref while holding the same fence, so any decision that will
/// exist is already visible here, and a pass-start snapshot can miss a peer that decided in
/// between. An index cannot replace this read: its writes would have to be ordered against the
/// decision itself, and the measurement that decides whether another shape is needed is the
/// delivery record's catch-up and settlement-cost bucket (S12), not a guess made here (D34).
///
/// One listing answers both questions — "is this the last owner?" and "which commits does a peer
/// still name?" — so a settlement visits the tenant's decided-but-unsettled set once, linear in
/// that set per settlement.
/// Test-only tally of ownership listings, scoped per repository: another test's settlement in its
/// own repository must not move this test's count.
#[cfg(test)]
static OWNERSHIP_LISTINGS: std::sync::LazyLock<
    std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, usize>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::BTreeMap::new()));

#[cfg(test)]
fn note_ownership_listing(repo: &Repo) {
    let mut listings = OWNERSHIP_LISTINGS.lock().expect("ownership listing tally");
    *listings.entry(repo.path().to_path_buf()).or_insert(0) += 1;
}

fn attempt_ownership(
    repo: &Repo,
    pending: &mut PendingDecisions,
    attempt: &str,
    operation: &refs::OperationId,
) -> Result<bool, KnowledgeError> {
    #[cfg(test)]
    note_ownership_listing(repo);
    pending.refresh(repo)?;
    Ok(pending.peers_from_listing(attempt, operation).is_empty())
}

/// The candidates other operations share with this attempt, from the pending snapshot the
/// ownership question just refreshed.
///
/// Only a non-last owner needs them, so the decode — and its refusal on a malformed peer
/// record — stays out of the last-owner path, which reads no peer at all.
fn shared_candidates(
    pending: &PendingDecisions,
    attempt: &str,
    operation: &refs::OperationId,
) -> Result<std::collections::BTreeSet<gix::hash::ObjectId>, KnowledgeError> {
    pending.shared_from_listing(attempt, operation)
}

#[cfg(test)]
pub(crate) fn ownership_listings(repo: &Repo) -> usize {
    OWNERSHIP_LISTINGS
        .lock()
        .expect("ownership listing tally")
        .get(repo.path())
        .copied()
        .unwrap_or(0)
}

#[cfg(test)]
pub(crate) fn reset_ownership_listings(repo: &Repo) {
    OWNERSHIP_LISTINGS
        .lock()
        .expect("ownership listing tally")
        .remove(repo.path());
}

/// One step for one target: the same compare-and-swap a publish-time swap performs.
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
    // The fast path, and the only work a settled repository does: two listings. Every phase
    // below leaves work as a staging ref or a decision ref, so if both namespaces are empty there
    // is nothing to replay — no settled record is decoded, no attempt is read, no ref edit.
    //
    // A staging ref with no decision is legal (an undecided candidate) and does not mean there is
    // settled work: phase 1 is driven by the **pending decision list**, not by the settled
    // archive. That keeps a reopen proportional to outstanding decisions rather than to every
    // operation the store has ever run.
    let pending_staging = repo.list_refs(&format!("{}/staging/", refs::ROOT))?;
    let pending_batch = repo.list_refs(&format!("{}/batch/", refs::ROOT))?;
    if pending_staging.is_empty() && pending_batch.is_empty() {
        return Ok(());
    }

    // One decode per pending decision for the whole replay.
    let mut pending = PendingDecisions::read(repo)?;

    // 1. Settled operations that still have a decision ref complete their own settlement and are
    //    never re-decided. The scan is driven by **point reads of the residual `batch/` refs** — the
    //    namespace listing below plus one `settled/<op>` read each — not by traversing the retained
    //    settled archive: every interrupted settled operation keeps its decision ref,
    //    so the pending list is the complete candidate set and the archive is never enumerated.
    for (name, batch_commit) in &pending_batch {
        let Some(operation) = refs::operation_of(name, "batch") else {
            continue;
        };
        let Some(record) = settled_outcome(repo, &operation)? else {
            // Undecided or already rolled forward: phase 2 handles the decision.
            continue;
        };
        let _fence = stage::Fence::acquire(repo, &record.attempt)?;
        complete_settled(repo, &mut pending, &record, &operation, *batch_commit)?;
    }

    // 2. Decided, unsettled operations roll forward, through this pass's cache: one decode per
    //    record for the whole replay.
    settle_pending_with(repo, &mut pending)?;

    // 3. A revoked attempt's remaining staging refs belong to an interrupted discard. The
    //    authoritative marker read and the sweep both happen under the attempt fence, so two
    //    openers — or an opener and a `discard` — cannot race each other's deletes.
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
        let _fence = stage::Fence::acquire(repo, &attempt)?;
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
/// Test-only: production record reads all go through `PendingDecisions`'s cache, and this is the
/// uncached reader the tests use to assert what a fresh read of the namespace yields.
#[cfg(test)]
fn read_batch(repo: &Repo, operation_id: &str) -> Result<BatchRecord, KnowledgeError> {
    let operation = refs::OperationId::bare(operation_id)?;
    let commit = repo
        .read_ref(&refs::batch_of(&operation)?)?
        .ok_or_else(|| KnowledgeError::NotFound(format!("batch {operation_id}")))?;
    batch::read_record(repo, commit)
}

fn write_settled(
    repo: &Repo,
    record: &SettledRecord,
    operation: &refs::OperationId,
) -> Result<(), KnowledgeError> {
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
    match repo.cas_create(&refs::settled_of(operation)?, commit)? {
        Cas::Applied => Ok(()),
        // An identical record is the idempotent answer; a different one is corruption
        // of a terminal state, which this store never writes.
        Cas::Refused(Precondition::Exists) => match settled_outcome(repo, operation)? {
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

/// The persisted spelling of a terminal refusal, and `None` for the one that is not terminal.
fn terminal_reason(reason: UnpublishedReason) -> Option<&'static str> {
    match reason {
        UnpublishedReason::HeadMoved => Some("head_moved"),
        UnpublishedReason::NotFound => Some("not_found"),
        // Not terminal, so never persisted; settlement aborts first.
        UnpublishedReason::RefBusy => None,
    }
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
            // Only a terminal refusal reaches a record: the settlement pass aborts on `RefBusy`
            // before writing anything, because that answer is never terminal. The `Option` is what
            // the record schema uses for "no terminal reason", and a retryable one must never be
            // spelled into it.
            reason: terminal_reason(reason).map(str::to_owned),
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
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{
        AttemptCredential, DocumentRef, DocumentStore, LineageBinding, LineageKind, LineageRecord,
        PublishOutcome, StageRequest, StagedCandidate,
    };

    use super::super::GitDocumentStore;
    use super::*;

    fn op(id: &str) -> refs::OperationId {
        refs::OperationId::bare(id).expect("operation id")
    }

    fn keys(operations: &[refs::OperationId]) -> Vec<String> {
        operations.iter().map(refs::OperationId::key).collect()
    }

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
                kind: LineageKind::Rename,
                target: None,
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
            .read_ref(&crate::knowledge::store::refs::batch("op-ac9").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(store.settled_outcome(&op("op-ac9")).expect("read"), None);

        let settled = store.settle_pending().expect("settle");
        assert_eq!(keys(&settled), vec!["op-ac9".to_owned()]);
        let record = store
            .settled_outcome(&op("op-ac9"))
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
            .read_ref(&crate::knowledge::store::refs::batch("op-ac9").expect("ref"))
            .expect("read")
            .is_none());
        assert!(store
            .repo()
            .list_refs(&crate::knowledge::store::stage::staging_prefix(&attempt.0).expect("prefix"))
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
            reopened.settled_outcome(&op("op-ac9")).expect("read"),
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
        // The input order is deliberately the reverse of address order, so the ordered-target
        // assertion below is discriminating: a store that sorted its targets by address, or
        // rebuilt the list from a set, would fail it.
        let first = entry("ac14-z");
        let second = entry("ac14-a");
        let a = stage_one(&store, &attempt, &first, None, b"# A14\n").await;
        let b = stage_one(&store, &attempt, &second, None, b"# B14\n").await;
        store
            .publish_batch("op-ac14", &attempt, &[a.clone(), b.clone()], None, false)
            .await
            .expect("decide");

        // Simulate the crash window between the decision ref and step 11: both heads rolled back
        // so the replay has real work, every credential intact.
        for document in [&first, &second] {
            let name = crate::knowledge::store::refs::document_head(document).expect("ref");
            if let Some(head) = store.repo().read_ref(&name).expect("read") {
                store.repo().cas_delete(&name, head).expect("unpublish");
            }
        }
        assert_eq!(store.settled_outcome(&op("op-ac14")).expect("read"), None);
        drop(store);

        // A fresh **raw** handle decodes the pending payload before any replay — the record is
        // readable through a new process, not only through the handle that wrote it. `open_raw`
        // is the constructor that does not replay, so the payload is still pending here.
        let pending_handle = GitDocumentStore::open_raw(dir.path()).expect("fresh handle");
        let pending = super::read_batch(pending_handle.repo(), "op-ac14").expect("pending record");
        assert_eq!(pending.attempt, attempt.0);
        assert_eq!(
            pending.targets.len(),
            2,
            "a multi-target decision keeps every target, in input order"
        );
        // Every persisted field of every target, in input order.
        assert_eq!(pending.targets[0].collection, first.collection);
        assert_eq!(pending.targets[0].entry_id, first.entry_id);
        assert_eq!(pending.targets[0].version, 1);
        assert_eq!(pending.targets[0].commit, a.commit.0);
        assert_eq!(pending.targets[0].expected_parent, None);
        assert_eq!(pending.targets[1].collection, second.collection);
        assert_eq!(pending.targets[1].entry_id, second.entry_id);
        assert_eq!(pending.targets[1].version, 1);
        assert_eq!(pending.targets[1].commit, b.commit.0);
        assert_eq!(pending.targets[1].expected_parent, None);
        drop(pending_handle);

        // `open` then replays it to completion.
        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");
        let record = reopened
            .settled_outcome(&op("op-ac14"))
            .expect("read")
            .expect("settled after replay");
        assert_eq!(record.state, SettledState::Committed);
        for document in [&first, &second] {
            assert_eq!(
                reopened
                    .head(document)
                    .await
                    .expect("head")
                    .map(|head| head.version),
                Some(1),
                "recovery rolled every head forward"
            );
        }
        assert!(reopened
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-ac14").expect("ref"))
            .expect("read")
            .is_none());
        assert_eq!(
            record.outcome("op-ac14").outcomes,
            vec![
                PublishOutcome::Published {
                    document: first,
                    version: 1,
                    commit: a.commit.clone(),
                },
                PublishOutcome::Published {
                    document: second,
                    version: 1,
                    commit: b.commit.clone(),
                },
            ],
            "one outcome per target, in input order"
        );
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
        assert_eq!(keys(&first), vec!["op-idempotent".to_owned()]);
        let settled = store
            .settled_outcome(&op("op-idempotent"))
            .expect("read")
            .expect("record");

        let second = store.settle_pending().expect("settle again");
        assert!(second.is_empty(), "nothing is pending a second time");
        assert_eq!(
            store.settled_outcome(&op("op-idempotent")).expect("read"),
            Some(settled.clone())
        );
        super::recover(store.repo()).expect("recover");
        assert_eq!(
            store.settled_outcome(&op("op-idempotent")).expect("read"),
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
            .read_ref(&crate::knowledge::store::refs::batch("op-refused").expect("ref"))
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
            let operation = if reversed {
                "op-mutual-r"
            } else {
                "op-mutual-l"
            };

            // Two *existing* documents, each at v1 with its own sections, so the move changes
            // live documents rather than creating a pair of roots.
            let left = entry(&format!("mutual-left-{reversed}"));
            let right = entry(&format!("mutual-right-{reversed}"));
            for (document, body) in [
                (
                    &left,
                    b"# Left\n\n## Alpha {#alpha kind=note}\n\nleft alpha\n".as_slice(),
                ),
                (
                    &right,
                    b"# Right\n\n## Beta {#beta kind=note}\n\nright beta\n".as_slice(),
                ),
            ] {
                let seed = stage_one(&store, &attempt, document, None, body).await;
                store.publish(&attempt, &seed).await.expect("seed v1");
            }

            // v2 of each moves a section to the other, so every candidate already has a parent
            // and the lineage names both directions.
            let left_v2 = stage_one(
                &store,
                &attempt,
                &left,
                Some(1),
                b"# Left\n\n## Gamma {#gamma kind=note}\n\nfrom right\n",
            )
            .await;
            let right_v2 = stage_one(
                &store,
                &attempt,
                &right,
                Some(1),
                b"# Right\n\n## Delta {#delta kind=note}\n\nfrom left\n",
            )
            .await;

            let pairing = LineageRecord {
                operation_id: operation.to_owned(),
                bindings: vec![
                    LineageBinding {
                        document: left.clone(),
                        from_section: "alpha".to_owned(),
                        to_section: "delta".to_owned(),
                        kind: LineageKind::Move,
                        target: Some(right.clone()),
                    },
                    LineageBinding {
                        document: right.clone(),
                        from_section: "beta".to_owned(),
                        to_section: "gamma".to_owned(),
                        kind: LineageKind::Move,
                        target: Some(left.clone()),
                    },
                ],
            };
            let pair = if reversed {
                vec![right_v2.clone(), left_v2.clone()]
            } else {
                vec![left_v2.clone(), right_v2.clone()]
            };
            let outcome = store
                .publish_batch(operation, &attempt, &pair, Some(&pairing), false)
                .await
                .expect("decide");
            assert!(outcome.is_committed());
            assert_eq!(
                outcome.outcomes,
                vec![
                    PublishOutcome::Published {
                        document: pair[0].document.clone(),
                        version: 2,
                        commit: pair[0].commit.clone(),
                    },
                    PublishOutcome::Published {
                        document: pair[1].document.clone(),
                        version: 2,
                        commit: pair[1].commit.clone(),
                    },
                ],
                "one outcome per candidate, in input order"
            );

            // Both documents advanced v1 -> v2, and each new head is a child of its own v1.
            for candidate in [&left_v2, &right_v2] {
                let name =
                    crate::knowledge::store::refs::document_head(&candidate.document).expect("ref");
                let head = store.repo().read_ref(&name).expect("read").expect("head");
                assert_eq!(head.to_string(), candidate.commit.0);
                let parent = objects::first_parent(&store.repo().local(), head)
                    .expect("parent")
                    .expect("v2 has a parent");
                assert_eq!(
                    store
                        .repo()
                        .local()
                        .find_commit(parent)
                        .expect("commit")
                        .parent_ids()
                        .count(),
                    0,
                    "that parent is the v1 root, so this was a real move onto existing history"
                );
            }

            // The pairing is durable both directions and survives settlement.
            store.settle_pending().expect("settle");
            assert_eq!(
                store.lineage(operation).await.expect("lineage"),
                Some(pairing.clone()),
                "both directions of a mutual move are retained"
            );
            let settled = store
                .settled_outcome(&op(operation))
                .expect("read")
                .expect("record");
            assert_eq!(settled.outcomes.len(), 2);
            assert!(settled.outcomes.iter().all(|outcome| outcome.published));

            // No commit names the other document's candidate: the pairing lives in the record.
            for candidate in [&left_v2, &right_v2] {
                let commit = candidate
                    .commit
                    .0
                    .parse::<gix::hash::ObjectId>()
                    .expect("object id");
                let message = store
                    .repo()
                    .local()
                    .find_commit(commit)
                    .expect("commit")
                    .message_raw()
                    .expect("message")
                    .to_vec();
                let message = String::from_utf8(message).expect("utf-8");
                for other in [&left_v2, &right_v2] {
                    if other.commit.0 != candidate.commit.0 {
                        assert!(!message.contains(&other.commit.0));
                    }
                }
            }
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
        // The interruption is produced by *production* `settle`: a gate parks it between the
        // durable outcome and the cleanup. The fixture therefore describes a state the producer
        // really reaches, and moving production cleanup before `write_settled` would make the
        // test fail — which a fixture that called `write_settled` itself could not do.
        let (dir, store) = store().await;
        let store = std::sync::Arc::new(store);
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
        let operation_id = "op-interrupted";

        let gate = crate::knowledge::store::stage::gate::arm(&format!(
            "settle-after-outcome:{operation_id}"
        ));
        let producing = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || store.settle_pending())
        };
        gate.arrived().expect("the producer wrote the outcome");

        // The durable outcome exists and every credential is still present: the ordering.
        let record = store
            .settled_outcome(&op(operation_id))
            .expect("read")
            .expect("the outcome is durable before cleanup");
        assert_eq!(
            store
                .repo()
                .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
                .expect("listing")
                .len(),
            1,
            "the credential outlives the durable outcome, which is the order being pinned"
        );
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live)
        );
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch(operation_id).expect("ref"))
            .expect("read")
            .is_some());

        // The durable record's identity at the interruption point, before any cleanup ran.
        let interrupted_commit = store
            .repo()
            .read_ref(&crate::knowledge::store::refs::settled(operation_id).expect("ref"))
            .expect("read")
            .expect("settled ref");

        // Abandon the pass where it is parked: the producer never completes, which is the crash.
        // Its gate is dropped without release, so the parked wait fails and the thread ends.
        drop(gate);
        drop(producing);
        drop(store);

        // A fresh handle replays the interrupted state to completion.
        let reopened = GitDocumentStore::open(dir.path()).expect("reopen");

        assert_eq!(
            reopened.settled_outcome(&op(operation_id)).expect("read"),
            Some(record)
        );
        assert_eq!(
            reopened
                .repo()
                .read_ref(&crate::knowledge::store::refs::settled(operation_id).expect("ref"))
                .expect("read"),
            Some(interrupted_commit),
            "recovery adopted the durable record written before the interruption"
        );
        assert_eq!(
            stage::state(reopened.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
        assert!(reopened
            .repo()
            .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
        assert!(
            reopened
                .repo()
                .read_ref(&crate::knowledge::store::refs::batch(operation_id).expect("ref"))
                .expect("read")
                .is_none(),
            "recovery deleted the decision ref once the outcome and the marker were durable"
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
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let head = store.repo().read_ref(&name).expect("read").expect("head");
        store.repo().cas_delete(&name, head).expect("unpublish");
        drop(store);

        // A diagnostic handle neither replays nor settles.
        let raw = GitDocumentStore::open_raw(dir.path()).expect("raw handle");
        assert_eq!(
            raw.settled_outcome(&op("op-transparent")).expect("read"),
            None
        );
        assert_eq!(raw.head(&document).await.expect("head"), None);
        assert!(raw
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-transparent").expect("ref"))
            .expect("read")
            .is_some());
        drop(raw);

        // `open` does, with no extra call.
        let opened = GitDocumentStore::open(dir.path()).expect("open");
        assert!(opened
            .settled_outcome(&op("op-transparent"))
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
            .read_ref(&crate::knowledge::store::refs::batch("op-transparent").expect("ref"))
            .expect("read")
            .is_none());
    }

    /// D34: the ownership check is the fenced `batch/` listing, and its shape is pinned here so it
    /// cannot silently become an index again. One settlement visits the namespace once; the cost is
    /// linear in the tenant's decided-but-unsettled set and is measured at S12, not guessed.
    #[tokio::test]
    async fn each_settlement_re_reads_the_batch_namespace_once() {
        let (_dir, store) = store().await;
        const DECISIONS: usize = 4;
        for index in 0..DECISIONS {
            let attempt = store.begin_attempt().await.expect("attempt");
            let document = entry(&format!("independent-{index}"));
            let candidate = stage_one(&store, &attempt, &document, None, b"# I\n").await;
            store
                .publish_batch(
                    &format!("op-independent-{index}"),
                    &attempt,
                    &[candidate],
                    None,
                    false,
                )
                .await
                .expect("decide");
        }
        reset_ownership_listings(store.repo());
        let settled = store.settle_pending().expect("settlement");
        assert_eq!(settled.len(), DECISIONS);
        assert!(store.pending_batches().expect("pending").is_empty());
        assert_eq!(
            ownership_listings(store.repo()),
            DECISIONS,
            "every settlement re-lists the namespace once for its ownership answer"
        );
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
        let handle = crate::knowledge::store::stage::gate::arm(&format!(
            "in-fence-stage:{}",
            stage_attempt.0
        ));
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
            store
                .settled_outcome(&op("op-fenced-settle"))
                .expect("read"),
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
        assert_eq!(keys(&settled), vec!["op-fenced-settle".to_owned()]);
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
                    .settled_outcome(&op(operation))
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
            .read_ref(&crate::knowledge::store::refs::batch("op-strand-1").expect("ref"))
            .expect("read")
            .expect("decision");
        super::settle(
            store.repo(),
            &refs::OperationId::bare("op-strand-1").expect("operation id"),
            batch_commit,
        )
        .expect("settle the first")
        .expect("settled");

        // The second decision's credential and decision ref are untouched, and the
        // attempt is still live because a decision still holds it.
        let commit: gix::hash::ObjectId = b.commit.0.parse().expect("object id");
        assert_eq!(
            store
                .repo()
                .read_ref(&crate::knowledge::store::refs::staging(&attempt.0, commit).expect("ref"))
                .expect("read"),
            Some(commit),
            "a sibling decision keeps its credential"
        );
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-strand-2").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "the attempt still carries a decided operation"
        );

        // Its own settlement then publishes it.
        assert_eq!(
            keys(&store.settle_pending().expect("settle the second")),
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

        // Both targets are unpublished before the pass: settlement itself must advance the
        // first head, which is the contract being demonstrated. Roll both documents back, then
        // hold the second one's ref lock past the retry budget.
        for document in [&first, &second] {
            let name = crate::knowledge::store::refs::document_head(document).expect("ref");
            if let Some(head) = store.repo().read_ref(&name).expect("read") {
                store.repo().cas_delete(&name, head).expect("unpublish");
            }
        }
        assert_eq!(store.head(&first).await.expect("head"), None);
        assert_eq!(store.head(&second).await.expect("head"), None);

        let name = crate::knowledge::store::refs::document_head(&second).expect("ref");
        let lock = dir.path().join(format!("{name}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held").expect("lock");

        // The first target publishes during the pass; the second stays busy.
        assert_eq!(
            keys(&store.settle_pending().expect("settle pass")),
            Vec::<String>::new()
        );
        assert_eq!(
            store
                .head(&first)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1),
            "settlement itself advanced the earlier target, and that advance stands"
        );
        assert_eq!(
            store
                .settled_outcome(&op("op-busy-boundary"))
                .expect("read"),
            None
        );
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-busy-boundary").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "no credential is removed by an aborted pass"
        );
        // Both credentials survive: the abort writes no terminal state and sweeps nothing, so
        // the published target's credential and the busy target's credential are both still
        // resolvable — the narrower contract, stated exactly.
        let staging = store
            .repo()
            .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing");
        assert_eq!(
            staging.len(),
            2,
            "an aborted pass keeps both targets' credentials: {staging:?}"
        );
        for candidate in [&a, &b] {
            assert!(
                staging.iter().any(|(_, target)| {
                    *target
                        == candidate
                            .commit
                            .0
                            .parse::<gix::hash::ObjectId>()
                            .expect("object id")
                }),
                "credential {} must survive the aborted pass",
                candidate.commit.0
            );
        }

        // The retry finishes once the lock is gone.
        std::fs::remove_file(&lock).expect("release");
        assert_eq!(
            keys(&store.settle_pending().expect("retry")),
            vec!["op-busy-boundary".to_owned()]
        );
        assert_eq!(
            store
                .settled_outcome(&op("op-busy-boundary"))
                .expect("read")
                .expect("record")
                .state,
            SettledState::Committed
        );
    }

    /// A settled repository reopens without touching the store.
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
            .settled_outcome(&op("op-idle"))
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
            reopened.settled_outcome(&op("op-idle")).expect("read"),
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
    /// settled record, not `NotFound` — in either window.
    ///
    /// Settlement can be overtaken before the probe (the decision is already gone when the call
    /// starts) or after the probe but before the fence (it disappears while the call waits).
    /// Both must re-read, find the settled record, and answer idempotently rather than
    /// propagating `NotFound` out of `open()`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_settle_that_lost_its_decision_ref_returns_the_settled_record() {
        for window in ["pre-probe", "post-probe"] {
            let (_dir, store) = store().await;
            let store = std::sync::Arc::new(store);
            let attempt = store.begin_attempt().await.expect("attempt");
            let document = entry(&format!("racing-{window}"));
            let operation = format!("op-racing-{window}");
            let candidate = stage_one(&store, &attempt, &document, None, b"# R\n").await;
            store
                .publish_batch(
                    &operation,
                    &attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    false,
                )
                .await
                .expect("decide");
            let batch_commit = store
                .repo()
                .read_ref(&crate::knowledge::store::refs::batch(&operation).expect("ref"))
                .expect("read")
                .expect("decision");

            // The pre-probe gate keys on the operation id (the probe has not read the attempt
            // yet); the post-probe gate keys on the attempt.
            let key = if window == "pre-probe" {
                format!("settle-pre-probe:{operation}")
            } else {
                format!("settle-probe:{}", attempt.0)
            };
            let gate = crate::knowledge::store::stage::gate::arm(&key);
            let losing = {
                let store = std::sync::Arc::clone(&store);
                let operation = operation.clone();
                std::thread::spawn(move || {
                    super::settle(
                        store.repo(),
                        &refs::OperationId::bare(&operation).expect("operation id"),
                        batch_commit,
                    )
                })
            };
            gate.arrived().expect("the losing settle reached its gate");

            // A second settle finishes the operation while the first is parked.
            store.settle_pending().expect("the winner settles");
            assert!(store
                .repo()
                .read_ref(&crate::knowledge::store::refs::batch(&operation).expect("ref"))
                .expect("read")
                .is_none());
            gate.release();

            assert_eq!(
                losing
                    .join()
                    .expect("thread")
                    .expect("a vanished decision is not an error")
                    .map(|record| record.state),
                Some(SettledState::Committed),
                "the {window} window must answer with the settled record"
            );
        }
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

        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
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
                .read_ref(&crate::knowledge::store::refs::batch(operation).expect("ref"))
                .expect("read")
                .is_some());
        }

        // Release the lock, then settle the first operation *by name* while the second stays
        // decided. Both now have a current parent, so the first's roll-forward publishes and
        // its cleanup runs; the second must keep its credential for its own pass.
        std::fs::remove_file(&lock).expect("release");
        let batch_commit = impatient
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-shared-1").expect("ref"))
            .expect("read")
            .expect("decision");
        assert_eq!(
            super::settle(
                impatient.repo(),
                &refs::OperationId::bare("op-shared-1").expect("operation id"),
                batch_commit,
            )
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
                .read_ref(&crate::knowledge::store::refs::staging(&attempt.0, commit).expect("ref"))
                .expect("read"),
            Some(commit),
            "a peer decision still needs this credential"
        );
        assert!(impatient
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-shared-2").expect("ref"))
            .expect("read")
            .is_some());
        assert_eq!(
            stage::state(impatient.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live)
        );

        // The peer settles on the next pass.
        assert_eq!(
            keys(&impatient.settle_pending().expect("settle peer")),
            vec!["op-shared-2".to_owned()]
        );
        assert_eq!(
            stage::state(impatient.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
    }

    /// The replay order leaves recoverable work at every interruption point.
    ///
    /// The fixture reproduces the state just before the decision delete: the operation is
    /// settled, the staging set is swept, the marker is revoked, and the decision ref has not
    /// been deleted. That state is invisible to the fast path (no staging ref), so what makes
    /// it recoverable is exactly the ordering under test — deleting the decision before the
    /// revoke would have left the attempt live with nothing to find.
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
            .read_ref(&crate::knowledge::store::refs::batch("op-strand").expect("ref"))
            .expect("read")
            .expect("decision");
        store.settle_pending().expect("settle");
        let settled = store
            .settled_outcome(&op("op-strand"))
            .expect("read")
            .expect("record");

        // Restore the real decision ref and make the marker live again: this is the state just
        // before recovery's last-owner revoke, where the two orderings start to differ.
        store
            .repo()
            .cas_create(
                &crate::knowledge::store::refs::batch("op-strand").expect("ref"),
                recorded_batch,
            )
            .expect("restore the real decision ref");
        let sentinels = store.repo().sentinels();
        store
            .repo()
            .cas_advance(
                &crate::knowledge::store::refs::attempt(&attempt.0).expect("ref"),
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
        let gate = crate::knowledge::store::stage::gate::arm("replay-before-revoke:op-strand");
        let replay = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || super::recover(store.repo()))
        };
        gate.arrived()
            .expect("the replay reached the pre-revoke boundary");
        assert!(
            store
                .repo()
                .read_ref(&crate::knowledge::store::refs::batch("op-strand").expect("ref"))
                .expect("read")
                .is_some(),
            "the decision ref survives to this point, which is what a crash here leaves behind"
        );
        gate.release();
        replay.join().expect("replay thread").expect("recover");
        assert_eq!(
            store.settled_outcome(&op("op-strand")).expect("read"),
            Some(settled)
        );
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-strand").expect("ref"))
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
            .read_ref(&crate::knowledge::store::refs::batch("op-orphaned").expect("ref"))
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
                .read_ref(&crate::knowledge::store::refs::batch("op-orphaned").expect("ref"))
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
            super::settle(
                store.repo(),
                &refs::OperationId::bare("op-orphaned").expect("operation id"),
                batch_commit,
            ),
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
        // A genuinely undecided id answers `Ok(None)` — the distinction the branch exists for. The
        // pass first reads the pending namespace, so this must be asked before the corrupt record is
        // introduced; here the corrupt record is still present, and settlement correctly refuses the
        // whole pass rather than proceeding with a namespace it cannot interpret.
        assert!(
            matches!(
                super::settle(
                    store.repo(),
                    &refs::OperationId::bare("op-never-decided").expect("operation id"),
                    batch_commit,
                ),
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
            ),
            "a pass over an uninterpretable namespace refuses rather than skipping the record"
        );
    }

    /// The replay path's last-owner sweep covers the whole attempt before the revoke.
    ///
    /// Settlement itself keeps its five-step order (revoke, then sweep); the replay order is
    /// sweep → revoke → delete, so this is about `complete_settled`. Phase 3 would sweep a stray
    /// credential anyway, which is why only a gate at the sweep/revoke boundary can see whether
    /// the replay order did it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_replay_sweeps_every_credential_before_revoking() {
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let claiming = entry("claims-one");
        let unclaimed = entry("claims-none");

        let claimed = stage_one(&store, &attempt, &claiming, None, b"# C\n").await;
        let _stray = stage_one(&store, &attempt, &unclaimed, None, b"# S\n").await;
        store
            .publish_batch(
                "op-replay-order",
                &attempt,
                std::slice::from_ref(&claimed),
                None,
                false,
            )
            .await
            .expect("decide");

        // Settle normally, then put the store back into the replay state this ordering covers:
        // settled record present, marker live, decision ref present, and the stray credential
        // restored.
        let recorded_batch = store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-replay-order").expect("ref"))
            .expect("read")
            .expect("decision");
        store.settle_pending().expect("settle");
        let stray_again = store
            .repo()
            .local()
            .write_blob(b"# S\n")
            .expect("blob")
            .detach();
        let tree =
            objects::single_entry_tree(&store.repo().local(), "a.md", stray_again).expect("tree");
        let stray_commit = objects::record_commit_with_tree(
            &store.repo().local(),
            "mindcore document v2\n\nDocument-Version: 2\nDocument-State: live\n\
             Document-Address: mind%3Acontract/claims-none\n",
            tree,
        )
        .expect("stray commit");
        store
            .repo()
            .cas_create(
                &crate::knowledge::store::refs::staging(&attempt.0, stray_commit).expect("ref"),
                stray_commit,
            )
            .expect("restore the stray credential");
        store
            .repo()
            .cas_create(
                &crate::knowledge::store::refs::batch("op-replay-order").expect("ref"),
                recorded_batch,
            )
            .expect("restore the decision ref");
        let sentinels = store.repo().sentinels();
        store
            .repo()
            .cas_advance(
                &crate::knowledge::store::refs::attempt(&attempt.0).expect("ref"),
                sentinels.revoked,
                sentinels.live,
            )
            .expect("marker live again");

        let gate =
            crate::knowledge::store::stage::gate::arm("replay-before-revoke:op-replay-order");
        let replaying = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || super::recover(store.repo()))
        };
        gate.arrived()
            .expect("the replay reached the sweep/revoke boundary");

        assert!(
            store
                .repo()
                .read_ref(
                    &crate::knowledge::store::refs::staging(&attempt.0, stray_commit).expect("ref")
                )
                .expect("read")
                .is_none(),
            "the unclaimed credential is swept before the revoke, not left for phase 3"
        );
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "the marker is still live at this boundary, which is the order under test"
        );
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-replay-order").expect("ref"))
            .expect("read")
            .is_some());
        gate.release();
        replaying.join().expect("thread").expect("recover");
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Revoked)
        );
    }

    /// Recovery's fourth step: a live attempt is another process's operation in flight, so the
    /// replay must not revoke it or sweep its candidates.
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
                    &crate::knowledge::store::refs::staging(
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

    /// A decision whose recorded candidate object is gone must fail as corruption, not
    /// be certified `Published` and discarded.
    ///
    /// The head ref is made to *equal* the recorded candidate OID while that object is deleted. The
    /// equality shortcut in the classifier is exactly what would have recorded `Published`; the
    /// candidate proof now reads the object first.
    #[tokio::test]
    async fn a_decision_whose_candidate_object_is_missing_is_not_certified() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("dangling-candidate");
        let candidate = stage_one(&store, &attempt, &document, None, b"# D\n").await;
        let commit: gix::hash::ObjectId = candidate.commit.0.parse().expect("object id");
        store
            .publish_batch(
                "op-dangling",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");

        // Roll the head back so the replay has to act, then delete the candidate object and point
        // the head at it: an existing ref, missing object, recorded OID.
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let head = store.repo().read_ref(&name).expect("read").expect("head");
        store.repo().cas_delete(&name, head).expect("unpublish");
        let hex = commit.to_string();
        let loose = dir.path().join("objects").join(&hex[..2]).join(&hex[2..]);
        std::fs::remove_file(&loose).expect("remove the candidate object");
        store
            .repo()
            .cas_create(&name, commit)
            .expect("a ref outliving its object");

        let got = store.settle_pending();
        assert!(
            matches!(
                got,
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
            ),
            "a dangling recorded candidate must fail as corruption, got {got:?}"
        );
        assert_eq!(
            store.settled_outcome(&op("op-dangling")).expect("read"),
            None
        );
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-dangling").expect("ref"))
            .expect("read")
            .is_some());
    }

    /// Phase 3 reads the marker and sweeps under the attempt fence, so a concurrent opener
    /// cannot race its deletes.
    ///
    /// With one opener parked inside the fence, a second `recover` must block rather than sweep
    /// alongside it; it then finds nothing left and reports success.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn concurrent_recovery_sweeps_are_serialised_by_the_fence() {
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("phase-three");
        let candidate = stage_one(&store, &attempt, &document, None, b"# P\n").await;
        // A revoked attempt with a leftover credential: exactly phase 3's input. Revoke the marker
        // directly, which is the state `discard` leaves when it is interrupted between the revoke
        // and the sweep.
        let sentinels = store.repo().sentinels();
        store
            .repo()
            .cas_advance(
                &crate::knowledge::store::refs::attempt(&attempt.0).expect("ref"),
                sentinels.live,
                sentinels.revoked,
            )
            .expect("revoke without sweeping");
        assert!(store
            .repo()
            .read_ref(
                &crate::knowledge::store::refs::staging(
                    &attempt.0,
                    candidate.commit.0.parse().expect("id")
                )
                .expect("ref")
            )
            .expect("read")
            .is_some());

        let gate = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::fence_gate_key(
                store.repo(),
                &format!("attempt-{}", attempt.0),
            ),
        );
        let first = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || super::recover(store.repo()))
        };
        gate.arrived().expect("the first opener reached the fence");

        // The second opener must wait; it cannot finish while the first holds the fence.
        let second = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || super::recover(store.repo()))
        };
        std::thread::sleep(std::time::Duration::from_millis(100));
        gate.release();
        first.join().expect("first").expect("recover");
        second.join().expect("second").expect("recover");

        assert!(store
            .repo()
            .list_refs(&stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
    }

    /// A single publish must not consume a credential a pending decision still owns.
    ///
    /// A non-strict batch under a held head lock returns `RefBusy` with its target decided and the
    /// credential retained. A later standalone `publish` of the same candidate may advance the head
    /// — but the credential is the decision's until it settles.
    #[tokio::test]
    async fn a_standalone_publish_leaves_a_decided_targets_credential() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("claimed-target");
        let candidate = stage_one(&store, &attempt, &document, None, b"# C\n").await;
        let commit: gix::hash::ObjectId = candidate.commit.0.parse().expect("object id");

        // Decide while the head is locked, so the decision registers and the target stays busy.
        let mut config = std::fs::read_to_string(dir.path().join("config")).expect("config");
        config.push_str("[core]\n\tfilesRefLockTimeout = 0\n");
        std::fs::write(dir.path().join("config"), config).expect("config");
        let impatient =
            std::sync::Arc::new(GitDocumentStore::open_raw(dir.path()).expect("handle"));
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let lock = dir.path().join(format!("{name}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held").expect("lock");
        let outcome = impatient
            .publish_batch(
                "op-claimed",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        assert!(!outcome.is_committed());
        std::fs::remove_file(&lock).expect("release");

        // A standalone publish of the same candidate now succeeds, but must not delete the
        // decision's credential.
        let published = impatient
            .publish(&attempt, &candidate)
            .await
            .expect("standalone publish");
        assert_eq!(published.version, 1);
        assert_eq!(
            impatient
                .repo()
                .read_ref(&crate::knowledge::store::refs::staging(&attempt.0, commit).expect("ref"))
                .expect("read"),
            Some(commit),
            "the pending decision still names this credential"
        );

        // And its own settlement then completes without needing the credential gone.
        assert_eq!(
            keys(&impatient.settle_pending().expect("settle")),
            vec!["op-claimed".to_owned()]
        );
    }

    /// A retained settled or lineage ref whose object is missing is
    /// corruption, not absence — the same rule the batch reader follows.
    #[tokio::test]
    async fn retained_record_refs_fail_closed_when_their_object_is_missing() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("retained");
        let lineage = LineageRecord {
            operation_id: "op-retained".to_owned(),
            bindings: vec![LineageBinding {
                document: document.clone(),
                from_section: "A".to_owned(),
                to_section: "B".to_owned(),
                kind: LineageKind::Rename,
                target: None,
            }],
        };
        store.write_lineage(&lineage).await.expect("lineage");
        let candidate = stage_one(&store, &attempt, &document, None, b"# R\n").await;
        store
            .publish_batch(
                "op-retained",
                &attempt,
                std::slice::from_ref(&candidate),
                Some(&lineage),
                false,
            )
            .await
            .expect("decide");
        store.settle_pending().expect("settle");

        // The lineage reader, on its own ref, with its own object gone.
        let lineage_name = crate::knowledge::store::refs::lineage("op-retained").expect("lineage");
        let lineage_commit = store
            .repo()
            .read_ref(&lineage_name)
            .expect("read")
            .expect("ref");
        remove_object(dir.path(), lineage_commit);
        assert!(
            matches!(
                store.lineage("op-retained").await,
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
            ),
            "a lineage ref whose object is gone must fail closed"
        );

        // And the settled reader, on its own ref.
        let settled_name = crate::knowledge::store::refs::settled("op-retained").expect("settled");
        let settled_commit = store
            .repo()
            .read_ref(&settled_name)
            .expect("read")
            .expect("ref");
        remove_object(dir.path(), settled_commit);
        assert!(
            matches!(
                super::settled_outcome(store.repo(), &op("op-retained")),
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
            ),
            "a settled ref whose object is gone must fail closed"
        );
    }

    /// Delete a loose object, so its ref outlives it.
    fn remove_object(objects: &std::path::Path, commit: gix::hash::ObjectId) {
        let hex = commit.to_string();
        let loose = objects.join("objects").join(&hex[..2]).join(&hex[2..]);
        std::fs::remove_file(loose).expect("remove the object");
    }

    /// A pending record whose candidate id cannot be parsed is a fault at the
    /// ownership boundary, not "no shared commit".
    ///
    /// The scan must not read an uninterpretable peer record as carrying nothing, because that would
    /// let settlement sweep a credential the peer actually names.
    #[tokio::test]
    async fn a_pending_record_with_a_malformed_candidate_id_fails_ownership() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("malformed-peer");
        let candidate = stage_one(&store, &attempt, &document, None, b"# M\n").await;
        store
            .publish_batch(
                "op-malformed-peer",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");

        // A peer record for the same attempt whose target names an unparseable commit id.
        let peer = objects::record_commit_with_tree(
            &store.repo().local(),
            "mindcore batch\n",
            objects::single_entry_tree(
                &store.repo().local(),
                "batch.json",
                store
                    .repo()
                    .local()
                    .write_blob(
                        format!(
                            r#"{{"operation_id":"op-malformed-peer-2","attempt":"{}","targets":[{{"collection":"{}","entry_id":"{}","version":1,"commit":"not-a-hex-id","expected_parent":null}}]}}"#,
                            attempt.0, document.collection, document.entry_id
                        )
                        .as_bytes(),
                    )
                    .expect("blob")
                    .detach(),
            )
            .expect("tree"),
        )
        .expect("peer record");
        store
            .repo()
            .cas_create(
                &crate::knowledge::store::refs::batch("op-malformed-peer-2").expect("ref"),
                peer,
            )
            .expect("a peer decision");

        assert!(
            matches!(
                super::attempt_pending(
                    store.repo(),
                    &attempt.0,
                    &refs::OperationId::bare("op-malformed-peer").expect("operation id"),
                ),
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(ref message))
                    if message.contains("malformed candidate id")
            ),
            "an unparseable peer candidate must fail closed at the ownership boundary"
        );
        // And settlement therefore refuses rather than sweeping.
        assert!(matches!(
            store.settle_pending(),
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
    }

    /// A peer decision written between the pass snapshot and this settlement's
    /// ownership check must prevent the revoke.
    ///
    /// The settling operation holds the attempt fence and is parked just before it decides
    /// ownership. A second operation registers its decision on the same attempt in that window. The
    /// re-listed namespace sees it, so the attempt stays live and the peer's credential survives —
    /// with the pass snapshot alone, this settlement would have revoked and swept it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_decision_landing_after_the_snapshot_prevents_the_last_owner_revoke() {
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("race-a");
        let second = entry("race-b");
        let a = stage_one(&store, &attempt, &first, None, b"# A\n").await;
        let b = stage_one(&store, &attempt, &second, None, b"# B\n").await;
        store
            .publish_batch("op-race-a", &attempt, std::slice::from_ref(&a), None, false)
            .await
            .expect("decide A");
        let a_commit = store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-race-a").expect("ref"))
            .expect("read")
            .expect("decision A");

        let gate = crate::knowledge::store::stage::gate::arm(&super::ownership_gate_key(
            store.repo(),
            "op-race-a",
        ));
        let settling = {
            let store = std::sync::Arc::clone(&store);
            std::thread::spawn(move || {
                super::settle(
                    store.repo(),
                    &refs::OperationId::bare("op-race-a").expect("operation id"),
                    a_commit,
                )
            })
        };
        gate.arrived()
            .expect("the settling operation reached its ownership check");

        // B decides on the same attempt, while A is parked before deciding ownership.
        let decided_b = store
            .publish_batch("op-race-b", &attempt, std::slice::from_ref(&b), None, false)
            .await
            .expect("decide B");
        assert!(decided_b.is_committed());
        gate.release();
        settling.join().expect("thread").expect("settle A");

        // A did not revoke: the attempt is live for B, and B's credential survives.
        assert_eq!(
            stage::state(store.repo(), &attempt).expect("state"),
            Some(stage::AttemptState::Live),
            "a decision that landed after the snapshot must keep the attempt live"
        );
        let b_commit: gix::hash::ObjectId = b.commit.0.parse().expect("object id");
        assert!(
            store
                .repo()
                .read_ref(
                    &crate::knowledge::store::refs::staging(&attempt.0, b_commit).expect("ref")
                )
                .expect("read")
                .is_some(),
            "B's credential must not be swept by A's settlement"
        );
    }
}
