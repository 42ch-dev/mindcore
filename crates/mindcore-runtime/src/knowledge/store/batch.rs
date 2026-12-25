//! Related-set publication: the batch record, its single decision point, and the
//! per-target head compare-and-swaps.
//!
//! The refusal order is the spec's, and it is what makes the decision point
//! meaningful — nothing before step 10 moves a head, and nothing after it can
//! leave the operation undecided:
//!
//! ```text
//!  1 attempt liveness            revoked → AttemptRevoked; missing → NotFound
//!  2 require_atomic              → CapabilityUnavailable("knowledge.publish.atomic")
//!  3 empty candidate list        → InvalidDocument("empty batch")
//!  4 resolve each candidate      absent/foreign → StagingExpired; mismatch → InvalidDocument
//!  5 repeated credential         → InvalidDocument
//!  6 first moved parent          → StaleBase
//!  7 existing decision           → AlreadyExists(operation id)
//!  8 lineage id mismatch         → InvalidDocument
//!  8b supersede successor absent → InvalidDocument (before the record or the decision exist)
//!  9 lineage required, unwritten → the stored record must be this one
//! 10 write the record, create batch/<op> MustNotExist   ← the decision
//! 11 per target, input order: CAS the head, keep the staging ref
//! 12 one outcome per candidate, input order
//! ```
//!
//! A duplicate target under `require_atomic` is unreachable: this provider does not
//! advertise atomicity, so step 2 refuses first and the branch is not implemented.
//!
//! Publication never settles: the decision ref and every staging credential stay,
//! so `discard` on this attempt answers `InvalidDocument("attempt decided a batch")`
//! and a retained credential whose parent moved answers `StaleBase`, not
//! `StagingExpired`.

use std::collections::BTreeSet;

use mindcore_spi::knowledge::{
    AttemptCredential, BatchCredential, BatchOutcome, CommitRef, DocumentRef, KnowledgeError,
    LineageKind, LineageRecord, PublishOutcome, StagedCandidate, UnpublishedReason,
};

use super::objects;
use super::stage::{self, resolve, Staged};
use super::{lineage, refs, Cas, Precondition, Repo};

/// The capability name a strict batch is refused with.
pub const CAPABILITY_ATOMIC: &str = "knowledge.publish.atomic";

/// How many times one target's head compare-and-swap is retried while its parent is
/// still current.
const CAS_ATTEMPTS: u32 = 3;

/// One resolved candidate plus what the decision and the outcomes need from it.
struct Target<'a> {
    candidate: &'a StagedCandidate,
    staged: Staged,
}

/// How a caller named the operation: the frozen seam's string, which is always a bare id, or the
/// provider's own typed value, which the gate composes from admission state.
enum Publication<'a> {
    Named(&'a str),
    Typed(&'a refs::OperationId),
}

/// `publish_batch` under the frozen seam's string: always a bare id.
pub fn publish_batch(
    repo: &Repo,
    operation_id: &str,
    attempt: &AttemptCredential,
    candidates: &[StagedCandidate],
    record: Option<&LineageRecord>,
    require_atomic: bool,
) -> Result<BatchOutcome, KnowledgeError> {
    publish_batch_with(
        repo,
        Publication::Named(operation_id),
        attempt,
        candidates,
        record,
        require_atomic,
    )
}

/// `publish_batch_typed`: the provider's typed entry for a principal-qualified operation.
pub(crate) fn publish_batch_typed(
    repo: &Repo,
    operation: &refs::OperationId,
    attempt: &AttemptCredential,
    candidates: &[StagedCandidate],
    record: Option<&LineageRecord>,
    require_atomic: bool,
) -> Result<BatchOutcome, KnowledgeError> {
    publish_batch_with(
        repo,
        Publication::Typed(operation),
        attempt,
        candidates,
        record,
        require_atomic,
    )
}

/// `publish_batch_with`: decide once, then publish each target by its own compare-and-swap.
///
/// The operation is resolved to its typed shape only immediately before the operation fence: the
/// attempt, capability, staging and parent checks answer first, exactly as the layout's refusal
/// order fixes (018 `git-store-layout.md`, "Write path — related set").
fn publish_batch_with(
    repo: &Repo,
    publication: Publication<'_>,
    attempt: &AttemptCredential,
    candidates: &[StagedCandidate],
    record: Option<&LineageRecord>,
    require_atomic: bool,
) -> Result<BatchOutcome, KnowledgeError> {
    // Steps 1–3, before the fence: they consult no ref this call would edit, and a
    // refusal must not create the fence file. The attempt answers first: a revoked or unknown
    // attempt is refused before the caller's operation spelling is even looked at.
    stage::require_live(repo, attempt)?;
    if require_atomic && !capabilities().atomic_multi_publish {
        return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
    }
    if candidates.is_empty() {
        return Err(KnowledgeError::InvalidDocument("empty batch".to_owned()));
    }

    let _fence = stage::Fence::acquire(repo, &attempt.0)?;
    stage::require_live(repo, attempt)?;

    // Step 4: resolve every credential, in input order, through the same resolver a
    // single publish uses — so a reassigned address is refused here too.
    let mut targets = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        targets.push(Target {
            staged: resolve(repo, attempt, candidate)?,
            candidate,
        });
    }

    // Step 5: one credential publishes once. Keyed by the resolved commit, not the
    // caller's spelling: the credential's hex case is not significant, so two
    // spellings of one staged ref are one credential.
    let mut seen = BTreeSet::new();
    for target in &targets {
        if !seen.insert(target.staged.commit) {
            return Err(KnowledgeError::InvalidDocument(
                "duplicate staging credential".to_owned(),
            ));
        }
    }

    // Step 6: the first moved parent, in input order. The comparison is the exact
    // parent commit the staged commit recorded, since that is the object the
    // head compare-and-swap will name; a version alone would accept a different
    // commit that happens to sit at the same version.
    for target in &targets {
        let current = head_commit(repo, &target.candidate.document)?;
        if current != target.staged.parent {
            let trailers = match current {
                Some(commit) => Some(objects::read_trailers(&repo.local(), commit)?),
                None => None,
            };
            return Err(KnowledgeError::StaleBase {
                document: stage::label(&target.candidate.document),
                expected: target.staged.trailers.version - 1,
                current: trailers.map_or(0, |trailers| trailers.version),
            });
        }
    }

    // The caller's spelling is validated only now: liveness, capability, empty-candidate,
    // staging, duplicate and parent checks have already answered, so a malformed id cannot
    // preempt any of them.
    let operation = match publication {
        Publication::Named(operation_id) => refs::OperationId::bare(operation_id)?,
        Publication::Typed(operation) => operation.clone(),
    };

    // The decision is keyed by an operation, not by this attempt: a lineage writer
    // for the same id, or a second batch on another attempt, must be ordered against
    // it. Taken only now — the candidate and parent checks above are reads this
    // operation owns, and a lock taken earlier would refuse a legal operation id
    // before the seam's own order reaches those checks.
    let operation_fence = stage::OperationFence::acquire(repo, &operation)?;

    // Step 7: a decision ref that already exists, from this call or from a settled
    // operation, refuses the id outright.
    if lineage::decided(repo, &operation)? {
        return Err(KnowledgeError::AlreadyExists(operation.key()));
    }

    // Steps 8 and 9: the declaration this decision would activate must hold before the
    // decision. A caller-supplied record must name this operation, its shape and successors
    // must hold, and it must be stored. When the caller names none, the record the operation
    // already retains from `write_lineage` is that declaration — settlement would index it —
    // so it is validated by the same rules instead of being decided over unchecked.
    let retained = match record {
        Some(record) => {
            if record.operation_id != operation.key() {
                return Err(KnowledgeError::InvalidDocument(
                    "lineage operation id".to_owned(),
                ));
            }
            None
        }
        None => lineage::read_of(repo, &operation)?,
    };
    if let Some(record) = record.or(retained.as_ref()) {
        lineage::validate_shape(record)?;
        require_successor_sections(repo, record, &targets)?;
    }
    if let Some(record) = record {
        lineage::require_stored(repo, record, &operation)?;
    }

    // Step 10, the decision: the record commit first, then the ref. A crash between
    // them leaves an unreachable object and an undecided operation whose staging set
    // is intact, so the caller retries the same operation id.
    let decision = decide(repo, &operation, attempt, &targets)?;
    match repo.cas_create(&refs::batch_of(&operation)?, decision)? {
        Cas::Applied => {}
        // A concurrent decider of the same id: its ref is the answer.
        Cas::Refused(Precondition::Exists) => {
            return Err(KnowledgeError::AlreadyExists(operation.key()))
        }
        Cas::Refused(other) => return Err(stage::busy(other)),
    }

    // The operation lock has done its work: it ordered "is this id decided?" against
    // the decision ref's creation. The head swaps below are per document and need
    // only the attempt fence, so a same-id lineage writer is not made to wait behind
    // every unrelated publication.
    drop(operation_fence);

    // Step 11: one head compare-and-swap per target, in input order, and the
    // staging refs stay exactly where they are.
    let mut outcomes = Vec::with_capacity(targets.len());
    for target in &targets {
        #[cfg(test)]
        stage::gate::wait(&stage::head_cas_gate_key(
            repo,
            &target.candidate.document,
            &target.candidate.document.entry_id,
        ));
        outcomes.push(publish_target(
            repo,
            &target.candidate.document,
            target.staged.trailers.version,
            &target.candidate.commit.0,
            target.staged.commit,
            target.staged.parent,
        )?);
    }
    Ok(BatchOutcome {
        batch: BatchCredential(operation.key()),
        outcomes,
    })
}

