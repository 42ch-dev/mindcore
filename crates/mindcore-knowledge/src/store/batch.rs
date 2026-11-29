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
    AttemptCredential, BatchCredential, BatchOutcome, DocumentRef, KnowledgeError, LineageRecord,
    PublishOutcome, StagedCandidate, UnpublishedReason,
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

/// `publish_batch`: decide once, then publish each target by its own compare-and-swap.
pub async fn publish_batch(
    repo: &Repo,
    operation_id: &str,
    attempt: &AttemptCredential,
    candidates: &[StagedCandidate],
    record: Option<&LineageRecord>,
    require_atomic: bool,
) -> Result<BatchOutcome, KnowledgeError> {
    // Steps 1–3, before the fence: they consult no ref this call would edit, and a
    // refusal must not create the fence file.
    stage::require_live(repo, attempt)?;
    if require_atomic && !capabilities().atomic_multi_publish {
        return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
    }
    if candidates.is_empty() {
        return Err(KnowledgeError::InvalidDocument("empty batch".to_owned()));
    }

    let _fence = stage::Fence::acquire(repo, &attempt.0)?;
    stage::require_live(repo, attempt)?;
    // The decision is keyed by an operation, not by this attempt: a lineage writer
    // for the same id, or a second batch on another attempt, must be ordered against
    // it. Taken after the attempt fence and dropped before the outcomes, so the two
    // locks never nest in the other order.
    let _operation = stage::OperationFence::acquire(repo, operation_id)?;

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

    // Step 7: a decision ref that already exists, from this call or from a settled
    // operation, refuses the id outright.
    if lineage::decided(repo, operation_id)? {
        return Err(KnowledgeError::AlreadyExists(operation_id.to_owned()));
    }

    // Steps 8 and 9: the lineage record the caller names must be the one this
    // operation will decide under, and it must be stored before the decision.
    if let Some(record) = record {
        if record.operation_id != operation_id {
            return Err(KnowledgeError::InvalidDocument(
                "lineage operation id".to_owned(),
            ));
        }
        lineage::require_stored(repo, record).await?;
    }

    // Step 10, the decision: the record commit first, then the ref. A crash between
    // them leaves an unreachable object and an undecided operation whose staging set
    // is intact, so the caller retries the same operation id.
    let decision = decide(repo, operation_id, attempt, &targets)?;
    match repo.cas_create(&refs::batch(operation_id)?, decision)? {
        Cas::Applied => {}
        // A concurrent decider of the same id: its ref is the answer.
        Cas::Refused(Precondition::Exists) => {
            return Err(KnowledgeError::AlreadyExists(operation_id.to_owned()))
        }
        Cas::Refused(other) => return Err(stage::busy(other)),
    }

    // Step 11: one head compare-and-swap per target, in input order, and the
    // staging refs stay exactly where they are.
    let mut outcomes = Vec::with_capacity(targets.len());
    for target in &targets {
        outcomes.push(publish_target(repo, target)?);
    }
    Ok(BatchOutcome {
        batch: BatchCredential(operation_id.to_owned()),
        outcomes,
    })
}

