//! The retained lineage record at `lineage/<op>`.
//!
//! One JSON blob in one record commit: the seam's `LineageRecord`, serialised as
//! `{"operation_id", "bindings": [{"document": {"collection", "entry_id"},
//! "from_section", "to_section"}]}`. The record commit uses the fixed identity and
//! timestamp zero, so the same record content yields the same object id and a
//! retried write is idempotent.
//!
//! The ref is deleted never. A record written for an operation that never decides
//! is retained too: it is one small object, and no attempt is recorded on it to
//! make collection possible.
//!
//! Task 3 adds the guard that a decided operation id may not acquire a record
//! afterwards; nothing here can decide a batch yet.

use mindcore_spi::knowledge::{DocumentRef, KnowledgeError, LineageBinding, LineageRecord};
use serde::{Deserialize, Serialize};

use super::objects;
use super::{refs, Cas, Precondition, Repo};

#[derive(Serialize, Deserialize)]
struct StoredRecord {
    operation_id: String,
    bindings: Vec<StoredBinding>,
}

#[derive(Serialize, Deserialize)]
struct StoredBinding {
    document: StoredDocument,
    from_section: String,
    to_section: String,
}

#[derive(Serialize, Deserialize)]
struct StoredDocument {
    collection: String,
    entry_id: String,
}

impl StoredRecord {
    fn of(record: &LineageRecord) -> Self {
        Self {
            operation_id: record.operation_id.clone(),
            bindings: record
                .bindings
                .iter()
                .map(|binding| StoredBinding {
                    document: StoredDocument {
                        collection: binding.document.collection.clone(),
                        entry_id: binding.document.entry_id.clone(),
                    },
                    from_section: binding.from_section.clone(),
                    to_section: binding.to_section.clone(),
                })
                .collect(),
        }
    }

    fn into_record(self) -> LineageRecord {
        LineageRecord {
            operation_id: self.operation_id,
            bindings: self
                .bindings
                .into_iter()
                .map(|binding| LineageBinding {
                    document: DocumentRef {
                        collection: binding.document.collection,
                        entry_id: binding.document.entry_id,
                    },
                    from_section: binding.from_section,
                    to_section: binding.to_section,
                })
                .collect(),
        }
    }
}

/// `write_lineage`: an identical record is idempotent, a different one conflicts.
pub async fn write(repo: &Repo, record: &LineageRecord) -> Result<(), KnowledgeError> {
    // The decision check and the record's own ref create must be one step. A batch
    // decides under this same operation fence, so a writer that observed "no
    // decision" cannot pause and create `lineage/<op>` after a batch decided.
    // The seam carries no shape: a lineage record's `operation_id` is a bare 018 id, never a
    // principal-qualified one. Parsing it would silently redirect a digest-shaped bare id.
    let operation = refs::OperationId::bare(&record.operation_id)?;
    let _fence = super::stage::OperationFence::acquire(repo, &operation)?;
    write_fenced(repo, record, &operation).await
}