/// Step 11 for one target, with the spec's outcome resolution after a lost swap.
///
/// Settlement calls this too: roll-forward is the same compare-and-swap and the same
/// resolution, so a decided-but-unsettled target reaches its terminal outcome by
/// exactly the path a publish-time swap takes. `RefBusy` is the one answer that is not
/// terminal, and the caller decides what to do with it.
pub(crate) fn publish_target(
    repo: &Repo,
    document: &DocumentRef,
    version: u64,
    commit_name: &str,
    commit: gix::hash::ObjectId,
    parent: Option<gix::hash::ObjectId>,
) -> Result<PublishOutcome, KnowledgeError> {
    let name = refs::document_head(document)?;

    // The recorded OID is a claim, not proof. Before this target can move a head — or be
    // certified `Published` — its commit must exist and carry the address it is filed under, or a
    // dangling object behind an existing ref would be recorded as a publication. `ProviderFailed`
    // here leaves the decision recoverable, which is what the caller needs to retry.
    verify_candidate(repo, document, commit, version, parent)?;

    #[cfg_attr(not(test), allow(unused_variables))]
    for attempt_index in 0..CAS_ATTEMPTS {
        let current = repo.read_ref(&name)?;
        let applied = match (&current, parent) {
            // No head, and the staged commit is a root: create it.
            (None, None) => repo.cas_create(&name, commit)?,
            // A head, and the staged commit recorded exactly this parent.
            (Some(head), Some(parent)) if *head == parent => {
                repo.cas_advance(&name, parent, commit)?
            }
            // The head is some other commit, so no swap of ours can apply; the
            // resolution below reports why.
            _ => Cas::Refused(Precondition::Mismatch),
        };
        if let Cas::Applied = applied {
            return Ok(PublishOutcome::Published {
                document: document.clone(),
                version,
                commit: CommitRef(commit_name.to_owned()),
            });
        }
        // Every refusal — a held lock included, and the last one included — is resolved
        // against a fresh head. One tail serves both kinds, so no refusal can report
        // `RefBusy` without first establishing that the head neither holds this
        // candidate nor moved past it.
        if let Cas::Refused(Precondition::Busy) = applied {
            #[cfg(test)]
            stage::gate::wait(&stage::busy_gate_key(
                repo,
                document,
                &document.entry_id,
                attempt_index,
            ));
        }
        match resolve_outcome(repo, document, commit, version, parent)? {
            Resolution::Published => {
                return Ok(PublishOutcome::Published {
                    document: document.clone(),
                    version,
                    commit: CommitRef(commit_name.to_owned()),
                })
            }
            Resolution::Retry => continue,
            Resolution::Unpublished(reason) => return Ok(unpublished(document, reason)),
        }
    }
    // Three attempts and the parent was still current every time: the ref lock is
    // the only thing left that can keep losing.
    Ok(unpublished(document, UnpublishedReason::RefBusy))
}

/// What a lost compare-and-swap means, per the spec's table.
enum Resolution {
    Published,
    Retry,
    Unpublished(UnpublishedReason),
}

/// The candidate commit must be readable and filed under `document` at `version`.
///
/// Used by both entry points — the live head swap and the replay classifier — so a dangling or
/// mismatched object is `ProviderFailed` in either path rather than a certified publication.
fn verify_candidate(
    repo: &Repo,
    document: &DocumentRef,
    commit: gix::hash::ObjectId,
    version: u64,
    expected_parent: Option<gix::hash::ObjectId>,
) -> Result<(), KnowledgeError> {
    // A recorded OID whose object is gone is corruption, not absence: `NotFound` here would
    // travel out as "no such version" and read like a normal empty answer.
    let trailers = objects::read_trailers(&repo.local(), commit).map_err(|error| match error {
        KnowledgeError::NotFound(_) => KnowledgeError::ProviderFailed(format!(
            "decision candidate {commit} for {} is missing from the store",
            stage::label(document)
        )),
        other => other,
    })?;
    let address = objects::address_of(document)?;
    if trailers.version != version || trailers.address.as_ref() != Some(&address) {
        return Err(KnowledgeError::ProviderFailed(format!(
            "candidate {commit} for {}@{} is not that document version",
            stage::label(document),
            version
        )));
    }
    // A2: a knowledge document commit carries **exactly** the recorded parent — no parent for a
    // root, one parent otherwise. A merge commit is not a document version, and a record naming a
    // different history under the same OID must not pass, so the whole parent list is compared,
    // not just its first entry.
    let actual = objects::parents(&repo.local(), commit)?;
    let recorded: Vec<gix::hash::ObjectId> = expected_parent.into_iter().collect();
    if actual != recorded {
        return Err(KnowledgeError::ProviderFailed(format!(
            "candidate {commit} for {}@{} has parents {actual:?}, not the recorded {recorded:?} \
             (a knowledge document has exactly its recorded parent)",
            stage::label(document),
            version
        )));
    }
    Ok(())
}

fn resolve_outcome(
    repo: &Repo,
    document: &DocumentRef,
    commit: gix::hash::ObjectId,
    version: u64,
    parent: Option<gix::hash::ObjectId>,
) -> Result<Resolution, KnowledgeError> {
    // The exact parent is the cheapest and most likely answer, and a current parent can
    // never contain its own child. Comparing it first keeps a persistently held lock from paying
    // a full first-parent walk on every refusal.
    let head = repo.read_ref(&refs::document_head(document)?)?;
    if let (Some(head), Some(parent)) = (head, parent) {
        if head == parent {
            return Ok(Resolution::Retry);
        }
    }
    let Some(head) = head else {
        // No head at all: a root expected it, so the create is retried; a later
        // version expected one, so the document is gone.
        return Ok(if parent.is_none() {
            Resolution::Retry
        } else {
            Resolution::Unpublished(UnpublishedReason::NotFound)
        });
    };
    if head == commit {
        // The candidate is the head. Confirm it is readable and address-bound before certifying
        // it: a ref can outlive its object.
        verify_candidate(repo, document, commit, version, parent)?;
        return Ok(Resolution::Published);
    }
    if is_ancestor(repo, head, commit)? {
        // Superseded by a later version, which is still a publication — subject to the same
        // proof.
        verify_candidate(repo, document, commit, version, parent)?;
        return Ok(Resolution::Published);
    }
    Ok(Resolution::Unpublished(UnpublishedReason::HeadMoved))
}

/// Whether `ancestor` is on `head`'s first-parent chain.
fn is_ancestor(
    repo: &Repo,
    head: gix::hash::ObjectId,
    ancestor: gix::hash::ObjectId,
) -> Result<bool, KnowledgeError> {
    let local = repo.local();
    let mut cursor = Some(head);
    while let Some(commit) = cursor {
        if commit == ancestor {
            return Ok(true);
        }
        cursor = objects::first_parent(&local, commit)?;
    }
    Ok(false)
}

fn unpublished(document: &DocumentRef, reason: UnpublishedReason) -> PublishOutcome {
    PublishOutcome::Unpublished {
        document: document.clone(),
        reason,
    }
}