/// Step 11 for one target, with the spec's outcome resolution after a lost swap.
fn publish_target(repo: &Repo, target: &Target<'_>) -> Result<PublishOutcome, KnowledgeError> {
    let document = &target.candidate.document;
    let commit = target.staged.commit;
    let name = refs::document_head(document)?;

    for _ in 0..CAS_ATTEMPTS {
        let current = repo.read_ref(&name)?;
        let applied = match (&current, target.staged.parent) {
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
        match applied {
            Cas::Applied => {
                return Ok(PublishOutcome::Published {
                    document: document.clone(),
                    version: target.staged.trailers.version,
                    commit: target.candidate.commit.clone(),
                })
            }
            // A held lock establishes nothing about the value, so it spends an
            // attempt and the loop re-reads the head; the spec's budget is three.
            Cas::Refused(Precondition::Busy) => {
                #[cfg(test)]
                stage::gate::wait(&format!("cas-busy:{}", document.entry_id));
                continue;
            }
            Cas::Refused(_) => match resolve_outcome(repo, document, commit, target.staged.parent)?
            {
                Resolution::Published => {
                    return Ok(PublishOutcome::Published {
                        document: document.clone(),
                        version: target.staged.trailers.version,
                        commit: target.candidate.commit.clone(),
                    })
                }
                Resolution::Retry => continue,
                Resolution::Unpublished(reason) => return Ok(unpublished(document, reason)),
            },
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

fn resolve_outcome(
    repo: &Repo,
    document: &DocumentRef,
    commit: gix::hash::ObjectId,
    parent: Option<gix::hash::ObjectId>,
) -> Result<Resolution, KnowledgeError> {
    let Some(head) = repo.read_ref(&refs::document_head(document)?)? else {
        // No head at all: a root expected it, so the create is retried; a later
        // version expected one, so the document is gone.
        return Ok(if parent.is_none() {
            Resolution::Retry
        } else {
            Resolution::Unpublished(UnpublishedReason::NotFound)
        });
    };
    if head == commit || is_ancestor(repo, head, commit)? {
        // The candidate is the head or was superseded by a later version, which is
        // still a publication.
        return Ok(Resolution::Published);
    }
    // The recorded parent is the object the swap names, so its identity is what
    // decides "still current" — not the version it happened to carry.
    Ok(if Some(head) == parent {
        Resolution::Retry
    } else {
        Resolution::Unpublished(UnpublishedReason::HeadMoved)
    })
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

/// The batch record: its commit, and the ref the decision creates.
///
/// Deterministic, so a retried write of the same decision yields the same object id.
fn decide(
    repo: &Repo,
    operation_id: &str,
    attempt: &AttemptCredential,
    targets: &[Target<'_>],
) -> Result<gix::hash::ObjectId, KnowledgeError> {
    let record = BatchRecord {
        operation_id,
        attempt: &attempt.0,
        targets: targets
            .iter()
            .map(|target| BatchTarget {
                collection: &target.candidate.document.collection,
                entry_id: &target.candidate.document.entry_id,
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

/// `{"operation_id", "attempt", "targets": [{"collection", "entry_id", "version",
/// "commit", "expected_parent"}]}`, targets in input order and `expected_parent`
/// null for a create.
#[derive(serde::Serialize)]
struct BatchRecord<'a> {
    operation_id: &'a str,
    attempt: &'a str,
    targets: Vec<BatchTarget<'a>>,
}

#[derive(serde::Serialize)]
struct BatchTarget<'a> {
    collection: &'a str,
    entry_id: &'a str,
    version: u64,
    commit: String,
    expected_parent: Option<String>,
}

/// Whether `attempt` decided any batch, and if so which operation.
///
/// Recovery and `discard` both ask this; one scan of the `batch/` namespace answers
/// it, and a decision ref holds exactly one record.
pub fn decided_operation(repo: &Repo, attempt: &str) -> Result<Option<String>, KnowledgeError> {
    for (name, commit) in repo.list_refs(&format!("{}/batch/", refs::ROOT))? {
        let bytes = objects::read_document(&repo.local(), commit)?;
        let record: serde_json::Value = serde_json::from_slice(&bytes).map_err(|error| {
            KnowledgeError::ProviderFailed(format!("batch record {name}: {error}"))
        })?;
        if record.get("attempt").and_then(|value| value.as_str()) == Some(attempt) {
            let operation = record
                .get("operation_id")
                .and_then(|value| value.as_str())
                .ok_or_else(|| {
                    KnowledgeError::ProviderFailed(format!(
                        "batch record {name} has no operation id"
                    ))
                })?;
            return Ok(Some(operation.to_owned()));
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
        DocumentRef, DocumentStore, LineageBinding, LineageRecord, PublishOutcome, StageRequest,
        StagedCandidate, UnpublishedReason,
    };

    use super::super::GitDocumentStore;
    use super::CAPABILITY_ATOMIC;
    use crate::store::objects;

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
            }],
        }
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
            .read_ref(&crate::store::refs::batch("op-strict").expect("ref"))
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
            crate::store::refs::parse_staging_credential(&candidate.staging.0).expect("credential");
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
            .read_ref(&crate::store::refs::batch("op-alias").expect("ref"))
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
        let name = crate::store::refs::document_head(&document).expect("ref");
        let parent: gix::hash::ObjectId = root.commit.0.parse().expect("object id");
        assert_eq!(
            store.repo().cas_advance(&name, parent, rival),
            Ok(crate::store::Cas::Applied)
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
        // The decision check and the record's ref create are one step under the
        // operation fence. Park the writer after it has read "no decision" and let a
        // batch decide the same id: the writer must then answer `AlreadyExists` and
        // create nothing.
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let document = entry("late-lineage");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# L\n").await;
        let record = record("op-late-lineage", &document);

        let handle = crate::store::stage::gate::arm(&crate::store::stage::fence_gate_key(
            "operation-op-late-lineage",
        ));
        let writing = {
            let store = std::sync::Arc::clone(&store);
            let record = record.clone();
            tokio::spawn(async move { store.write_lineage(&record).await })
        };
        handle.arrived().expect("the writer reached the gate");

        // The batch decides under the same fence; it does not need the record.
        store
            .publish_batch(
                "op-late-lineage",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                false,
            )
            .await
            .expect("decide");
        handle.release();

        assert_eq!(
            writing.await.expect("task"),
            Err(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                "op-late-lineage".to_owned()
            )),
            "a decided operation id must not acquire a record afterwards"
        );
        assert_eq!(
            store.lineage("op-late-lineage").await.expect("lineage"),
            None,
            "the refused write persisted nothing"
        );
    }

    /// A store whose ref edits fail at once when the lock is held, instead of
    /// waiting out gix's own lock timeout. That makes one attempt one compare-and-
    /// swap, which is what lets a test observe the retry budget.
    fn impatient_store(dir: &std::path::Path) -> GitDocumentStore {
        let mut config = std::fs::read_to_string(dir.join("config")).expect("config");
        config.push_str("[core]\n\tfilesRefLockTimeout = 0\n");
        std::fs::write(dir.join("config"), config).expect("config");
        GitDocumentStore::open(dir).expect("store")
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

        let head = crate::store::refs::document_head(&document).expect("ref");
        let lock = dir.path().join(format!("{head}.lock"));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");

        // Park the retry loop on its first refusal, release the lock, then let it go:
        // the second attempt is the one that publishes.
        let handle = crate::store::stage::gate::arm("cas-busy:busy-transient");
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

        let head = crate::store::refs::document_head(&document).expect("ref");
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
}