/// The body of [`write`] with the caller already holding the operation's fence.
///
/// [`require_stored`] is called from inside a batch, which holds the fence itself, so
/// it must not try to take it again: the lock is not re-entrant and the second
/// acquire would block on the first.
async fn write_fenced(
    repo: &Repo,
    record: &LineageRecord,
    operation: &refs::OperationId,
) -> Result<(), KnowledgeError> {
    // The point a race test needs: after the decision read, before the record's ref
    // is created. It sits outside the fence, so removing the fence does not remove the
    // hook a test synchronises on — the hook stays reachable and the failure becomes
    // the late record. The read below is the one the fence makes conclusive.
    #[cfg(test)]
    if !decided_of(repo, operation)? {
        // Parks: the test holds the writer here, inside its operation fence, until the
        // contender has been seen contending. Signalling without waiting would let the
        // writer finish before the batch ever tried the lock, which is scheduling
        // dependent and can pass without the fence.
        super::stage::gate::wait(&super::stage::decision_gate_key(&record.operation_id));
    }
    // A decided operation id may not acquire a record afterwards: the record must be
    // stored before the decision, so attaching one late would describe a decision that
    // never saw it. Re-read after the gate, which is what the fence protects.
    if decided_of(repo, operation)? {
        return Err(KnowledgeError::AlreadyExists(record.operation_id.clone()));
    }
    if let Some(existing) = read_of(repo, operation).await? {
        return if existing == *record {
            Ok(())
        } else {
            Err(KnowledgeError::AlreadyExists(record.operation_id.clone()))
        };
    }
    let bytes = serde_json::to_vec(&StoredRecord::of(record)).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("serialising lineage record: {error}"))
    })?;
    let blob = repo
        .local()
        .write_blob(&bytes)
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))?
        .detach();
    // One blob at the leaf `lineage.json`, so the record commit's tree carries the
    // record and nothing else.
    let tree = objects::single_entry_tree(&repo.local(), "lineage.json", blob)?;
    let commit = objects::record_commit_with_tree(&repo.local(), "mindcore lineage\n", tree)?;
    match repo.cas_create(&refs::lineage_of(operation)?, commit)? {
        Cas::Applied => Ok(()),
        // A concurrent writer of the same id: an identical record is still the
        // idempotent answer, a different one is the conflict.
        Cas::Refused(Precondition::Exists) => match read_of(repo, operation).await? {
            Some(existing) if existing == *record => Ok(()),
            _ => Err(KnowledgeError::AlreadyExists(record.operation_id.clone())),
        },
        Cas::Refused(other) => Err(super::stage::busy(other)),
    }
}

/// Whether `operation` already decided a batch or settled one.
pub(crate) fn decided(repo: &Repo, operation: &refs::OperationId) -> Result<bool, KnowledgeError> {
    decided_of(repo, operation)
}

/// [`decided`] for a shape-carrying id.
fn decided_of(repo: &Repo, operation: &refs::OperationId) -> Result<bool, KnowledgeError> {
    Ok(repo.read_ref(&refs::batch_of(operation)?)?.is_some()
        || repo.read_ref(&refs::settled_of(operation)?)?.is_some())
}

/// The precondition a batch's step 9 states: the record must be stored, and it must
/// be exactly the one the caller named.
///
/// The seam's `write_lineage` already refuses a conflicting record and is idempotent
/// for an identical one, so writing through it is that check plus persistence. A
/// record that names an already-decided operation id is refused there for the same
/// reason a direct call is: the decision never used it.
///
/// `operation` is the batch's own typed id: the record's `operation_id` field is the caller's
/// spelling of it (checked equal by the batch) and is never parsed for shape.
pub async fn require_stored(
    repo: &Repo,
    record: &LineageRecord,
    operation: &refs::OperationId,
) -> Result<(), KnowledgeError> {
    write_fenced(repo, record, operation).await
}

/// `lineage`: the retained record, or `None` when the operation has none.
pub async fn read(
    repo: &Repo,
    operation_id: &str,
) -> Result<Option<LineageRecord>, KnowledgeError> {
    // The seam string is a bare id (018 layout); it is never parsed as a qualified one.
    let operation = refs::OperationId::bare(operation_id)?;
    read_of(repo, &operation).await
}

/// [`read`] for a shape-carrying id: the concrete qualified path's idempotent read.
async fn read_of(
    repo: &Repo,
    operation: &refs::OperationId,
) -> Result<Option<LineageRecord>, KnowledgeError> {
    let name = refs::lineage_of(operation)?;
    let Some(commit) = repo.read_ref(&name)? else {
        return Ok(None);
    };
    let bytes = objects::read_record_bytes(&repo.local(), &name, commit)?;
    let stored: StoredRecord = serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("lineage record {}: {error}", operation.key()))
    })?;
    Ok(Some(stored.into_record()))
}