/// The head commit, or `None` when the document has no head.
fn head_commit(
    repo: &Repo,
    document: &DocumentRef,
) -> Result<Option<gix::hash::ObjectId>, KnowledgeError> {
    repo.read_ref(&refs::document_head(document)?)
}

/// Refuses a `Supersedes` binding whose successor section is absent from the version this
/// publication writes — or from the pinned head of a successor document the batch does not write.
///
/// The read-path rule is that a successor section exists at the version its supersede declares, and
/// a retained record is permanent: a declaration that cannot come true must refuse before the
/// record and the decision ref exist, not be recorded and indexed. The resolved version is the
/// staged successor source when this batch carries it, so the check sees the bytes the decision
/// will publish.
fn require_successor_sections(
    repo: &Repo,
    record: &LineageRecord,
    targets: &[Target<'_>],
) -> Result<(), KnowledgeError> {
    for binding in &record.bindings {
        if binding.kind != LineageKind::Supersedes {
            continue;
        }
        let successor = binding.target.as_ref().unwrap_or(&binding.document);
        let version = match targets
            .iter()
            .find(|target| &target.candidate.document == successor)
        {
            Some(target) => Some(target.staged.commit),
            None => head_commit(repo, successor)?,
        };
        let sections: Vec<String> = match version {
            Some(commit) => {
                let local = repo.local();
                crate::knowledge::compiler::compile(&objects::read_document(&local, commit)?)
                    .sections
                    .into_iter()
                    .map(|section| section.id)
                    .collect()
            }
            None => Vec::new(),
        };
        if !sections.contains(&binding.to_section) {
            return Err(KnowledgeError::InvalidDocument(format!(
                "lineage record {} declares a supersede of section {} whose successor {} is not \
                 a section of {} at the version it declares",
                record.operation_id,
                binding.from_section,
                binding.to_section,
                stage::label(successor)
            )));
        }
    }
    Ok(())
}

/// The batch record: its commit, and the ref the decision creates.
///
/// Deterministic, so a retried write of the same decision yields the same object id.
fn decide(
    repo: &Repo,
    operation: &refs::OperationId,
    attempt: &AttemptCredential,
    targets: &[Target<'_>],
) -> Result<gix::hash::ObjectId, KnowledgeError> {
    let record = BatchRecord {
        operation_id: operation.key(),
        attempt: attempt.0.clone(),
        targets: targets
            .iter()
            .map(|target| BatchTarget {
                collection: target.candidate.document.collection.clone(),
                entry_id: target.candidate.document.entry_id.clone(),
                version: target.staged.trailers.version,
                commit: target.staged.commit.to_string(),
                expected_parent: target.staged.parent.map(|parent| parent.to_string()),
            })
            .collect(),
    };
    let bytes = serde_json::to_vec(&record).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("serialising batch record: {error}"))
    })?;
    let blob = repo
        .local()
        .write_blob(&bytes)
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))?
        .detach();
    let tree = objects::single_entry_tree(&repo.local(), "batch.json", blob)?;
    objects::record_commit_with_tree(&repo.local(), "mindcore batch\n", tree)
}

/// Read a decision record from its commit.
///
/// One typed reader for every consumer — `publish`'s ownership check, `recovery`'s settlement and
/// its sibling scans, and `decided_operation` — so a dangling or malformed payload has one policy:
/// `ProviderFailed`. A syntactically valid record missing its `attempt` is refused rather than read
/// as "no match", because treating it as no match would let an ownership scan authorize a revoke
/// on an attempt whose records it could not interpret.
pub(crate) fn read_record(
    repo: &Repo,
    commit: gix::hash::ObjectId,
) -> Result<BatchRecord, KnowledgeError> {
    let bytes = objects::read_document(&repo.local(), commit).map_err(|error| match error {
        KnowledgeError::NotFound(_) => KnowledgeError::ProviderFailed(format!(
            "batch ref names commit {commit}, which is missing from the store"
        )),
        other => other,
    })?;
    let record: BatchRecord = serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("batch record {commit}: {error}"))
    })?;
    if record.attempt.is_empty() || record.operation_id.is_empty() {
        return Err(KnowledgeError::ProviderFailed(format!(
            "batch record {commit} has no operation id or attempt"
        )));
    }
    Ok(record)
}

/// `{"operation_id", "attempt", "targets": [{"collection", "entry_id", "version",
/// "commit", "expected_parent"}]}`, targets in input order and `expected_parent`
/// null for a create.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct BatchRecord {
    pub(crate) operation_id: String,
    pub(crate) attempt: String,
    pub(crate) targets: Vec<BatchTarget>,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct BatchTarget {
    pub(crate) collection: String,
    pub(crate) entry_id: String,
    pub(crate) version: u64,
    pub(crate) commit: String,
    pub(crate) expected_parent: Option<String>,
}

/// Whether a pending decision on this attempt claims `commit`.
///
/// A decision's record names every candidate it may later publish, so a credential whose commit
/// appears in a surviving `batch/<op>` record belongs to that operation until it settles.
/// `publish` asks this before deleting a credential: a non-strict batch that returned `RefBusy`
/// left the target decided and its credential in place, and a later standalone publish of the
/// same candidate must not consume it out from under the settlement.
pub fn claimed_by_pending(
    repo: &Repo,
    attempt: &str,
    commit: gix::hash::ObjectId,
) -> Result<Option<String>, KnowledgeError> {
    for (_, decision) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        let record = read_record(repo, decision)?;
        if record.attempt != attempt {
            continue;
        }
        // Every recorded candidate id must parse. An unparseable one is a malformed record, and
        // reading it as "does not name this commit" would let the caller delete a credential the
        // record owns — the same fail-closed rule the settlement scan follows.
        let names_this = record
            .targets
            .iter()
            .map(|target| {
                gix::hash::ObjectId::from_hex(target.commit.as_bytes()).map_err(|_| {
                    KnowledgeError::ProviderFailed(format!(
                        "batch record for {} names a malformed candidate id: {}",
                        record.operation_id, target.commit
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?
            .into_iter()
            .any(|recorded| recorded == commit);
        if names_this {
            return Ok(Some(record.operation_id));
        }
    }
    Ok(None)
}

/// Whether `attempt` decided any batch, and if so which operation.
///
/// Recovery and `discard` both ask this; one scan of the `batch/` namespace answers
/// it, and a decision ref holds exactly one record.
pub fn decided_operation(repo: &Repo, attempt: &str) -> Result<Option<String>, KnowledgeError> {
    for (name, commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        // One reader, one policy: a record this scan cannot interpret is a fault, not a
        // non-match — treating it as no match would let `discard` revoke an attempt whose
        // decision it could not read.
        let record = read_record(repo, commit).map_err(|error| match error {
            KnowledgeError::ProviderFailed(message) => {
                KnowledgeError::ProviderFailed(format!("{name}: {message}"))
            }
            other => other,
        })?;
        if record.attempt == attempt {
            return Ok(Some(record.operation_id));
        }
    }
    Ok(None)
}

/// This provider never advertises atomic multi-document publication.
pub fn capabilities() -> mindcore_spi::knowledge::StoreCapabilities {
    mindcore_spi::knowledge::StoreCapabilities {
        atomic_multi_publish: false,
    }
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{
        DocumentRef, DocumentStore, LineageBinding, LineageKind, LineageRecord, PublishOutcome,
        StageRequest, StagedCandidate, UnpublishedReason,
    };

    use super::super::GitDocumentStore;
    use super::{is_ancestor, resolve_outcome, Resolution, CAPABILITY_ATOMIC};
    use crate::knowledge::store::objects;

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
        attempt: &mindcore_spi::knowledge::AttemptCredential,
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

    /// A `Supersedes` binding must name a section the version it declares actually carries: a
    /// non-empty but absent successor refuses before the record and the decision exist, and no
    /// head moves. The successor exists only once the publication writes it.
    #[tokio::test]
    async fn a_supersede_of_an_absent_successor_refuses_before_any_write() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("supersede");
        let absent = stage_one(
            &store,
            &attempt,
            &document,
            None,
            b"# Doc\n\n## Alpha {#alpha kind=note}\n\nold\n",
        )
        .await;
        let present = stage_one(
            &store,
            &attempt,
            &document,
            None,
            b"# Doc\n\n## Alpha {#alpha kind=note}\n\nold\n\n## Beta {#beta kind=note}\n\nnew\n",
        )
        .await;
        let absent_successor = LineageRecord {
            operation_id: "op-supersede-absent".to_owned(),
            bindings: vec![LineageBinding {
                document: document.clone(),
                from_section: "alpha".to_owned(),
                to_section: "beta".to_owned(),
                kind: LineageKind::Supersedes,
                target: None,
            }],
        };

        assert!(matches!(
            store
                .publish_batch(
                    "op-supersede-absent",
                    &attempt,
                    std::slice::from_ref(&absent),
                    Some(&absent_successor),
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(reason))
                if reason.contains("beta")
        ));
        assert_eq!(
            store.lineage("op-supersede-absent").await.expect("lineage"),
            None,
            "a refused successor stores no lineage record"
        );
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert!(store
            .repo()
            .read_ref(
                &crate::knowledge::store::refs::batch("op-supersede-absent")
                    .expect("the decision ref")
            )
            .expect("read")
            .is_none());

        let present_successor = LineageRecord {
            operation_id: "op-supersede-present".to_owned(),
            ..absent_successor
        };
        let outcome = store
            .publish_batch(
                "op-supersede-present",
                &attempt,
                std::slice::from_ref(&present),
                Some(&present_successor),
                false,
            )
            .await
            .expect("a present successor publishes");
        assert!(outcome.is_committed());
        assert!(
            store
                .lineage("op-supersede-present")
                .await
                .expect("lineage")
                .is_some(),
            "the declaration is retained with the version it names"
        );
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .expect("the valid publication writes a head")
                .version,
            1,
            "the valid publication writes the successor version"
        );
    }

    /// A record retained by a `write_lineage` that never decided is the declaration a later
    /// `publish_batch` without a record would activate and settlement would index. It is
    /// validated too: an absent successor refuses before the decision, the head or the index,
    /// and a retained declaration that names a real successor still publishes.
    #[tokio::test]
    async fn a_retained_supersede_of_an_absent_successor_refuses_before_any_write() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("retained-supersede");
        let absent = stage_one(
            &store,
            &attempt,
            &document,
            None,
            b"# Doc\n\n## Alpha {#alpha kind=note}\n\nold\n",
        )
        .await;
        let retained = LineageRecord {
            operation_id: "op-retained-absent".to_owned(),
            bindings: vec![LineageBinding {
                document: document.clone(),
                from_section: "alpha".to_owned(),
                to_section: "beta".to_owned(),
                kind: LineageKind::Supersedes,
                target: None,
            }],
        };
        store
            .write_lineage(&retained)
            .await
            .expect("the retained record");

        assert!(matches!(
            store
                .publish_batch(
                    "op-retained-absent",
                    &attempt,
                    std::slice::from_ref(&absent),
                    None,
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(reason))
                if reason.contains("beta")
        ));
        assert!(store
            .repo()
            .read_ref(
                &crate::knowledge::store::refs::batch("op-retained-absent")
                    .expect("the decision ref")
            )
            .expect("read")
            .is_none());
        assert_eq!(
            store.head(&document).await.expect("head"),
            None,
            "a refused retained successor moves no head"
        );
        assert!(
            !store
                .settled_for_ref(
                    &crate::knowledge::store::refs::lineage("op-retained-absent")
                        .expect("the lineage ref")
                )
                .expect("settled"),
            "a retained declaration the decision never activated is not indexed"
        );

        let present = stage_one(
            &store,
            &attempt,
            &document,
            None,
            b"# Doc\n\n## Alpha {#alpha kind=note}\n\nold\n\n## Beta {#beta kind=note}\n\nnew\n",
        )
        .await;
        let valid = LineageRecord {
            operation_id: "op-retained-present".to_owned(),
            ..retained
        };
        store
            .write_lineage(&valid)
            .await
            .expect("the retained record");
        let outcome = store
            .publish_batch(
                "op-retained-present",
                &attempt,
                std::slice::from_ref(&present),
                None,
                false,
            )
            .await
            .expect("a retained successor that exists publishes");
        assert!(outcome.is_committed());
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .expect("the valid publication writes a head")
                .version,
            1
        );
    }

    /// The retained read is typed: a qualified operation's key contains `/`, so re-parsing it
    /// as a bare id would read a different operation (or refuse the id) and skip the check.
    #[tokio::test]
    async fn a_retained_supersede_under_a_qualified_operation_refuses_before_any_write() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let operation =
            crate::knowledge::store::refs::operation_id("principal", "request").expect("operation");
        let document = entry("retained-qualified");
        let candidate = stage_one(
            &store,
            &attempt,
            &document,
            None,
            b"# Doc\n\n## Alpha {#alpha kind=note}\n\nold\n",
        )
        .await;
        let retained = LineageRecord {
            operation_id: operation.key(),
            bindings: vec![LineageBinding {
                document: document.clone(),
                from_section: "alpha".to_owned(),
                to_section: "beta".to_owned(),
                kind: LineageKind::Supersedes,
                target: None,
            }],
        };
        crate::knowledge::store::lineage::require_stored(store.repo(), &retained, &operation)
            .expect("the retained record lives under the qualified ref");

        assert!(matches!(
            store
                .publish_batch_typed(
                    &operation,
                    &attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(reason))
                if reason.contains("beta")
        ));
        assert!(store
            .repo()
            .read_ref(
                &crate::knowledge::store::refs::batch_of(&operation).expect("the decision ref")
            )
            .expect("read")
            .is_none());
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert!(!store
            .settled_for_ref(&store.lineage_ref(&operation).expect("the lineage ref"))
            .expect("settled"));
    }

    #[tokio::test]
    async fn a_strict_batch_is_refused_before_any_write() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("strict");
        let candidate = stage_one(&store, &attempt, &document, None, b"# S\n").await;
        let lineage = record("op-strict", &document);

        assert_eq!(
            store
                .publish_batch(
                    "op-strict",
                    &attempt,
                    std::slice::from_ref(&candidate),
                    Some(&lineage),
                    true
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC))
        );
        // Refused before the lineage write, the decision ref and any head.
        assert_eq!(store.lineage("op-strict").await.expect("lineage"), None);
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-strict").expect("ref"))
            .expect("read")
            .is_none());
    }

    #[tokio::test]
    async fn a_decision_leaves_every_credential_in_place() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let decided = entry("decided");
        let spare = entry("spare");
        let candidate = stage_one(&store, &attempt, &decided, None, b"# D\n").await;
        let spare_candidate = stage_one(&store, &attempt, &spare, None, b"# Spare\n").await;

        let outcome = store
            .publish_batch(
                "op-credentials",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        assert!(outcome.is_committed());

        // The decided candidate's credential still resolves: it is spent, so the
        // answer is a fence refusal, never `StagingExpired`.
        assert!(matches!(
            store.publish(&attempt, &candidate).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase { .. })
        ));
        // A credential the decision held but did not include is untouched.
        assert_eq!(
            store
                .publish(&attempt, &spare_candidate)
                .await
                .expect("a decided batch does not expire credentials it holds"),
            mindcore_spi::knowledge::DocumentVersion {
                document: spare,
                version: 1
            }
        );
    }

    #[tokio::test]
    async fn two_candidates_of_one_document_each_get_their_own_staging_ref() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("twice");
        let v1 = stage_one(&store, &attempt, &document, None, b"# V1\n").await;
        store.publish(&attempt, &v1).await.expect("v1");
        let first = stage_one(&store, &attempt, &document, Some(1), b"# A\n").await;
        let second = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        assert_ne!(first.staging, second.staging);
        assert_ne!(first.commit, second.commit);

        let outcome = store
            .publish_batch("op-twice", &attempt, &[first.clone(), second], None, false)
            .await
            .expect("decide");
        assert_eq!(
            outcome.outcomes,
            vec![
                PublishOutcome::Published {
                    document: document.clone(),
                    version: 2,
                    commit: first.commit.clone(),
                },
                PublishOutcome::Unpublished {
                    document,
                    reason: UnpublishedReason::HeadMoved,
                },
            ]
        );
    }

    /// The batch's refusal precedence, as 018 `git-store-layout.md` ("Write path — related set")
    /// fixes it and the code documents it:
    ///
    ///   1 attempt liveness        revoked → AttemptRevoked; missing → NotFound("attempt")
    ///   2 require_atomic          → CapabilityUnavailable("knowledge.publish.atomic")
    ///   3 empty candidate list    → InvalidDocument("empty batch")
    ///   4 staging resolution      absent/foreign → StagingExpired; record disagreement → InvalidDocument
    ///   5 duplicate credential    → InvalidDocument("duplicate staging credential")
    ///   6 first moved parent      → StaleBase
    ///   7 operation-id validation → InvalidDocument   (019; at the operation fence)
    ///   8 existing decision       → AlreadyExists
    ///   9 lineage id mismatch     → InvalidDocument
    ///
    /// Every adjacent pair is violated by one fixture below. Two pairs cannot be violated at all:
    /// an empty list (3) carries no credential to expire (4), and a malformed id (7) cannot address
    /// a decision ref (8); those are unreachable conjunctions, not a different order.
    #[tokio::test]
    async fn the_batch_refusal_precedence_is_the_layouts_order() {
        let (_dir, store) = store().await;
        let revoked = store.begin_attempt().await.expect("attempt");
        store.discard(&revoked).await.expect("revoke");
        let live = store.begin_attempt().await.expect("attempt");

        // 1 before 2: the revoked attempt answers before the atomic capability refusal.
        assert_eq!(
            store
                .publish_batch("op-precedence", &revoked, &[], None, true)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AttemptRevoked)
        );

        // 2 before 3: the capability refusal answers before the empty-batch refusal.
        assert_eq!(
            store
                .publish_batch("op-precedence", &live, &[], None, true)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC))
        );

        // 4 before 5: a foreign credential expires before the duplicate credential is noticed.
        let document = entry("precedence-staging");
        let candidate = stage_one(&store, &live, &document, None, b"# P\n").await;
        let stranger = store.begin_attempt().await.expect("attempt");
        assert_eq!(
            store
                .publish_batch(
                    "op-precedence",
                    &stranger,
                    &[candidate.clone(), candidate.clone()],
                    None,
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::StagingExpired)
        );

        // 5 before 6: a repeated credential answers before its moved parent.
        let duplicate_doc = entry("precedence-duplicate");
        let duplicate = stage_one(&store, &live, &duplicate_doc, None, b"# D\n").await;
        let other = store.begin_attempt().await.expect("attempt");
        let moved = stage_one(&store, &other, &duplicate_doc, None, b"# M\n").await;
        store.publish(&other, &moved).await.expect("move the head");
        assert!(matches!(
            store
                .publish_batch(
                    "op-precedence",
                    &live,
                    &[duplicate.clone(), duplicate],
                    None,
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(reason))
                if reason == "duplicate staging credential"
        ));

        // 6 before 7: the moved parent answers before the over-long operation id.
        let stale_doc = entry("precedence-stale");
        let stale = stage_one(&store, &live, &stale_doc, None, b"# S\n").await;
        let later = store.begin_attempt().await.expect("attempt");
        let successor = stage_one(&store, &later, &stale_doc, None, b"# N\n").await;
        store
            .publish(&later, &successor)
            .await
            .expect("move the head");
        let over_long = "a".repeat(crate::knowledge::store::refs::MAX_COMPONENT + 1);
        assert!(matches!(
            store
                .publish_batch(&over_long, &live, std::slice::from_ref(&stale), None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase { .. })
        ));

        // 8 before 9: an existing decision wins over a mismatched lineage id.
        let decided_doc = entry("precedence-decided");
        let decided = stage_one(&store, &live, &decided_doc, None, b"# Decided\n").await;
        store
            .publish_batch("op-decided", &live, &[decided], None, false)
            .await
            .expect("decide");
        let fresh_doc = entry("precedence-fresh");
        let fresh = stage_one(&store, &live, &fresh_doc, None, b"# Fresh\n").await;
        let mismatched = record("op-different", &fresh_doc);
        assert_eq!(
            store
                .publish_batch("op-decided", &live, &[fresh], Some(&mismatched), false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-decided".to_owned()
            ))
        );
        assert!(store
            .lineage("op-different")
            .await
            .expect("lineage")
            .is_none());
    }

    #[tokio::test]
    async fn a_malformed_operation_id_does_not_mask_the_attempts_refusal() {
        let (_dir, store) = store().await;
        let malformed = "a".repeat(crate::knowledge::store::refs::MAX_COMPONENT + 1);
        let live = store.begin_attempt().await.expect("attempt");
        let revoked = store.begin_attempt().await.expect("attempt");
        store.discard(&revoked).await.expect("revoke");
        let unknown = mindcore_spi::knowledge::AttemptCredential("never-issued".to_owned());

        // The attempt answers before the operation id is looked at.
        assert_eq!(
            store
                .publish_batch(&malformed, &revoked, &[], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AttemptRevoked)
        );
        assert_eq!(
            store
                .publish_batch(&malformed, &unknown, &[], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::NotFound(
                "attempt".to_owned()
            ))
        );

        // A live attempt passes that check; the operation fence then refuses the malformed id.
        let document = entry("malformed-op");
        let candidate = stage_one(&store, &live, &document, None, b"# M\n").await;
        assert!(matches!(
            store
                .publish_batch(
                    &malformed,
                    &live,
                    std::slice::from_ref(&candidate),
                    None,
                    false
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(_))
        ));
    }

    #[tokio::test]
    async fn an_already_decided_operation_id_refuses_and_writes_nothing() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("once");
        let candidate = stage_one(&store, &attempt, &document, None, b"# O\n").await;
        store
            .publish_batch(
                "op-once",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");

        let late = store.begin_attempt().await.expect("attempt");
        let other = entry("other");
        let restaged = stage_one(&store, &late, &other, None, b"# Other\n").await;
        assert_eq!(
            store
                .publish_batch("op-once", &late, &[restaged], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-once".to_owned()
            ))
        );
        assert_eq!(store.head(&other).await.expect("head"), None);
    }

    #[tokio::test]
    async fn an_empty_batch_is_invalid_and_a_repeated_credential_is_refused() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        assert_eq!(
            store
                .publish_batch("op-empty", &attempt, &[], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(
                "empty batch".to_owned()
            ))
        );

        let document = entry("repeat");
        let candidate = stage_one(&store, &attempt, &document, None, b"# R\n").await;
        assert_eq!(
            store
                .publish_batch(
                    "op-repeat",
                    &attempt,
                    &[candidate.clone(), candidate],
                    None,
                    false
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(
                "duplicate staging credential".to_owned()
            ))
        );
        assert_eq!(store.head(&document).await.expect("head"), None);
    }

    #[tokio::test]
    async fn a_batch_refuses_a_revoked_attempt_and_an_unknown_one() {
        let (_dir, store) = store().await;
        let document = entry("revoked-batch");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# X\n").await;
        store.discard(&attempt).await.expect("discard");

        assert_eq!(
            store
                .publish_batch("op-revoked", &attempt, &[candidate], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::AttemptRevoked)
        );
        assert_eq!(
            store
                .publish_batch(
                    "op-unknown",
                    &mindcore_spi::knowledge::AttemptCredential("never".to_owned()),
                    &[],
                    None,
                    false
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::NotFound(
                "attempt".to_owned()
            ))
        );
    }

    #[tokio::test]
    async fn a_case_alias_of_one_credential_is_a_duplicate_before_any_write() {
        // The credential's hex case is not significant, so the two spellings name
        // one staged ref. Keying the check on the caller's string would decide the
        // batch and publish the same commit twice.
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("alias");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Alias\n").await;
        let (attempt_id, commit) =
            crate::knowledge::store::refs::parse_staging_credential(&candidate.staging.0)
                .expect("credential");
        let alias = StagedCandidate {
            staging: mindcore_spi::knowledge::StagingCredential(format!(
                "{attempt_id}/{}",
                commit.to_string().to_uppercase()
            )),
            ..candidate.clone()
        };
        assert_ne!(alias.staging.0, candidate.staging.0);

        assert_eq!(
            store
                .publish_batch("op-alias", &attempt, &[candidate, alias], None, false)
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(
                "duplicate staging credential".to_owned()
            ))
        );
        // Refused before the decision and before any head.
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert!(store
            .repo()
            .read_ref(&crate::knowledge::store::refs::batch("op-alias").expect("ref"))
            .expect("read")
            .is_none());
    }

    #[tokio::test]
    async fn a_same_version_different_parent_is_a_moved_parent() {
        // Step 6 compares the exact parent commit. A head at the same *version* but a
        // different object cannot satisfy the swap, so it is `StaleBase` — not a
        // batch that proceeds and then reports `RefBusy` for a lock nobody held.
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("rewound");
        let root = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &root).await.expect("v1");

        let second = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        // Replace the head's version-1 commit with a different object written for the
        // same document: the version stays 1, the identity does not.
        let rival = objects::write_document(
            &store.repo().local(),
            &document,
            "docs/a.md",
            b"# rewritten\n",
            None,
            1,
        )
        .expect("rival");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let parent: gix::hash::ObjectId = root.commit.0.parse().expect("object id");
        assert_eq!(
            store.repo().cas_advance(&name, parent, rival),
            Ok(crate::knowledge::store::Cas::Applied)
        );

        assert_eq!(
            store
                .publish_batch(
                    "op-rewound",
                    &attempt,
                    std::slice::from_ref(&second),
                    None,
                    false
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/rewound".to_owned(),
                expected: 1,
                current: 1,
            })
        );
        assert_eq!(
            store.repo().read_ref(&name).expect("read"),
            Some(rival),
            "the refusal moved nothing"
        );
    }

    // A real thread: the test blocks on the operation gate while the parked writer runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lineage_writer_cannot_attach_after_the_decision() {
        // The writer parks inside its operation fence, past its decision read. The
        // contender's fence attempt is armed before the batch starts, and the writer is
        // released only once that arrival has been observed — so the exclusion window is
        // proven while the writer provably still holds the lock. Removing the writer's
        // fence means no contention ever, which the bounded wait turns into a
        // deterministic failure rather than a scheduling-dependent one.
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let document = entry("late-lineage");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# L\n").await;
        let record = record("op-late-lineage", &document);

        let writer_gate = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::decision_gate_key("op-late-lineage"),
        );
        let writing = {
            let store = std::sync::Arc::clone(&store);
            let record = record.clone();
            tokio::spawn(async move { store.write_lineage(&record).await })
        };
        // The writer now holds the operation fence and is parked inside it.
        writer_gate
            .arrived()
            .expect("the writer is past its decision read");

        // Armed before the batch runs, so the contender cannot miss it.
        let contention_gate = crate::knowledge::store::stage::gate::arm(&format!(
            "contended:{}",
            crate::knowledge::store::stage::fence_gate_key(
                store.repo(),
                "operation-op-late-lineage"
            )
        ));
        let batch = {
            let store = std::sync::Arc::clone(&store);
            let attempt = attempt.clone();
            let candidate = candidate.clone();
            tokio::spawn(async move {
                store
                    .publish_batch(
                        "op-late-lineage",
                        &attempt,
                        std::slice::from_ref(&candidate),
                        None,
                        false,
                    )
                    .await
            })
        };

        // Bounded: with no writer fence the batch never contends, so this is what tells
        // the two worlds apart. The writer is still parked here.
        let contended = contention_gate
            .arrived_within(std::time::Duration::from_secs(2))
            .is_ok();
        writer_gate.release();

        let written = writing.await.expect("task");
        assert!(
            contended,
            "the batch must meet the writer's operation lock while the writer holds it"
        );
        assert_eq!(
            written,
            Ok(()),
            "with the fence in place the writer's record lands first"
        );
        assert!(
            store
                .lineage("op-late-lineage")
                .await
                .expect("lineage")
                .is_some(),
            "the record the writer stored must exist"
        );
        assert!(batch.await.expect("task").expect("decide").is_committed());
    }

    /// A store whose ref edits fail at once when the lock is held, instead of
    /// waiting out gix's own lock timeout. That makes one attempt one compare-and-
    /// swap, which is what lets a test observe the retry budget.
    fn impatient_store(dir: &std::path::Path) -> GitDocumentStore {
        let mut config = std::fs::read_to_string(dir.join("config")).expect("config");
        config.push_str("[core]\n\tfilesRefLockTimeout = 0\n");
        std::fs::write(dir.join("config"), config).expect("config");
        GitDocumentStore::open_raw(dir).expect("store")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_transient_head_lock_is_retried_rather_than_reported_terminal() {
        // A held lock establishes nothing about the head, so it spends an attempt.
        // With the lock released before the second attempt, the batch must publish —
        // an implementation that answers `RefBusy` on the first refusal fails here.
        let dir = tempfile::tempdir().expect("temp dir");
        GitDocumentStore::init(dir.path()).expect("bare repository");
        let store = std::sync::Arc::new(impatient_store(dir.path()));

        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("busy-transient");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Busy\n").await;

        let head = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let lock = dir.path().join(format!("{head}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");

        // Park the retry loop on its first refusal, release the lock, then let it go:
        // the second attempt is the one that publishes.
        let handle = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::busy_gate_key(
                store.repo(),
                &entry("busy-transient"),
                "busy-transient",
                0,
            ),
        );
        let batch = {
            let store = std::sync::Arc::clone(&store);
            let attempt = attempt.clone();
            let candidate = candidate.clone();
            tokio::spawn(async move {
                store
                    .publish_batch(
                        "op-busy-transient",
                        &attempt,
                        std::slice::from_ref(&candidate),
                        None,
                        false,
                    )
                    .await
            })
        };
        handle.arrived().expect("the retry loop reached the gate");
        std::fs::remove_file(&lock).expect("release the lock");
        handle.release();
        let outcome = batch.await.expect("task").expect("the batch decides");

        assert_eq!(
            outcome.outcomes,
            vec![PublishOutcome::Published {
                document: document.clone(),
                version: 1,
                commit: candidate.commit.clone(),
            }],
            "a transient lock must not be reported as terminal RefBusy"
        );
    }

    #[tokio::test]
    async fn a_head_lock_held_past_the_budget_is_ref_busy_not_terminal() {
        // A lock that outlives the whole budget spends every attempt, and the head
        // must still be untouched: `RefBusy` is a retryable outcome, not a
        // publication.
        let dir = tempfile::tempdir().expect("temp dir");
        GitDocumentStore::init(dir.path()).expect("bare repository");
        let store = impatient_store(dir.path());

        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("busy");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Busy\n").await;

        let head = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let lock = dir.path().join(format!("{head}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");

        let outcome = store
            .publish_batch(
                "op-busy",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("the batch decides");
        std::fs::remove_file(&lock).expect("release");

        assert_eq!(
            outcome.outcomes,
            vec![PublishOutcome::Unpublished {
                document,
                reason: UnpublishedReason::RefBusy,
            }]
        );
        assert!(!outcome.is_committed());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_operation_lock_is_released_before_the_head_swaps() {
        // After the decision the operation lock has done its work. A same-id lineage
        // writer must be refused promptly — `AlreadyExists`, not blocked behind this
        // batch's per-document swaps. Holding the lock through publication looks
        // correct and is only slower, so the test observes the release instead: it
        // arms a gate on the second target's swap, then writes lineage and requires an
        // answer while the batch is still mid-publication.
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let first_doc = entry("release-a");
        let second_doc = entry("release-b");
        let first = stage_one(&store, &attempt, &first_doc, None, b"# A\n").await;
        let second = stage_one(&store, &attempt, &second_doc, None, b"# B\n").await;

        let handle = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::head_cas_gate_key(
                store.repo(),
                &entry("release-b"),
                "release-b",
            ),
        );
        let batch = {
            let store = std::sync::Arc::clone(&store);
            let attempt = attempt.clone();
            tokio::spawn(async move {
                store
                    .publish_batch("op-release", &attempt, &[first, second], None, false)
                    .await
            })
        };
        handle.arrived().expect("the batch is mid-publication");

        // While the batch is parked on its second swap, a same-id writer must answer at
        // once: the operation lock was released at the decision.
        let record = record("op-release", &first_doc);
        let started = std::time::Instant::now();
        let answer = store.write_lineage(&record).await;
        assert_eq!(
            answer,
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-release".to_owned()
            ))
        );
        // The batch is still parked, so a blocked writer could not have finished at
        // all; this pins that it did not merely win a race with an unparked batch.
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "the writer waited {elapsed:?}, so the operation lock was still held",
            elapsed = started.elapsed()
        );
        handle.release();
        batch.await.expect("task").expect("batch");
    }

    #[tokio::test]
    async fn a_sixty_four_byte_operation_id_decides() {
        // An operation id may be 64 bytes and `enc` expands one byte to three, so the
        // fence file is named from a digest rather than the encoded id. Before that,
        // every id of 55 bytes or more was refused by the fence before the seam's own
        // checks ran.
        let (_dir, store) = store().await;
        let operation = "o".repeat(64);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("long-op");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Long\n").await;

        let outcome = store
            .publish_batch(
                &operation,
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("a 64-byte operation id is legal");
        assert!(outcome.is_committed());
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
    }

    #[tokio::test]
    async fn an_outcome_is_classified_by_reachability_after_a_real_decision() {
        // Post-decision classification inside one real batch: the first candidate
        // publishes v2 and the second, whose parent the batch itself moved, is
        // `HeadMoved`. Then a later version makes v2 a superseded ancestor, which the
        // first-parent walk still reports as published.
        let (_dir, store) = store().await;
        let document = entry("superseded");
        let attempt = store.begin_attempt().await.expect("attempt");
        let v1 = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &v1).await.expect("v1");

        let second = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        let third = stage_one(&store, &attempt, &document, Some(1), b"# C\n").await;
        let outcome = store
            .publish_batch(
                "op-superseded",
                &attempt,
                &[second.clone(), third],
                None,
                false,
            )
            .await
            .expect("decide");
        assert_eq!(
            outcome.outcomes,
            vec![
                PublishOutcome::Published {
                    document: document.clone(),
                    version: 2,
                    commit: second.commit.clone(),
                },
                PublishOutcome::Unpublished {
                    document: document.clone(),
                    reason: UnpublishedReason::HeadMoved,
                },
            ]
        );

        let v3 = stage_one(&store, &attempt, &document, Some(2), b"# D\n").await;
        store.publish(&attempt, &v3).await.expect("v3");
        let head = store
            .repo()
            .read_ref(&crate::knowledge::store::refs::document_head(&document).expect("ref"))
            .expect("read")
            .expect("head");
        assert!(
            is_ancestor(
                store.repo(),
                head,
                second.commit.0.parse().expect("object id")
            )
            .expect("walk"),
            "a superseded candidate is still on the head's first-parent chain"
        );
    }

    #[tokio::test]
    async fn list_refs_walks_only_the_named_namespace() {
        // Behaviour, not cost: the listing returns the namespace's own refs and
        // nothing from its siblings. The trailing slash on the scope additionally makes
        // gix start the *walk* at the namespace directory, which this cannot observe —
        // a filtered walk returns the same rows. That part is asserted only by the
        // scope string itself; this test cannot observe the walk start.
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        // A document head and a staging ref are siblings of `batch/`.
        let document = entry("scoped");
        let candidate = stage_one(&store, &attempt, &document, None, b"# S\n").await;
        assert!(candidate.version == 1);

        let listed = store
            .repo()
            .list_refs("refs/mindcore/batch/")
            .expect("listing");
        assert!(
            listed.is_empty(),
            "a sibling staging and head ref must not appear: {listed:?}"
        );
    }

    #[tokio::test]
    async fn every_lost_swap_resolves_from_the_head_including_the_last() {
        // `resolve_outcome` is what both the ordinary lost swap and the last busy
        // refusal call, so its three answers are the property the retry budget relies
        // on. Each is exercised against a real head state rather than by counting loop
        // iterations.
        let (_dir, store) = store().await;
        let document = entry("classify");
        let attempt = store.begin_attempt().await.expect("attempt");
        let v1 = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &v1).await.expect("v1");
        let v2 = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        store.publish(&attempt, &v2).await.expect("v2");

        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let head = store.repo().read_ref(&name).expect("read").expect("head");
        let v1_commit: gix::hash::ObjectId = v1.commit.0.parse().expect("object id");
        let v2_commit: gix::hash::ObjectId = v2.commit.0.parse().expect("object id");

        // The candidate is the head: published.
        assert!(matches!(
            resolve_outcome(store.repo(), &document, v2_commit, 2, Some(v1_commit))
                .expect("resolve"),
            Resolution::Published
        ));
        // A superseded ancestor of the head: published.
        assert!(matches!(
            resolve_outcome(store.repo(), &document, v1_commit, 1, None).expect("resolve"),
            Resolution::Published
        ));
        // A staged-but-unpublished candidate whose recorded parent is the head:
        // retry. It is neither the head nor on its chain, so the parent is what
        // decides.
        let pending = stage_one(&store, &attempt, &document, Some(2), b"# C\n").await;
        let pending_commit: gix::hash::ObjectId = pending.commit.0.parse().expect("object id");
        assert!(!is_ancestor(store.repo(), head, pending_commit).expect("walk"));
        assert!(matches!(
            resolve_outcome(store.repo(), &document, pending_commit, 3, Some(head))
                .expect("resolve"),
            Resolution::Retry
        ));
        // The same candidate with a recorded parent that is no longer the head: the
        // lock was released but the head moved on, so the outcome is `HeadMoved`.
        assert!(matches!(
            resolve_outcome(store.repo(), &document, pending_commit, 3, Some(v1_commit))
                .expect("resolve"),
            Resolution::Unpublished(UnpublishedReason::HeadMoved)
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_head_moved_after_the_final_busy_is_head_moved_not_ref_busy() {
        // The head changes while the last attempt's lock is held, so the final refusal
        // must classify the *head*. An independent target is published first, so a
        // tail that reported `RefBusy` for the second target would also be visible in
        // the first outcome.
        //
        // Every gate is armed before the batch starts: a worker that reached an unarmed
        // key would be a no-op and the test would wait for an arrival that never comes.
        let dir = tempfile::tempdir().expect("temp dir");
        GitDocumentStore::init(dir.path()).expect("bare repository");
        let store = std::sync::Arc::new(impatient_store(dir.path()));

        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("final-busy-first");
        let document = entry("final-busy");
        let first_candidate = stage_one(&store, &attempt, &first, None, b"# First\n").await;
        let candidate = stage_one(&store, &attempt, &document, None, b"# F\n").await;
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        let lock = dir.path().join(format!("{name}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held throughout").expect("lock");

        let mut rival_id = None;
        let gates: Vec<_> = (0..3)
            .map(|index| {
                crate::knowledge::store::stage::gate::arm(
                    &crate::knowledge::store::stage::busy_gate_key(
                        store.repo(),
                        &entry("final-busy"),
                        "final-busy",
                        index,
                    ),
                )
            })
            .collect();

        let batch = {
            let store = std::sync::Arc::clone(&store);
            let attempt = attempt.clone();
            let first_candidate = first_candidate.clone();
            let candidate = candidate.clone();
            tokio::spawn(async move {
                store
                    .publish_batch(
                        "op-final-busy",
                        &attempt,
                        &[first_candidate, candidate],
                        None,
                        false,
                    )
                    .await
            })
        };

        for (index, gate) in gates.into_iter().enumerate() {
            gate.arrived().expect("a refusal");
            if index == 2 {
                // Another writer takes the document to a different version while the
                // last lock is still held.
                let other = GitDocumentStore::open_raw(dir.path()).expect("handle");
                let rival = objects::write_document(
                    &other.repo().local(),
                    &document,
                    "docs/a.md",
                    b"# rival\n",
                    None,
                    1,
                )
                .expect("rival");
                rival_id = Some(rival);
                std::fs::remove_file(&lock).expect("release for the rival");
                other
                    .repo()
                    .cas_create(&name, rival)
                    .expect("the rival takes the head");
                std::fs::write(&lock, b"held again").expect("re-lock");
            }
            gate.release();
        }
        let outcome = batch.await.expect("task").expect("batch");
        std::fs::remove_file(&lock).expect("release");

        assert_eq!(
            outcome.outcomes,
            vec![
                PublishOutcome::Published {
                    document: first.clone(),
                    version: 1,
                    commit: first_candidate.commit.clone(),
                },
                PublishOutcome::Unpublished {
                    document: document.clone(),
                    reason: UnpublishedReason::HeadMoved,
                },
            ],
            "the first target publishes and the last refusal classifies the moved head"
        );
        // The head must still be the contender's own commit bytes, not merely a head at
        // the same version: a version-only check would accept any v1 rewrite.
        assert_eq!(
            store.repo().read_ref(&name).expect("read"),
            rival_id,
            "the rival's commit is what the batch left at the head"
        );
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_same_version_different_parent_after_the_decision_is_head_moved() {
        // Post-decision, not pre-decision. The head carries version 1 but is replaced by
        // a different v1 object while this batch's version-2 candidate is waiting, so a
        // version comparison sees "same version" where the recorded parent is gone.
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("post-decision-parent");
        let v1 = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &v1).await.expect("v1");
        let v1_commit: gix::hash::ObjectId = v1.commit.0.parse().expect("object id");

        let candidate = stage_one(&store, &attempt, &document, Some(1), b"# C\n").await;
        let candidate_commit: gix::hash::ObjectId = candidate.commit.0.parse().expect("object id");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");

        let handle = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::head_cas_gate_key(
                store.repo(),
                &entry("post-decision-parent"),
                "post-decision-parent",
            ),
        );
        let batch = {
            let store = std::sync::Arc::clone(&store);
            let attempt = attempt.clone();
            let candidate = candidate.clone();
            tokio::spawn(async move {
                store
                    .publish_batch(
                        "op-post-decision-parent",
                        &attempt,
                        std::slice::from_ref(&candidate),
                        None,
                        false,
                    )
                    .await
            })
        };
        handle.arrived().expect("the decision was taken");
        let rival = objects::write_document(
            &store.repo().local(),
            &document,
            "docs/a.md",
            b"# rewritten v1\n",
            None,
            1,
        )
        .expect("rival v1");
        assert_eq!(
            store.repo().cas_advance(&name, v1_commit, rival),
            Ok(crate::knowledge::store::Cas::Applied)
        );
        handle.release();
        let outcome = batch.await.expect("task").expect("batch");

        assert_eq!(
            outcome.outcomes,
            vec![PublishOutcome::Unpublished {
                document: document.clone(),
                reason: UnpublishedReason::HeadMoved,
            }],
            "the recorded parent is gone even though version 1 is still the head"
        );
        assert_eq!(
            store.repo().read_ref(&name).expect("read"),
            Some(rival),
            "the batch moved nothing"
        );
        assert!(!is_ancestor(store.repo(), rival, candidate_commit).expect("walk"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_candidate_superseded_by_a_later_version_is_published() {
        // The batch tail itself must return `Published` for a superseded candidate. The
        // v2 batch is parked after its decision and before its own target swap, the head
        // is advanced *through that exact v2 commit* to v3, and the batch then runs its
        // swap: the candidate is neither head nor parent, only an ancestor, so only the
        // reachability branch can answer `Published`.
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("superseded-by-later");
        let v1 = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &v1).await.expect("v1");
        let v1_commit: gix::hash::ObjectId = v1.commit.0.parse().expect("object id");

        let v2 = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        let v2_commit: gix::hash::ObjectId = v2.commit.0.parse().expect("object id");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");

        let gate = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::head_cas_gate_key(
                store.repo(),
                &entry("superseded-by-later"),
                "superseded-by-later",
            ),
        );
        let batch = {
            let store = std::sync::Arc::clone(&store);
            let attempt = attempt.clone();
            let v2 = v2.clone();
            tokio::spawn(async move {
                store
                    .publish_batch(
                        "op-superseded-by-later",
                        &attempt,
                        std::slice::from_ref(&v2),
                        None,
                        false,
                    )
                    .await
            })
        };
        gate.arrived().expect("the v2 batch decided");

        // Advance the head through the exact v2 commit to a v3 written here, so the
        // batch's candidate is a genuine ancestor of the head when its swap runs.
        let v3 = objects::write_document(
            &store.repo().local(),
            &document,
            "docs/a.md",
            b"# C\n",
            Some(v2_commit),
            3,
        )
        .expect("v3");
        // v2 must land first, then v3 on top, so the chain is v1 <- v2 <- v3.
        assert_eq!(
            store.repo().cas_advance(&name, v1_commit, v2_commit),
            Ok(crate::knowledge::store::Cas::Applied)
        );
        assert_eq!(
            store.repo().cas_advance(&name, v2_commit, v3),
            Ok(crate::knowledge::store::Cas::Applied)
        );
        gate.release();
        let outcome = batch.await.expect("task").expect("batch");

        assert_eq!(
            outcome.outcomes,
            vec![PublishOutcome::Published {
                document: document.clone(),
                version: 2,
                commit: v2.commit.clone(),
            }],
            "a superseded candidate is Published by reachability, through the batch tail"
        );
        assert_eq!(
            store.repo().read_ref(&name).expect("read"),
            Some(v3),
            "the later version stays head"
        );
    }

    #[tokio::test]
    async fn an_illegal_operation_id_is_refused_before_any_lock_file() {
        // The id is validated through the same encoder the operation refs use, so an
        // over-long id refuses the way the seam says and leaves nothing behind. Validating
        // after the fence file was created left a file for every bad id.
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("bad-op");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Bad\n").await;

        let overlong = "x".repeat(65);
        assert_eq!(
            store
                .publish_batch(
                    &overlong,
                    &attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    false,
                )
                .await,
            Err(mindcore_spi::knowledge::KnowledgeError::InvalidDocument(
                "operation id must be 1 to 64 bytes".to_owned()
            ))
        );
        // No decision, no head, and no fence file for the bad id.
        assert_eq!(store.head(&document).await.expect("head"), None);
        let locks = dir.path().join("mindcore-locks");
        let files: Vec<_> = std::fs::read_dir(&locks)
            .expect("lock dir")
            .map(|entry| entry.expect("entry").file_name())
            .collect();
        // The attempt's own fence is legitimate; nothing else may exist.
        assert_eq!(
            files.len(),
            1,
            "an illegal operation id must not leave a fence file: {files:?}"
        );
    }

    /// A decision record whose `expected_parent` disagrees with the candidate
    /// commit's actual parent is refused, even when every other field matches.
    ///
    /// The commit is address-bound and version-bound, so only the parent can be wrong; the check
    /// is what stops a record from binding a candidate into a history it does not belong to.
    #[tokio::test]
    async fn a_candidate_whose_recorded_parent_differs_from_its_own_is_refused() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("parent-binding");
        let root = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &root).await.expect("v1");
        let second = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        let second_commit: gix::hash::ObjectId = second.commit.0.parse().expect("object id");
        let root_commit: gix::hash::ObjectId = root.commit.0.parse().expect("object id");

        // The commit's real parent is the root; the record claims none.
        assert!(matches!(
            super::verify_candidate(store.repo(), &document, second_commit, 2, None),
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(ref message))
                if message.contains("has parent")
        ));
        // And with the true parent it passes.
        super::verify_candidate(store.repo(), &document, second_commit, 2, Some(root_commit))
            .expect("the true parent binds");
    }

    /// Strict parent equality: a merge commit is not a knowledge document.
    ///
    /// A candidate whose commit carries two parents cannot be a document version even when its first
    /// parent is the recorded one, so the check compares the whole parent list.
    #[tokio::test]
    async fn a_candidate_with_extra_parents_is_refused() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("merge-candidate");
        let root = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &root).await.expect("v1");
        let root_commit: gix::hash::ObjectId = root.commit.0.parse().expect("object id");

        // A commit with the right address, version and first parent, but two parents.
        let tree = objects::single_entry_tree(
            &store.repo().local(),
            "a.md",
            store
                .repo()
                .local()
                .write_blob(b"# B\n")
                .expect("blob")
                .detach(),
        )
        .expect("tree");
        let signature = gix::actor::SignatureRef {
            name: "fixture".into(),
            email: "fixture@invalid".into(),
            time: "0 +0000",
        };
        let message = format!(
            "mindcore document v2\n\nDocument-Version: 2\nDocument-State: live\n\
             Document-Address: {}/{}\n",
            crate::knowledge::store::refs::enc("collection", document.collection.as_bytes())
                .expect("enc"),
            crate::knowledge::store::refs::enc("entry id", document.entry_id.as_bytes())
                .expect("enc")
        );
        let merged = store
            .repo()
            .local()
            .new_commit_as(
                signature,
                signature,
                message,
                tree,
                vec![
                    root_commit,
                    gix::hash::ObjectId::null(gix::hash::Kind::Sha1),
                ],
            )
            .expect("merge commit")
            .id()
            .detach();

        assert!(
            matches!(
                super::verify_candidate(store.repo(), &document, merged, 2, Some(root_commit)),
                Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(ref message))
                    if message.contains("parents")
            ),
            "a two-parent candidate is not a document version"
        );
    }
}
