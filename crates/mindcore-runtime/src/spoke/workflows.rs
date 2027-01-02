//! The workflow binding: `memory.recall` plus the admitted knowledge read on the
//! caller's own transaction, projected onto the SPI's DTO-only seam.
//!
//! The adapter never opens or commits a transaction across provider work: one
//! call reads and returns, so an embedder, reasoner or policy hook runs with no
//! transaction open and the workflow can revalidate afterwards.

use std::collections::HashSet;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use mindcore_base::boundary::CallerId;
#[cfg(feature = "deliberation")]
use mindcore_base::cognition::CARRIER_NAMESPACE;
use mindcore_base::cognition::{carrier_records, derive_mind_state, mind_state_value, MindError};
use mindcore_base::ids::{mint, ContextId, SpaceId, SubjectId};
use mindcore_base::ir::{
    CandidateState, MemoryGrantRow, MemoryJournalRow, MemoryRepository, PlacementSelection,
    ReceiptKey, ReceiptRead, ReceiptState, ReviewReceiptIr,
};
use mindcore_spi::{
    page_fact, AbsorbEscalation, AbsorbSnapshot, CandidateLifecycle, CaptureOutcome,
    CapturedCandidate, CitedRecord, ConsolidateSnapshot, EmbeddingIdentity, JudgeProvenance,
    KnowledgePack, KnowledgePin, KnowledgeReadPlan, PageFact, PageVector, PageVectors,
    RecallSnapshot, RecordFill, SettledRecord, SettledRevision, SnapshotFact, SpiError,
    WorkflowBinding,
};
#[cfg(feature = "deliberation")]
use mindcore_spi::{CognitionCommit, CognitionReceipt, DeliberateOutcome, DeliberateSnapshot};
#[cfg(feature = "deliberation")]
use mindcore_sqlite::{append_cognition, read_carrier_header, StoreError};
use mindcore_sqlite::{
    knowledge_pin, knowledge_release, list_entries_page_internal, read_entry,
    retirement_successors_of, vectors, ConnectionHandle, ConnectionLease, KnowledgePinQuery,
    KnowledgeReleaseQuery, SqliteMemoryRepository, TransactionGuard, SERVED_KNOWLEDGE_LIST_LIMIT,
};
use serde_json::{json, Map, Value};
use spoke_operations::{
    filter_knowledge_entries_by_scope, SpokeReject, SpokeRejectCode, SpokeResult,
};
#[cfg(feature = "deliberation")]
use spoke_schemas::data::cognition::{CognitionReference, CognitionReferenceKind};
use spoke_schemas::data::memory_candidate::PlacementScope;
use spoke_schemas::{
    KnowledgeEntry, MemoryCandidate, MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest,
    MemoryCaptureRequest, MemoryGrant, MemoryRecallRequest, MemoryRecordsUpdateRequest, Principal,
    RetainedRecord, Scope,
};

#[cfg(feature = "deliberation")]
use crate::mind::DELIBERATE_OPERATION;
use crate::spoke::admission;
use crate::spoke::reject::Reject;
#[cfg(feature = "deliberation")]
use crate::spoke::RECALL;
use crate::spoke::{principal_id, MemoryAdapter, MemoryStage, Tx, KNOWLEDGE_READ, KNOWLEDGE_WRITE};

/// Publishes one intent's file targets and confirms them: `Ok(())` only when
/// every target's exact bytes landed at its path.
type JournalPublisher = dyn Fn(&[Value]) -> Result<(), SpiError> + Send + Sync;

/// The journal op of the durable absorb-decision marker. The row is applied,
/// carries no targets and settles nothing: it only tells a capture replay that
/// this capture's absorb run decided `Pending` for the ids it names.
const ABSORB_DECISION_OP: &str = "mindcore.absorb.decision";

/// The journal op of a durable escalation marker recorded during `absorb_pending`.
const ABSORB_ESCALATION_OP: &str = "mindcore.absorb.escalation";

/// The journal op of a zero-migration judge decision provenance marker.
const JUDGE_DECISION_OP: &str = "mindcore.judge.decision";

/// The journal op of a durable escalation dismissal marker.
const ESCALATION_DISMISSED_OP: &str = "mindcore.escalation.dismissed";

async fn dismissed_escalation_ids(
    transaction: &mut Tx<'_>,
    space_id: &str,
) -> Result<HashSet<String>, SpiError> {
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT result_json FROM memory_journal \
         WHERE space_id = ?1 AND state = 'applied' AND op = ?2",
    )
    .bind(space_id)
    .bind(ESCALATION_DISMISSED_OP)
    .fetch_all(&mut **transaction)
    .await
    .map_err(|error| internal(format!("escalation dismissals could not be read: {error}")))?;
    Ok(rows
        .into_iter()
        .filter_map(|raw| serde_json::from_str::<Value>(&raw).ok())
        .filter_map(|value| {
            value
                .get("escalation_id")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .collect())
}

/// Reciprocal Rank Fusion smoothing constant for hybrid absorb ranking.
const ABSORB_RRF_K: f64 = 60.0;

/// Maximum `(record_id, revision)` pairs passed to one `read_record_vectors` call.
const VECTOR_READ_CHUNK: usize = 512;

/// The memory capability consolidation's bounded page read is admitted under.
const CONSOLIDATE_RECALL: &str = "recall";

/// The reserved document entry type and id prefix consolidation never exposes as knowledge.
const CONSOLIDATE_DOCUMENT_TYPE: &str = "spec";
const CONSOLIDATE_DOCUMENT_PREFIX: &str = "spec.";

/// One admitted Mind as the registry row the `space_id` names: the collection its knowledge lives
/// in and the carrier entry inside it.
#[derive(Debug, Clone)]
pub struct AdmittedMind {
    /// The knowledge collection the Mind's carrier lives in.
    pub collection: String,
    /// The entry id the Mind's carrier row names.
    pub carrier_entry_id: String,
}

/// The plan's carrier admission, shared by both entries below and in its fixed order: a live grant
/// of the caller's in the space — any capability admits, and an unknown, an unadmitted and a
/// frozen-ungranted Mind answer the one target-free refusal — then the space row, then the
/// registry row the carrier comes from.
async fn admit_carrier_location(
    tx: &mut Tx<'_>,
    principal_id: &str,
    space: &SpaceId,
    space_id: &str,
) -> Result<(Vec<MemoryGrantRow>, AdmittedMind), SpokeReject> {
    admit_carrier_location_at(tx, principal_id, space, space_id, Utc::now()).await
}

async fn admit_carrier_location_at(
    tx: &mut Tx<'_>,
    principal_id: &str,
    space: &SpaceId,
    space_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<(Vec<MemoryGrantRow>, AdmittedMind), SpokeReject> {
    let rows = caller_grants(tx, principal_id, space).await?;
    if !rows.iter().any(|row| admission::live_grant(row, now)) {
        return Err(Reject::admission_refusal().into_spoke());
    }
    let space_row = SqliteMemoryRepository
        .space(tx, space)
        .await
        .map_err(|error| {
            Reject::internal(format!("the mind admission could not be read: {error}")).into_spoke()
        })?;
    if space_row.is_none() {
        return Err(Reject::admission_refusal().into_spoke());
    }
    let carrier = registry_carrier(tx, space_id)
        .await?
        .ok_or_else(|| Reject::admission_refusal().into_spoke())?;
    Ok((rows, carrier))
}

/// Admission of one Mind on its own transaction: the steps above and nothing more, answering the
/// collection the Mind's knowledge lives in beside its carrier.
///
/// The operation's own coverage is deliberately not checked here. A caller the Mind admits but
/// whose grants do not cover a capability still sees the refusal its request earns first — the
/// plan's order, and the one the refused operations answered before the Mind routing. The host
/// pre-check exists only to resolve the collection and carrier a caller the Mind admits at all may
/// reach.
pub async fn admitted_mind(
    connection: &ConnectionHandle,
    principal_id: &str,
    space_id: &str,
) -> Result<AdmittedMind, SpokeReject> {
    admitted_mind_at(connection, principal_id, space_id, Utc::now()).await
}

/// Admit using a trusted host-supplied authorization instant.
pub async fn admitted_mind_at(
    connection: &ConnectionHandle,
    principal_id: &str,
    space_id: &str,
    now: chrono::DateTime<Utc>,
) -> Result<AdmittedMind, SpokeReject> {
    let mut lease = connection.acquire().await.map_err(|error| {
        Reject::internal(format!("the mind admission could not open: {error}")).into_spoke()
    })?;
    let mut transaction = TransactionGuard::begin(&mut lease, "BEGIN")
        .await
        .map_err(|error| {
            Reject::internal(format!("the mind admission could not begin: {error}")).into_spoke()
        })?;
    let space = SpaceId::new(space_id.to_string());
    let located =
        admit_carrier_location_at(&mut transaction, principal_id, &space, space_id, now).await;
    // Admission reads and writes nothing: the transaction is rolled back either way, and a
    // rollback the database does not answer closes the connection instead of parking it.
    let _ = transaction.rollback().await;
    located.map(|(_, mind)| mind)
}

/// [`admitted_mind`] on the caller's own transaction, so a caller that admits and then reads or
/// writes shares one snapshot: a revocation cannot land between the admission and the work.
pub async fn admitted_mind_in(
    tx: &mut Tx<'_>,
    principal_id: &str,
    space_id: &str,
) -> Result<AdmittedMind, SpokeReject> {
    let space = SpaceId::new(space_id.to_string());
    let (_, mind) = admit_carrier_location(tx, principal_id, &space, space_id).await?;
    Ok(mind)
}

/// Admission for the host-side `deliberate` handler: [`admitted_mind`], narrowed to the carrier
/// entry id it binds the write to.
pub async fn admitted_carrier_entry(
    connection: &ConnectionHandle,
    principal_id: &str,
    space_id: &str,
) -> Result<String, SpokeReject> {
    admitted_mind(connection, principal_id, space_id)
        .await
        .map(|mind| mind.carrier_entry_id)
}

/// Admission of one Mind-level read: the steps above, then the space-wide `knowledge_read`
/// coverage. A read has no subject page ahead of the carrier, so the coverage refusal is its
/// first capability answer.
///
/// The two refusals are deliberately different answers. Admission answers the fixed refusal with
/// no details, because it must not say whether the named Mind exists. Coverage answers
/// [`admission::refuse_space_coverage`], naming the capability the caller lacks: it is reachable
/// only by a caller already known to hold a live grant in this Mind, so it discloses nothing about
/// a Mind the caller was never admitted to.
///
/// Every read is confined to the caller's own grant rows. Another principal's malformed row never
/// reaches a decision, and a row of the caller's own that cannot decode is skipped exactly as the
/// registry's visibility read skips it.
pub(crate) async fn admitted_carrier(
    tx: &mut Tx<'_>,
    principal_id: &str,
    space_id: &str,
) -> Result<AdmittedMind, SpokeReject> {
    let space = SpaceId::new(space_id.to_string());
    let (rows, carrier) = admit_carrier_location(tx, principal_id, &space, space_id).await?;
    let now = Utc::now();
    // see .agents/adr/implemented/architecture/2026-11-28-coverage-from-caller-rows-only.md
    let grants = admission::live_wire_grants(&rows, now).map_err(|reject| reject.into_spoke())?;
    let requirement = admission::space_requirement(KNOWLEDGE_READ);
    if !admission::covered(&grants, principal_id, space_id, now, &requirement) {
        return Err(
            admission::refuse_space_coverage(principal_id, space_id, KNOWLEDGE_READ).into_spoke(),
        );
    }
    Ok(carrier)
}

/// The caller's own grant rows in `space`, decoded on the caller's transaction.
///
/// Only the caller's rows, and only what a liveness decision needs. Another principal's malformed
/// row must not reach it: an indistinguishable refusal is the answer whether the decode failure
/// lives on the caller's own row or the space is not a Mind at all, and a row that cannot decode
/// admits nothing.
async fn caller_grants(
    tx: &mut Tx<'_>,
    principal_id: &str,
    space: &SpaceId,
) -> Result<Vec<MemoryGrantRow>, SpokeReject> {
    mindcore_sqlite::decodable_grants(tx, space, Some(principal_id))
        .await
        .map_err(|error| {
            Reject::internal(format!("the mind admission could not be read: {error}")).into_spoke()
        })
}

/// The carrier location the registry row of `space_id` names, read on the caller's transaction.
async fn registry_carrier(
    tx: &mut Tx<'_>,
    space_id: &str,
) -> Result<Option<AdmittedMind>, SpokeReject> {
    let row: Option<(String, String)> = sqlx::query_as(
        "SELECT knowledge_collection, carrier_entry_id FROM minds WHERE space_id = ?",
    )
    .bind(space_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(|e| {
        Reject::internal(format!("the mind admission could not be read: {e}")).into_spoke()
    })?;
    Ok(row.map(|(collection, carrier_entry_id)| AdmittedMind {
        collection,
        carrier_entry_id,
    }))
}

/// The in-process workflow binding over one owned connection.
///
/// Every carrier access resolves through the Mind the request names: a facade
/// handle's bound carrier, or the registry row of the request's `space_id` read
/// on the caller's transaction. `publisher` is
/// the host's file medium; the settlement legs require it before they stage anything, and a
/// binding without one refuses them with no write at all.
pub struct MemoryWorkflowBinding {
    adapter: MemoryAdapter,
    /// The store's only connection: every read and write below runs on a lease of it, taken per
    /// call, so no call is ever served by a second connection.
    connection: ConnectionHandle,
    publisher: Option<Arc<JournalPublisher>>,
    /// The host's execution seams: the journal publication leg runs on this worker, never inline.
    services: mindcore_spi::HostServices,
    /// The one carrier a facade handle binds: `(space_id, collection, carrier_entry_id)`.
    /// The served surface binds none; its carrier access resolves the registry
    /// row of the request's `space_id` instead.
    carrier_binding: Option<(String, String, String)>,
    /// The admitted disclosure scope a facade handle binds for its Knowledge slot: the
    /// authenticated caller's own, so this binding and `knowledge_list_page` admit one set under
    /// one predicate digest. `None` keeps the viewpoint-free read the served surface uses.
    knowledge_scope: Option<Scope>,
    frame_authorization_time: Option<chrono::DateTime<Utc>>,
    /// A case's post-handover step: it runs with the caller's own absolute deadline once the
    /// settlement's lease is in hand and before the deadline re-check, so expiry can be forced
    /// after an observed handover rather than raced.
    #[cfg(test)]
    after_acquire: Option<Box<dyn Fn(std::time::Instant) + Send + Sync>>,
}

/// Drives the terminal statement of one guard-owned transaction.
///
/// `Ok` commits, a refusal rolls back, and a terminal the database does not answer quarantines the
/// connection through the guard: it closes instead of being parked with a transaction nothing
/// proved closed. A commit refusal keeps the operation's own outcome class, which is why the mapper
/// also sees the value that was about to be answered.
macro_rules! finish_transaction {
    ($transaction:ident, $outcome:expr, $refusal:expr) => {
        match $outcome {
            Ok(value) => match $transaction.commit().await {
                Ok(()) => Ok(value),
                Err(error) => Err($refusal(&value, error)),
            },
            Err(error) => {
                let _ = $transaction.rollback().await;
                Err(error)
            }
        }
    };
}

impl MemoryWorkflowBinding {
    /// Bind to `connection`; `reflections` matches the adapter instance the host
    /// serves.
    #[must_use]
    pub fn new(connection: ConnectionHandle, reflections: bool) -> Self {
        Self {
            adapter: MemoryAdapter::new(reflections),
            connection,
            publisher: None,
            services: mindcore_spi::HostServices::single_threaded(),
            carrier_binding: None,
            knowledge_scope: None,
            frame_authorization_time: None,
            #[cfg(test)]
            after_acquire: None,
        }
    }

    /// One lease of the store's only connection, or the refusal every access answers when the
    /// connection is unavailable: closed, or not handed out inside the acquisition window.
    async fn lease(&self) -> Result<ConnectionLease, SpiError> {
        self.connection
            .acquire()
            .await
            .map_err(|error| internal(format!("mind storage is unavailable: {error}")))
    }

    /// Opens `mode` on `lease` through the owned-connection guard: the guard owns the transaction
    /// and its terminal, and a terminal it cannot observe quarantines the connection.
    async fn begin<'a>(
        lease: &'a mut ConnectionLease,
        mode: &'static str,
    ) -> Result<TransactionGuard<'a>, SpiError> {
        TransactionGuard::begin(lease, mode)
            .await
            .map_err(|error| internal(format!("a transaction could not begin: {error}")))
    }

    /// Bind a trusted host authorization instant for frame-only reads.
    #[must_use]
    pub fn with_frame_authorization_time(mut self, now: chrono::DateTime<Utc>) -> Self {
        self.frame_authorization_time = Some(now);
        self
    }

    /// Run `step` with the caller's absolute deadline once a settlement's lease is in hand, before
    /// the same deadline's re-check: the seam a case uses to observe the handover and force expiry.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn with_after_acquire(
        mut self,
        step: impl Fn(std::time::Instant) + Send + Sync + 'static,
    ) -> Self {
        self.after_acquire = Some(Box::new(step));
        self
    }

    /// Publish journaled file targets into the host's medium.
    ///
    /// The closure returns `Ok(())` only after every target's exact bytes are
    /// durable; a settlement is staged but never settled without it.
    #[must_use]
    pub fn with_publisher(
        mut self,
        publish: impl Fn(&[Value]) -> Result<(), SpiError> + Send + Sync + 'static,
    ) -> Self {
        self.publisher = Some(Arc::new(publish));
        self
    }

    /// Install the host's execution seams: the journal publication leg runs on this worker.
    #[must_use]
    pub fn with_host_services(mut self, services: mindcore_spi::HostServices) -> Self {
        self.services = services;
        self
    }

    /// The pending intent one staged receipt holds: the file targets it still
    /// owes and the result that names the records it wrote.
    async fn staged_intent(
        &self,
        transaction: &mut Tx<'_>,
        space: &SpaceId,
        receipt_id: &str,
    ) -> Result<MemoryJournalRow, SpiError> {
        SqliteMemoryRepository
            .journal_intent(transaction, space, receipt_id)
            .await
            .map_err(|error| {
                internal(format!(
                    "journal intent {receipt_id} could not be read: {error}"
                ))
            })?
            .ok_or_else(|| internal(format!("receipt {receipt_id} has no journaled intent")))
    }

    /// The records one staged intent's own result names, each at the revision
    /// its staging wrote.
    ///
    /// Read on the staging transaction that wrote those rows: it holds the only
    /// writable handle, so no later commit can move a revision between the write
    /// and this read. The result, not a publication path, owns record identity,
    /// so a projection-path change can neither alter a fresh outcome nor
    /// silently disable the warm.
    async fn staged_revisions(
        &self,
        transaction: &mut Tx<'_>,
        space: &SpaceId,
        intent: &MemoryJournalRow,
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let mut settled = Vec::new();
        for record_id in result_record_ids(intent.result.as_ref()) {
            let Some(record) = SqliteMemoryRepository
                .record(transaction, space, record_id)
                .await
                .map_err(|error| {
                    internal(format!(
                        "staged record {record_id} could not be read: {error}"
                    ))
                })?
            else {
                continue;
            };
            let Some(revision) = record.revision.as_u64() else {
                return Err(internal(format!(
                    "staged record {record_id} carries no integer revision"
                )));
            };
            settled.push(SettledRevision {
                record_id: record_id.to_string(),
                revision,
            });
        }
        Ok(settled)
    }

    /// Collect settled revisions from an already-committed `Ready` receipt body.
    async fn ready_revisions(
        &self,
        transaction: &mut Tx<'_>,
        space: &SpaceId,
        body: &Value,
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let mut settled = Vec::new();
        for record_id in result_record_ids(body.get("result")) {
            let Some(record) = SqliteMemoryRepository
                .record(transaction, space, record_id)
                .await
                .map_err(|error| {
                    internal(format!(
                        "settled record {record_id} could not be read: {error}"
                    ))
                })?
            else {
                continue;
            };
            let Some(revision) = record.revision.as_u64() else {
                return Err(internal(format!(
                    "settled record {record_id} carries no integer revision"
                )));
            };
            settled.push(SettledRevision {
                record_id: record_id.to_string(),
                revision,
            });
        }
        Ok(settled)
    }

    /// Refuse an update candidate whose subject or placement differs from the target record.
    async fn revalidate_update_placement(
        &self,
        transaction: &mut Tx<'_>,
        space: &SpaceId,
        candidate_id: &str,
        record_id: &str,
    ) -> Result<(), SpiError> {
        let candidate = SqliteMemoryRepository
            .candidate_head(transaction, space, candidate_id)
            .await
            .map_err(|error| internal(format!("update candidate could not be read: {error}")))?;
        let record = SqliteMemoryRepository
            .record_head(transaction, space, record_id)
            .await
            .map_err(|error| internal(format!("update record head could not be read: {error}")))?;
        let (Some(candidate), Some(record)) = (candidate, record) else {
            return Err(SpiError::Settlement(
                Reject::terminal(
                    SpokeRejectCode::InvalidInput,
                    "update candidate or target record is missing",
                )
                .into_spoke(),
            ));
        };
        if candidate.subject_id != record.subject_id || candidate.capture_scope != record.scope {
            return Err(SpiError::Settlement(
                Reject::terminal(
                    SpokeRejectCode::InvalidInput,
                    "update candidate placement does not match the target record",
                )
                .detail("reason", json!("PLACEMENT_MISMATCH"))
                .into_spoke(),
            ));
        }
        Ok(())
    }

    /// Revalidate every cited record on `transaction`: the same authorized,
    /// settled record at the revision the prompt page served, or the whole
    /// staging rolls back.
    ///
    /// The adapter's per-record read is the check itself — a citation that
    /// disappeared, became withheld, lost its grant or moved its revision never
    /// reaches the staged settlement.
    async fn revalidate_cited(
        &self,
        transaction: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        cited: &[CitedRecord],
    ) -> Result<(), SpiError> {
        for record in cited {
            let body = ready(
                self.adapter
                    .get_record(
                        transaction,
                        principal,
                        json!({ "space_id": space_id, "record_id": record.record_id }),
                    )
                    .await,
                "memory.records.get",
            )?;
            let revision = body
                .pointer("/record/revision")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    internal("memory.records.get carries no record revision".to_string())
                })?;
            if revision != record.revision {
                return Err(SpiError::Settlement(
                    Reject::retryable(
                        SpokeRejectCode::RevisionConflict,
                        format!(
                            "cited record {} is at revision {revision}, the decision saw {}; \
                             retry the absorb",
                            record.record_id, record.revision
                        ),
                    )
                    .into_spoke(),
                ));
            }
        }
        Ok(())
    }

    /// Publish every staged intent's targets, then settle them together on one
    /// fresh caller transaction. Both intents settle or neither does.
    ///
    /// The staging commit already happened, so from here an unresolved
    /// publication or settlement leaves pending journal work: every failure is
    /// reported as an uncertain outcome naming the receipts, never a clean
    /// refusal the caller could retry as if nothing were durable.
    async fn settle_staged(
        &self,
        publisher: &Arc<JournalPublisher>,
        space: &SpaceId,
        intents: &[(String, Vec<Value>)],
    ) -> Result<Option<Value>, SpiError> {
        let targets: Vec<Value> = intents
            .iter()
            .flat_map(|(_, owed)| owed.iter().cloned())
            .collect();
        let receipts: Vec<&str> = intents
            .iter()
            .map(|(receipt_id, _)| receipt_id.as_str())
            .collect();
        // The publication is finite blocking work on the host's medium: it runs on the host's
        // worker, after the staging commit, never inline on the async caller.
        let publication = {
            let publisher = Arc::clone(publisher);
            mindcore_spi::off_caller(&self.services, move || publisher(&targets)).await
        };
        match publication {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return Err(unresolved(&receipts, "publication", format!("{error}")));
            }
            // A worker that did not finish keeps the seam's exact cause: the uncertain class says
            // the receipt is durable, the details say why the job did not finish and how to retry.
            Err(SpiError::Settlement(reject)) if joins_are_unfinished(&reject) => {
                let mut uncertain = Reject::uncertain(format!(
                    "publication failed after receipts {} were staged: {}: {}",
                    receipts.join(", "),
                    reject.code,
                    reject.message
                ))
                .into_spoke();
                uncertain.details = reject.details;
                return Err(SpiError::Settlement(uncertain));
            }
            Err(error) => {
                return Err(unresolved(&receipts, "publication", format!("{error}")));
            }
        }
        let mut lease = match self.connection.acquire().await {
            Ok(lease) => lease,
            Err(error) => {
                // The staged receipts are durable, so an unavailable connection is the same
                // uncertain outcome an unopened settlement transaction is: the caller resolves the
                // receipts, it never retries as if nothing were staged.
                return Err(unresolved(
                    &receipts,
                    "settlement transaction begin",
                    error.to_string(),
                ));
            }
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(transaction) => transaction,
            Err(error) => {
                return Err(unresolved(
                    &receipts,
                    "settlement transaction begin",
                    error.to_string(),
                ))
            }
        };
        let settlement = async {
            let mut settled = None;
            for (receipt_id, _) in intents {
                match self
                    .adapter
                    .settle_journal(&mut transaction, space, receipt_id)
                    .await
                {
                    SpokeResult::Ok(body) => settled = Some(body),
                    SpokeResult::Reject(reject) => {
                        return Err(unresolved(
                            &receipts,
                            "settlement",
                            format!("{}: {}", reject.code, reject.message),
                        ))
                    }
                }
            }
            Ok(settled)
        }
        .await;
        finish_transaction!(transaction, settlement, |_, error| uncertain_commit(
            "journal settlement",
            error
        ))
    }

    /// Every live-admission candidate of `space_id`, read on `tx`.
    async fn space_grants(
        &self,
        tx: &mut Tx<'_>,
        space_id: &str,
    ) -> Result<Vec<MemoryGrant>, SpiError> {
        let space = SpaceId::new(space_id.to_string());
        let rows = admission::grants(tx, &space)
            .await
            .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
        admission::live_wire_grants(&rows, Utc::now())
            .map_err(|reject| SpiError::Settlement(reject.into_spoke()))
    }

    /// Bind the carrier its row states, for the facade handle that resolved the
    /// Mind's registry row at open: `with_carrier_collection(space_id,
    /// collection, carrier_entry_id)` pins one space's deliberation to it. The
    /// served surface binds none; its carrier access reads the registry row on
    /// the caller's transaction.
    #[must_use]
    pub fn with_carrier_collection(
        mut self,
        space_id: &str,
        collection: &str,
        carrier_entry_id: &str,
    ) -> Self {
        self.carrier_binding = Some((
            space_id.to_string(),
            collection.to_string(),
            carrier_entry_id.to_string(),
        ));
        self
    }

    /// Bind the admitted disclosure scope the Knowledge slot reads under: the authenticated
    /// handle's own scope, whose viewpoint names its caller, so the pack and
    /// `knowledge_list_page` enumerate one admitted set and accept each other's `kp1.` cursors.
    /// The served surface binds none and keeps the viewpoint-free read.
    #[must_use]
    pub fn with_knowledge_scope(mut self, scope: Scope) -> Self {
        self.knowledge_scope = Some(scope);
        self
    }

    /// The collection one carrier access serves: a bound Mind answers its own
    /// collection first, and otherwise the registry row of `space_id`, read on
    /// the caller's transaction. A `space_id` with no row answers `None`, so a
    /// carrier write refuses before any entry is read, exactly as an
    /// unadmitted Mind answers `memory.spaces.list` nothing.
    async fn carrier_collection(
        &self,
        tx: &mut Tx<'_>,
        space_id: &str,
    ) -> Result<Option<String>, SpiError> {
        Ok(self
            .carrier_location(tx, space_id)
            .await?
            .map(|(collection, _)| collection))
    }

    /// The collection `space_id`'s knowledge lives in and the carrier entry the registry row
    /// names: the bound Mind's own pair first, otherwise the registry row read on the caller's
    /// transaction. Both the recall pack and the carrier writes resolve through this one read.
    async fn carrier_location(
        &self,
        tx: &mut Tx<'_>,
        space_id: &str,
    ) -> Result<Option<(String, String)>, SpiError> {
        if let Some((bound_space, collection, carrier_entry_id)) = &self.carrier_binding {
            if bound_space == space_id {
                return Ok(Some((collection.clone(), carrier_entry_id.clone())));
            }
        }
        sqlx::query_as::<_, (String, String)>(
            "SELECT knowledge_collection, carrier_entry_id FROM minds WHERE space_id = ?",
        )
        .bind(space_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(|error| internal(format!("the mind registry could not be read: {error}")))
    }

    /// A bound carrier is the only carrier this binding serves in its space: a
    /// holder naming any other entry is refused before any carrier read or
    /// append, so the binding's identity is enforced and not merely resolved.
    #[cfg(feature = "deliberation")]
    fn require_bound_carrier(
        &self,
        space_id: &str,
        holder: &CognitionReference,
    ) -> Result<(), SpiError> {
        if let Some((bound_space, _, carrier_entry_id)) = &self.carrier_binding {
            if bound_space == space_id && carrier_entry_id != holder.id.as_str() {
                return Err(SpiError::InvalidInput(format!(
                    "holder {} does not name the carrier this binding serves",
                    holder.id.as_str()
                )));
            }
        }
        Ok(())
    }

    /// The collection the carrier write serves: `principal` must have a route —
    /// or the binding a bound carrier — and hold a live grant for every one of
    /// `capabilities` in `space_id`.
    ///
    /// Resolved once, so the carrier read and its CAS append stay pinned to one collection. A
    /// space with no registry row is the admission refusal before any carrier access: it is as
    /// target-free as a missing grant, so a peer never learns whether the named Mind exists.
    #[cfg(feature = "deliberation")]
    async fn admitted_collection(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        capabilities: &[&str],
    ) -> Result<String, SpiError> {
        let collection = self
            .carrier_collection(tx, space_id)
            .await?
            .ok_or_else(|| SpiError::Settlement(Reject::admission_refusal().into_spoke()))?;
        self.adapter
            .require_space_grants(tx, principal, space_id, capabilities)
            .await?;
        Ok(collection)
    }

    /// The subject's own admission, rechecked inside the write transaction: the
    /// snapshot read needs it, so a grant revoked while the reasoner ran refuses
    /// the write even when the verdict cites no memory record at all.
    #[cfg(feature = "deliberation")]
    async fn revalidate_subject(
        &self,
        transaction: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
    ) -> Result<(), SpiError> {
        let space = SpaceId::new(space_id.to_string());
        let grants = self.space_grants(transaction, space_id).await?;
        let requirement = admission::selection_requirement(
            RECALL,
            subject_id,
            &mindcore_base::ir::PlacementSelection::SubjectAll,
        );
        let caller = principal_id(principal);
        if !admission::covered(&grants, caller, space.as_str(), Utc::now(), &requirement) {
            return Err(not_authorized(format!(
                "principal {caller} holds no live {RECALL} grant covering subject {subject_id}"
            )));
        }
        Ok(())
    }
    /// The Knowledge read one recall serves, or `None` when this caller holds no admitted
    /// collection: no registry row for the request's `space_id` — a Mind the caller never listed,
    /// or none at all — or no live [`KNOWLEDGE_READ`] grant in it. A missing row never reveals
    /// whether the named Mind exists.
    ///
    /// The returned scope is the one `knowledge_list_page` admits under, so the pack applies the
    /// same disclosure predicate and binds the same predicate digest: the authenticated handle's
    /// own scope, or the viewpoint-free scope of the request's space for the served surface and a
    /// bare handle — an entry a viewpoint-free read hides never reaches the pack.
    ///
    /// Best effort: the slot never decides whether the recall is authorized. Storage failures are
    /// not authorization, and still fail the call.
    async fn knowledge_read(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: &MemoryRecallRequest,
    ) -> Result<Option<(String, String, Scope, Vec<(String, i64)>)>, SpiError> {
        let Some((collection, carrier_entry_id)) =
            self.carrier_location(tx, request.space_id.as_str()).await?
        else {
            return Ok(None);
        };
        let now = Utc::now();
        match self
            .adapter
            .require_space_grants_at(
                tx,
                principal,
                request.space_id.as_str(),
                &[KNOWLEDGE_READ],
                now,
            )
            .await
        {
            Ok(()) => {}
            Err(SpiError::Settlement(reject)) if reject.code == SpokeRejectCode::NotAuthorized => {
                return Ok(None)
            }
            Err(error) => return Err(error),
        }
        let revisions = self
            .adapter
            .covering_grant_revisions(
                tx,
                principal,
                request.space_id.as_str(),
                KNOWLEDGE_READ,
                now,
            )
            .await?;
        let scope = match &self.knowledge_scope {
            Some(scope) => scope.clone(),
            None => match serde_json::from_value(json!({
                "scope_id": request.space_id.as_str(),
            })) {
                Ok(scope) => scope,
                Err(error) => {
                    return Err(internal(format!(
                        "the viewpoint-free read scope could not be built: {error}"
                    )))
                }
            },
        };
        Ok(Some((collection, carrier_entry_id, scope, revisions)))
    }

    /// Pin the admitted Knowledge sequence's snapshot digest, retaining no entry: the digest a
    /// `kp1.` cursor from `knowledge_list_page` carries, so one cursor grammar spans both reads.
    async fn pin_knowledge(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<KnowledgePin, SpiError> {
        if plan.page_size.get() > SERVED_KNOWLEDGE_LIST_LIMIT {
            return Err(SpiError::Settlement(
                Reject::terminal(
                    SpokeRejectCode::InvalidInput,
                    format!("a recall page is 1 to {SERVED_KNOWLEDGE_LIST_LIMIT} rows"),
                )
                .into_spoke(),
            ));
        }
        // A viewpoint-free binding has no cursor identity, so it can neither mint nor continue one.
        if plan.cursor.is_some() && self.knowledge_scope.is_none() {
            return Err(not_authorized(
                "a knowledge cursor needs an authenticated handle".to_string(),
            ));
        }
        let Some((collection, carrier_entry_id, scope, revisions)) =
            self.knowledge_read(tx, principal, request).await?
        else {
            if plan.cursor.is_some() {
                return Err(not_authorized(
                    "a knowledge cursor needs an admitted knowledge read".to_string(),
                ));
            }
            return Ok(KnowledgePin::default());
        };
        match knowledge_pin(
            tx,
            &KnowledgePinQuery {
                collection: &collection,
                principal_id: principal_id(principal),
                space_id: request.space_id.as_str(),
                scope: &scope,
                cursor: plan.cursor.as_deref(),
                grant_revisions: &revisions,
                exclude_entry_id: Some(carrier_entry_id.as_str()),
            },
        )
        .await
        {
            SpokeResult::Ok(pin) => Ok(KnowledgePin {
                snapshot_digest: Some(pin.snapshot_digest),
                after_entry_id: pin.after_entry_id,
            }),
            SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
        }
    }

    /// Reauthorize and pack the Knowledge slot inside the release transaction: the sequence is
    /// streamed in bounded pages from the pinned row into `budget` bytes, and the digest that
    /// covered every admitted row and covering grant must still hold before anything is returned.
    async fn release_knowledge(
        &self,
        tx: &mut Tx<'_>,
        principal: &Principal,
        request: &MemoryRecallRequest,
        expected: &KnowledgePin,
        plan: &KnowledgeReadPlan,
        budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        let Some((collection, carrier_entry_id, scope, revisions)) =
            self.knowledge_read(tx, principal, request).await?
        else {
            return match expected.snapshot_digest {
                None => Ok(KnowledgePack::default()),
                Some(_) => Err(revision_conflict(
                    "the knowledge admission moved while provider work ran; retry the recall",
                )),
            };
        };
        let Some(pinned) = expected.snapshot_digest.as_deref() else {
            return Err(revision_conflict(
                "the knowledge admission moved while provider work ran; retry the recall",
            ));
        };
        let released = match knowledge_release(
            tx,
            &KnowledgeReleaseQuery {
                collection: &collection,
                scope: &scope,
                grant_revisions: &revisions,
                page_size: plan.page_size.get(),
                after_entry_id: expected.after_entry_id.as_deref(),
                budget,
                query: request.query.as_deref(),
                exclude_entry_id: Some(carrier_entry_id.as_str()),
            },
        )
        .await
        {
            SpokeResult::Ok(released) => released,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        if released.snapshot_digest != pinned {
            return Err(revision_conflict(
                "the authorized knowledge snapshot moved while provider work ran; retry the recall",
            ));
        }
        Ok(KnowledgePack {
            entries: released.entries,
            tokens_used: released.tokens_used,
        })
    }

    /// The authorized recall page of `request`, read through `memory.recall`
    /// on `transaction`: ACL, withholding and the SPOKE page budget are the
    /// adapter's own checks, so no storage read precedes them.
    async fn authorized_page(
        &self,
        transaction: &mut Tx<'_>,
        principal: &Principal,
        request: &MemoryRecallRequest,
    ) -> Result<Vec<RetainedRecord>, SpiError> {
        let raw = serde_json::to_value(request)
            .map_err(|error| internal(format!("recall request could not be rendered: {error}")))?;
        let recall = if let Some(now) = self.frame_authorization_time {
            self.adapter
                .recall_at(transaction, principal, raw, now)
                .await
        } else {
            self.adapter.recall(transaction, principal, raw).await
        };
        let stage = match recall {
            SpokeResult::Ok(stage) => stage,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        match stage {
            MemoryStage::Ready(body) => decode_records(body),
            other => Err(internal(format!(
                "memory.recall returned an unserveable stage: {other:?}"
            ))),
        }
    }

    /// Read only the authorized Memory page, without the legacy Knowledge slot.
    pub async fn frame_memory_page(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
    ) -> Result<Vec<RetainedRecord>, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let records = self
            .authorized_page(&mut transaction, principal, request)
            .await;
        finish_transaction!(transaction, records, |_, error| internal(format!(
            "recall transaction could not commit: {error}"
        )))
    }

    /// The caller's live `recall` coverage for one consolidation page: the same selection
    /// requirement `memory.recall` admits on, rechecked on the caller's transaction first.
    async fn require_consolidate_recall(
        &self,
        transaction: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        placement: &PlacementSelection,
    ) -> Result<(), SpiError> {
        let space = SpaceId::new(space_id.to_string());
        let grants = self.space_grants(transaction, space_id).await?;
        let requirement =
            admission::selection_requirement(CONSOLIDATE_RECALL, subject_id, placement);
        let caller = principal_id(principal);
        if !admission::covered(&grants, caller, space.as_str(), Utc::now(), &requirement) {
            return Err(not_authorized(format!(
                "principal {caller} holds no live {CONSOLIDATE_RECALL} grant covering subject \
                 {subject_id}"
            )));
        }
        Ok(())
    }

    /// One authorized consolidation read on the caller's transaction: ACL-first live `recall` +
    /// `knowledge_read` + `knowledge_write`, then the bounded live Memory page, the admitted
    /// live non-spec non-carrier Knowledge entries, the carrier's current-view cognition and
    /// derived `MindState`.
    #[allow(clippy::too_many_arguments)]
    async fn consolidate_snapshot_in(
        &self,
        transaction: &mut Tx<'_>,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        context: Option<&str>,
        max_records: usize,
        cursor: Option<&str>,
    ) -> Result<(ConsolidateSnapshot, Option<String>), SpiError> {
        let (collection, carrier_entry_id) = self
            .carrier_location(transaction, space_id)
            .await?
            .ok_or_else(|| SpiError::Settlement(Reject::admission_refusal().into_spoke()))?;
        let placement = match context {
            Some(context_id) => PlacementSelection::SelectedContexts {
                context_ids: vec![ContextId::new(context_id)],
                include_shared: true,
            },
            None => PlacementSelection::SubjectAll,
        };
        self.adapter
            .require_space_grants(
                transaction,
                principal,
                space_id,
                &[KNOWLEDGE_READ, KNOWLEDGE_WRITE],
            )
            .await?;
        self.require_consolidate_recall(transaction, principal, space_id, subject_id, &placement)
            .await?;
        let max_page =
            (crate::spoke::policy::MAX_PAGE_SIZE_BOUND.get() as usize).min(max_records.max(1));
        let selection = match context {
            Some(context_id) => json!({
                "mode": "selected_contexts",
                "context_ids": [context_id],
                "include_shared": true,
            }),
            None => json!({ "mode": "subject_all" }),
        };
        // Each adapter page budgets only the remaining slots, so the adapter's own opaque
        // continuation cursor lands exactly at the page boundary this call reports.
        let mut records: Vec<RetainedRecord> = Vec::with_capacity(max_records.min(256));
        let mut cursor = cursor.map(str::to_string);
        let mut next: Option<String> = None;
        loop {
            let remaining = max_records.saturating_sub(records.len());
            if remaining == 0 {
                break;
            }
            let page_size = remaining.min(max_page) as u64;
            let mut request = json!({
                "space_id": space_id,
                "subject_id": subject_id,
                "selection": selection,
                "budget": { "max_items": page_size },
            });
            if let Some(cursor) = &cursor {
                request["cursor"] = json!(cursor);
            }
            let body = ready(
                self.adapter.recall(transaction, principal, request).await,
                "memory.recall",
            )?;
            let Value::Object(object) = body else {
                return Err(internal(
                    "memory.recall ready stage is not a response object".to_string(),
                ));
            };
            let page_next = object
                .get("next_cursor")
                .and_then(Value::as_str)
                .map(str::to_string);
            let page_records = decode_records(Value::Object(object))?;
            records.extend(
                page_records
                    .into_iter()
                    .filter(|record| matches!(record, RetainedRecord::LiveRecord(_))),
            );
            match page_next {
                Some(value) if records.len() >= max_records => {
                    next = Some(value);
                    break;
                }
                Some(value) => {
                    cursor = Some(value);
                    next = None;
                }
                None => {
                    next = None;
                    break;
                }
            }
        }
        let has_more = next.is_some();
        let mut entries: Vec<KnowledgeEntry> = Vec::new();
        let mut after_entry_id: Option<String> = None;
        loop {
            let page = match list_entries_page_internal(
                transaction,
                &collection,
                after_entry_id.as_deref(),
                SERVED_KNOWLEDGE_LIST_LIMIT,
            )
            .await
            {
                SpokeResult::Ok(page) => page,
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            };
            entries.extend(page.entries);
            match page.next_cursor {
                Some(next) => after_entry_id = Some(next),
                None => break,
            }
        }
        let scope = match &self.knowledge_scope {
            Some(scope) => scope.clone(),
            None => crate::base_scope(space_id.to_string()),
        };
        let admitted = match filter_knowledge_entries_by_scope(&entries, &scope) {
            SpokeResult::Ok(admitted) => admitted,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        let knowledge: Vec<KnowledgeEntry> = admitted
            .into_iter()
            .filter(|entry| {
                entry.entry_id != carrier_entry_id
                    && entry.entry_type != CONSOLIDATE_DOCUMENT_TYPE
                    && !entry.entry_id.starts_with(CONSOLIDATE_DOCUMENT_PREFIX)
            })
            .cloned()
            .collect();
        let carrier = match read_entry(&mut *transaction, &collection, &carrier_entry_id).await {
            SpokeResult::Ok(carrier) => carrier,
            SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
        };
        let carrier_revision = carrier.revision.ok_or_else(|| {
            internal(format!(
                "carrier {carrier_entry_id} holds no assigned revision"
            ))
        })?;
        let cognition = carrier_records(&carrier);
        let mind_state = match derive_mind_state(&carrier) {
            Ok(view) => Some(mind_state_value(&view, space_id).map_err(|error| {
                internal(format!(
                    "the mind state of {carrier_entry_id} cannot be projected: {error}"
                ))
            })?),
            Err(MindError::NoRecords) => None,
            Err(error) => {
                return Err(internal(format!(
                    "carrier {carrier_entry_id} cannot be derived: {error}"
                )))
            }
        };
        Ok((
            ConsolidateSnapshot {
                records,
                knowledge,
                cognition,
                mind_state,
                carrier_revision,
                has_more,
                carrier_holder: Some(json!({
                    "kind": "knowledge_entry",
                    "namespace": "mindcore",
                    "id": carrier_entry_id,
                })),
            },
            next,
        ))
    }
}

#[async_trait]
impl WorkflowBinding for MemoryWorkflowBinding {
    async fn admit_frame(&self, principal: &Principal, mind_id: &str) -> Result<(), SpiError> {
        admitted_mind(&self.connection, principal_id(principal), mind_id)
            .await
            .map(|_| ())
            .map_err(SpiError::Settlement)
    }

    async fn recall_snapshot(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let snapshot = async {
            let records = self
                .authorized_page(&mut transaction, principal, request)
                .await?;
            let knowledge = self
                .pin_knowledge(&mut transaction, principal, request, plan)
                .await?;
            Ok(RecallSnapshot { records, knowledge })
        }
        .await;
        finish_transaction!(transaction, snapshot, |_, error| internal(format!(
            "recall transaction could not commit: {error}"
        )))
    }

    async fn recall_vectors(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        let identity_hash = vector_identity(identity)?;
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let page = async {
            let records = self
                .authorized_page(&mut transaction, principal, request)
                .await?;
            if page_fact(&records) != expected {
                return Err(SpiError::Settlement(
                    Reject::retryable(
                        SpokeRejectCode::RevisionConflict,
                        "the authorized page moved while the query was embedded; retry the recall",
                    )
                    .into_spoke(),
                ));
            }
            let page: Vec<(&str, u64)> = records
                .iter()
                .filter_map(|record| match record {
                    RetainedRecord::LiveRecord(live) => {
                        Some((live.record_id.as_str(), live.revision.get()))
                    }
                    RetainedRecord::TombstonedRecord(_) => None,
                })
                .collect();
            let mut stored = match vectors::read_record_vectors(
                &mut **transaction,
                &identity_hash,
                &page,
                identity.dim,
            )
            .await
            {
                SpokeResult::Ok(vectors) => vectors.into_iter(),
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            };
            let rows = records
                .into_iter()
                .map(|record| {
                    let vector = match &record {
                        RetainedRecord::LiveRecord(_) => {
                            stored.next().expect("one lookup per live record")
                        }
                        RetainedRecord::TombstonedRecord(_) => None,
                    };
                    PageVector { record, vector }
                })
                .collect();
            Ok(rows)
        }
        .await;
        finish_transaction!(transaction, page, |_, error| internal(format!(
            "vector read transaction could not commit: {error}"
        )))
    }

    async fn consolidate_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        context: Option<&str>,
        max_records: usize,
        cursor: Option<&str>,
    ) -> Result<(ConsolidateSnapshot, Option<String>), SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let snapshot = self
            .consolidate_snapshot_in(
                &mut transaction,
                principal,
                space_id,
                subject_id,
                context,
                max_records,
                cursor,
            )
            .await;
        finish_transaction!(transaction, snapshot, |_, error| internal(format!(
            "consolidation snapshot transaction could not commit: {error}"
        )))
    }

    async fn retired_knowledge_superseded_by(
        &self,
        principal: &Principal,
        space_id: &str,
        entry_id: &str,
    ) -> Result<Option<String>, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let answer = async {
            let collection = self
                .carrier_collection(&mut transaction, space_id)
                .await?
                .ok_or_else(|| SpiError::Settlement(Reject::admission_refusal().into_spoke()))?;
            self.adapter
                .require_space_grants(&mut transaction, principal, space_id, &[KNOWLEDGE_READ])
                .await?;
            match retirement_successors_of(&mut transaction, &collection, entry_id).await {
                SpokeResult::Ok(Some(successors)) => Ok(successors.into_iter().next()),
                SpokeResult::Ok(None) => Ok(None),
                SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
            }
        }
        .await;
        finish_transaction!(transaction, answer, |_, error| internal(format!(
            "retired knowledge lookup transaction could not commit: {error}"
        )))
    }

    async fn consolidate_vectors(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        context: Option<&str>,
        max_records: usize,
        cursor: Option<&str>,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        let identity_hash = vector_identity(identity)?;
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let page = async {
            let (snapshot, _) = self
                .consolidate_snapshot_in(
                    &mut transaction,
                    principal,
                    space_id,
                    subject_id,
                    context,
                    max_records,
                    cursor,
                )
                .await?;
            if page_fact(&snapshot.records) != expected {
                return Err(revision_conflict(
                    "the authorized consolidation page moved while the query was embedded; retry \
                     the consolidation",
                ));
            }
            let live_pairs: Vec<(&str, u64)> = snapshot
                .records
                .iter()
                .filter_map(|record| match record {
                    RetainedRecord::LiveRecord(live) => {
                        Some((live.record_id.as_str(), live.revision.get()))
                    }
                    RetainedRecord::TombstonedRecord(_) => None,
                })
                .collect();
            let stored = match vectors::read_record_vectors(
                &mut **transaction,
                &identity_hash,
                &live_pairs,
                identity.dim,
            )
            .await
            {
                SpokeResult::Ok(vectors) => vectors,
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            };
            let mut stored = stored.into_iter();
            let rows = snapshot
                .records
                .into_iter()
                .map(|record| {
                    let vector = match &record {
                        RetainedRecord::LiveRecord(_) => {
                            stored.next().expect("one lookup per live record")
                        }
                        RetainedRecord::TombstonedRecord(_) => None,
                    };
                    PageVector { record, vector }
                })
                .collect();
            Ok(rows)
        }
        .await;
        finish_transaction!(transaction, page, |_, error| internal(format!(
            "consolidation vector read transaction could not commit: {error}"
        )))
    }

    async fn capture(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        rendered: &Value,
    ) -> Result<CaptureOutcome, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let captured = async {
            let (body, replayed) = match self
                .adapter
                .capture_with_replay(&mut transaction, principal, rendered.clone())
                .await
            {
                SpokeResult::Ok((MemoryStage::Ready(body), replayed)) => (body, replayed),
                SpokeResult::Ok((other, _)) => {
                    return Err(internal(format!(
                        "memory.capture returned an unserveable stage: {other:?}"
                    )))
                }
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            };
            let candidate_ids = candidate_ids(&body)?;
            // The capture transaction has just written (or replayed) this key's receipt; reading
            // it here keeps the answer from needing a lookup after the commit.
            let op = MemoryAdapter::op(
                request.space_id.as_str(),
                principal_id(principal),
                "memory.capture",
                Some(request.idempotency_key.as_str()),
                rendered,
            )
            .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
            let receipt = admission::probe(&SqliteMemoryRepository, &mut transaction, &op)
                .await
                .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?
                .ok_or_else(|| internal("the capture transaction wrote no receipt".to_string()))?;
            let decision = if replayed {
                absorb_decision(
                    &mut transaction,
                    request.space_id.as_str(),
                    request.subject_id.as_str(),
                    &body,
                    &candidate_ids,
                )
                .await?
            } else {
                None
            };
            let mut candidates = Vec::with_capacity(candidate_ids.len());
            for candidate_id in candidate_ids {
                let lifecycle = if replayed {
                    if matches!(
                        &decision,
                        Some(pending)
                            if pending
                                .iter()
                                .any(|id| id.as_str() == Some(candidate_id.as_str()))
                    ) {
                        CandidateLifecycle::PendingDecision
                    } else {
                        replayed_lifecycle(
                            &mut transaction,
                            request.space_id.as_str(),
                            &candidate_id,
                        )
                        .await?
                    }
                } else {
                    CandidateLifecycle::Pending
                };
                candidates.push(CapturedCandidate {
                    candidate_id,
                    lifecycle,
                });
            }
            Ok(CaptureOutcome {
                candidates,
                replayed,
                receipt,
            })
        }
        .await;
        finish_transaction!(transaction, captured, |_, error| internal(format!(
            "capture transaction could not commit: {error}"
        )))
    }

    async fn record_absorb_pending(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError> {
        self.record_absorb_pending_with_escalations(
            principal,
            request,
            body,
            pending_candidate_ids,
            &[],
        )
        .await
    }

    async fn record_absorb_pending_with_escalations(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
        escalations: &[AbsorbEscalation],
    ) -> Result<(), SpiError> {
        if pending_candidate_ids.is_empty() && escalations.is_empty() {
            return Ok(());
        }
        let op = MemoryAdapter::op(
            request.space_id.as_str(),
            principal_id(principal),
            "memory.capture",
            Some(request.idempotency_key.as_str()),
            body,
        )
        .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
        let space = SpaceId::new(request.space_id.to_string());
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN IMMEDIATE").await?;
        let recorded = async {
            let receipt = admission::probe(&SqliteMemoryRepository, &mut transaction, &op)
                .await
                .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?
                .ok_or_else(|| {
                    internal("no committed capture receipt for this absorb".to_string())
                })?;
            let ReceiptState::Committed { result, .. } = &receipt.state else {
                return Err(internal(format!(
                    "capture receipt {} is not committed",
                    receipt.receipt_id
                )));
            };
            let captured = result
                .get("candidate_ids")
                .and_then(Value::as_array)
                .ok_or_else(|| {
                    internal(format!(
                        "capture receipt {} carries no candidate_ids",
                        receipt.receipt_id
                    ))
                })?;
            let mut pending = Vec::with_capacity(pending_candidate_ids.len());
            for candidate in captured {
                let candidate = candidate.as_str().ok_or_else(|| {
                    internal(format!(
                        "capture receipt {} holds a non-string candidate id",
                        receipt.receipt_id
                    ))
                })?;
                if pending_candidate_ids.contains(&candidate) {
                    pending.push(candidate.to_string());
                }
            }
            if pending.len() != pending_candidate_ids.len() {
                return Err(internal(format!(
                    "absorb decision names a candidate capture receipt {} does not hold",
                    receipt.receipt_id
                )));
            }
            let pending_set: HashSet<&str> = pending.iter().map(String::as_str).collect();
            let mut escalation_values = Vec::with_capacity(escalations.len());
            for escalation in escalations {
                if !pending_set.contains(escalation.candidate_id.as_str()) {
                    return Err(internal(format!(
                        "absorb escalation names candidate {} outside pending set",
                        escalation.candidate_id
                    )));
                }
                if escalation.rationale.trim().is_empty() {
                    return Err(internal(format!(
                        "absorb escalation for candidate {} carries an empty rationale",
                        escalation.candidate_id
                    )));
                }
                let mut value = serde_json::to_value(escalation).map_err(|error| {
                    internal(format!("absorb escalation could not be encoded: {error}"))
                })?;
                let revision = SqliteMemoryRepository
                    .candidate(&mut transaction, &space, &escalation.candidate_id)
                    .await
                    .map_err(|error| {
                        internal(format!(
                            "absorb escalation candidate could not be read: {error}"
                        ))
                    })?
                    .map(|candidate| candidate.revision.as_u64().unwrap_or(0));
                if let Some(object) = value.as_object_mut() {
                    object.insert("candidate_revision".to_string(), json!(revision));
                }
                escalation_values.push(value);
            }
            let marker_result = if escalation_values.is_empty() {
                json!({ "pending_candidate_ids": pending })
            } else {
                json!({
                    "pending_candidate_ids": pending,
                    "escalations": escalation_values,
                })
            };
            let now = crate::spoke::policy::timestamp(op.now);
            let marker = MemoryJournalRow {
                seq: 0,
                receipt_id: receipt.receipt_id.clone(),
                space_id: space.clone(),
                subject_id: SubjectId::new(request.subject_id.to_string()),
                requester: CallerId::new(principal_id(principal)),
                operation: ABSORB_DECISION_OP.to_string(),
                idempotency_key: Some(request.idempotency_key.to_string()),
                state: "applied".to_string(),
                targets: Vec::new(),
                result: Some(marker_result),
                created_at: now.clone(),
                updated_at: now,
            };
            match SqliteMemoryRepository
                .journal_intent(&mut transaction, &space, &receipt.receipt_id)
                .await
                .map_err(|error| internal(format!("absorb decision could not be read: {error}")))?
            {
                Some(existing)
                    if existing.subject_id != marker.subject_id
                        || existing.requester != marker.requester
                        || existing.operation != marker.operation
                        || existing.idempotency_key != marker.idempotency_key
                        || existing.state != marker.state
                        || !existing.targets.is_empty()
                        || existing.result.as_ref() != marker.result.as_ref() =>
                {
                    return Err(internal(format!(
                        "capture receipt {} holds an inconsistent absorb decision",
                        receipt.receipt_id
                    )))
                }
                Some(_) => {}
                None => SqliteMemoryRepository
                    .insert_journal_intent(&mut transaction, &marker)
                    .await
                    .map_err(|error| {
                        internal(format!("absorb decision could not be written: {error}"))
                    })?,
            }
            Ok(())
        }
        .await;
        finish_transaction!(transaction, recorded, |_, error| internal(format!(
            "absorb decision transaction could not commit: {error}"
        )))
    }

    async fn absorb_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let snapshot = async {
            let body = ready(
                self.adapter
                    .get_candidate(
                        &mut transaction,
                        principal,
                        json!({ "space_id": space_id, "candidate_id": candidate_id }),
                    )
                    .await,
                "memory.candidates.get",
            )?;
            let candidate: MemoryCandidate =
                serde_json::from_value(body.get("candidate").cloned().ok_or_else(|| {
                    internal("memory.candidates.get carries no candidate".to_string())
                })?)
                .map_err(|error| {
                    internal(format!(
                        "memory.candidates.get candidate does not decode: {error}"
                    ))
                })?;
            let MemoryCandidate::PendingCandidate(pending) = &candidate else {
                return Ok(AbsorbSnapshot {
                    candidate,
                    records: Vec::new(),
                });
            };
            let mut request = json!({
                "space_id": space_id,
                "subject_id": &pending.subject_id,
                "selection": selection(&pending.capture_scope),
                "budget": { "max_items": max_items },
            });
            let text = pending.proposed.content.text.trim();
            if !text.is_empty() {
                request["query"] = json!(text);
            }
            let records = ready(
                self.adapter
                    .recall(&mut transaction, principal, request)
                    .await,
                "memory.recall",
            );
            let records = decode_records(records?)?;
            Ok(AbsorbSnapshot { candidate, records })
        }
        .await;
        finish_transaction!(transaction, snapshot, |_, error| internal(format!(
            "absorb read transaction could not commit: {error}"
        )))
    }

    async fn absorb_hybrid_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        identity: &EmbeddingIdentity,
        query_vector: &[f32],
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        let identity_hash = vector_identity(identity)?;
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let snapshot = async {
            let body = ready(
                self.adapter
                    .get_candidate(
                        &mut transaction,
                        principal,
                        json!({ "space_id": space_id, "candidate_id": candidate_id }),
                    )
                    .await,
                "memory.candidates.get",
            )?;
            let candidate: MemoryCandidate =
                serde_json::from_value(body.get("candidate").cloned().ok_or_else(|| {
                    internal("memory.candidates.get carries no candidate".to_string())
                })?)
                .map_err(|error| {
                    internal(format!(
                        "memory.candidates.get candidate does not decode: {error}"
                    ))
                })?;
            let MemoryCandidate::PendingCandidate(pending) = &candidate else {
                return Ok(AbsorbSnapshot {
                    candidate,
                    records: Vec::new(),
                });
            };
            let live_records = match self
                .adapter
                .admitted_live_records(
                    &mut transaction,
                    principal,
                    space_id,
                    pending.subject_id.as_str(),
                    &pending.capture_scope,
                )
                .await
            {
                SpokeResult::Ok(records) => records,
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            };
            if live_records.is_empty() || max_items == 0 {
                return Ok(AbsorbSnapshot {
                    candidate,
                    records: Vec::new(),
                });
            }
            let live_pairs: Vec<(&str, u64)> = live_records
                .iter()
                .filter_map(|record| match record {
                    RetainedRecord::LiveRecord(live) => {
                        Some((live.record_id.as_str(), live.revision.get()))
                    }
                    RetainedRecord::TombstonedRecord(_) => None,
                })
                .collect();
            let mut stored_vectors: Vec<Option<Vec<f32>>> = Vec::with_capacity(live_pairs.len());
            for chunk in live_pairs.chunks(VECTOR_READ_CHUNK) {
                match vectors::read_record_vectors(
                    &mut **transaction,
                    &identity_hash,
                    chunk,
                    identity.dim,
                )
                .await
                {
                    SpokeResult::Ok(chunk_vecs) => stored_vectors.extend(chunk_vecs),
                    SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
                }
            }
            // `admitted_live_records` already returns records ordered by
            // `created_at DESC, record_id ASC`, so index `idx` is that exact tie-breaker.
            let query_text = pending.proposed.content.text.trim();
            let terms = crate::spoke::policy::query_terms(query_text);
            let mut lex_hits: Vec<(usize, usize)> = Vec::new();
            let mut vec_hits: Vec<(usize, f64, &str)> = Vec::new();
            let mut vector_iter = stored_vectors.into_iter();
            for (idx, record) in live_records.iter().enumerate() {
                let RetainedRecord::LiveRecord(live) = record else {
                    continue;
                };
                let lex_score = crate::spoke::policy::recall_score(&live.content.text, &terms);
                if lex_score > 0 {
                    lex_hits.push((idx, lex_score));
                }
                if let Some(stored_vec) = vector_iter.next().flatten() {
                    if let Some(sim) = cosine_sim(query_vector, &stored_vec) {
                        if sim > 0.0 {
                            vec_hits.push((idx, sim, live.record_id.as_str()));
                        }
                    }
                }
            }
            // Lexical rank 1..=L: score DESC, then created_at DESC / record_id ASC (`idx ASC`).
            lex_hits.sort_by(|(l_idx, l_score), (r_idx, r_score)| {
                r_score.cmp(l_score).then_with(|| l_idx.cmp(r_idx))
            });
            // Vector rank 1..=V: cosine DESC, then record_id ASC.
            vec_hits.sort_by(|(_, l_sim, l_id), (_, r_sim, r_id)| {
                r_sim.total_cmp(l_sim).then_with(|| l_id.cmp(r_id))
            });
            let mut rrf_scores: Vec<f64> = vec![0.0; live_records.len()];
            for (rank0, (idx, _)) in lex_hits.into_iter().enumerate() {
                rrf_scores[idx] += 1.0 / (ABSORB_RRF_K + (rank0 + 1) as f64);
            }
            for (rank0, (idx, _, _)) in vec_hits.into_iter().enumerate() {
                rrf_scores[idx] += 1.0 / (ABSORB_RRF_K + (rank0 + 1) as f64);
            }
            let mut order: Vec<usize> = (0..live_records.len()).collect();
            order.sort_by(|&l_idx, &r_idx| {
                rrf_scores[r_idx]
                    .total_cmp(&rrf_scores[l_idx])
                    .then_with(|| l_idx.cmp(&r_idx))
            });
            let limit = usize::try_from(max_items).unwrap_or(usize::MAX);
            let mut slots: Vec<Option<RetainedRecord>> =
                live_records.into_iter().map(Some).collect();
            let mut seen_ids: HashSet<String> = HashSet::with_capacity(limit.min(slots.len()));
            let mut records: Vec<RetainedRecord> = Vec::with_capacity(limit.min(slots.len()));
            for idx in order {
                if records.len() >= limit {
                    break;
                }
                if let Some(record) = slots[idx].take() {
                    let id = match &record {
                        RetainedRecord::LiveRecord(live) => live.record_id.as_str().to_string(),
                        RetainedRecord::TombstonedRecord(tomb) => {
                            tomb.record_id.as_str().to_string()
                        }
                    };
                    if seen_ids.insert(id) {
                        records.push(record);
                    }
                }
            }
            Ok(AbsorbSnapshot { candidate, records })
        }
        .await;
        finish_transaction!(transaction, snapshot, |_, error| internal(format!(
            "absorb hybrid read transaction could not commit: {error}"
        )))
    }

    #[allow(clippy::too_many_arguments)]
    async fn list_pending_candidates(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        context: Option<&str>,
        limit: usize,
        cursor: Option<&str>,
        skip_escalated: bool,
    ) -> Result<(Vec<String>, bool, Option<String>), SpiError> {
        let resume = match cursor {
            Some(raw) => Some(decode_absorb_pending_cursor(
                raw, space_id, subject_id, context,
            )?),
            None => None,
        };
        if limit == 0 {
            return Ok((Vec::new(), false, None));
        }
        let max_page = crate::spoke::policy::MAX_PAGE_SIZE_BOUND.get();
        let space = SpaceId::new(space_id.to_string());
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let listed = async {
            let mut escalated: HashSet<(String, u64)> = HashSet::new();
            if skip_escalated {
                let dismissed = dismissed_escalation_ids(&mut transaction, space_id).await?;
                let rows: Vec<(String, String, Option<String>)> = sqlx::query_as(
                    "SELECT receipt_id, op, result_json FROM memory_journal \
                     WHERE space_id = ?1 AND state = 'applied' \
                       AND op IN (?2, ?3)",
                )
                .bind(space.as_str())
                .bind(ABSORB_ESCALATION_OP)
                .bind(ABSORB_DECISION_OP)
                .fetch_all(&mut **transaction)
                .await
                .map_err(|error| {
                    internal(format!(
                        "durable escalation markers could not be read: {error}"
                    ))
                })?;
                for (receipt_id, op, raw) in rows {
                    let Some(raw) = raw else { continue };
                    let Ok(value) = serde_json::from_str::<Value>(&raw) else {
                        continue;
                    };
                    if op == ABSORB_DECISION_OP {
                        for item in value
                            .get("escalations")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                        {
                            if let (Some(id), Some(revision)) = (
                                item.get("candidate_id").and_then(Value::as_str),
                                item.get("candidate_revision").and_then(Value::as_u64),
                            ) {
                                if dismissed.contains(&format!("{receipt_id}:{id}")) {
                                    continue;
                                }
                                escalated.insert((id.to_string(), revision));
                            }
                        }
                    } else if !dismissed.contains(&receipt_id) {
                        if let (Some(id), Some(revision)) = (
                            value.get("candidate_id").and_then(Value::as_str),
                            value.get("candidate_revision").and_then(Value::as_u64),
                        ) {
                            escalated.insert((id.to_string(), revision));
                        }
                    }
                }
            }
            let mut collected: Vec<String> = Vec::with_capacity(limit);
            let mut last_collected: Option<(String, String)> = None;
            let mut has_more = false;
            let mut page_cursor: Option<String> = None;
            'pages: loop {
                let mut req = json!({
                    "space_id": space_id,
                    "subject_id": subject_id,
                    "status": "pending",
                    "limit": max_page,
                });
                if let Some(cursor_val) = &page_cursor {
                    req["cursor"] = json!(cursor_val);
                }
                let body = ready(
                    self.adapter
                        .list_candidates(&mut transaction, principal, req)
                        .await,
                    "memory.candidates.list",
                )?;
                let candidates = body
                    .get("candidates")
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        internal("memory.candidates.list carries no candidates array".to_string())
                    })?;
                for raw_candidate in candidates {
                    let candidate_id = raw_candidate
                        .get("candidate_id")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            internal("memory.candidates.list candidate carries no id".to_string())
                        })?
                        .to_string();
                    let created_at = raw_candidate
                        .get("created_at")
                        .and_then(Value::as_str)
                        .ok_or_else(|| {
                            internal(
                                "memory.candidates.list candidate carries no created_at"
                                    .to_string(),
                            )
                        })?
                        .to_string();
                    let key = (created_at, candidate_id);
                    if resume.as_ref().is_some_and(|resume| key <= *resume)
                        || last_collected.as_ref().is_some_and(|last| key <= *last)
                    {
                        continue;
                    }
                    let candidate: MemoryCandidate = serde_json::from_value(raw_candidate.clone())
                        .map_err(|error| {
                            internal(format!(
                                "memory.candidates.list candidate does not decode: {error}"
                            ))
                        })?;
                    if !candidate_matches_context(&candidate, context) {
                        continue;
                    }
                    let MemoryCandidate::PendingCandidate(pending) = candidate else {
                        continue;
                    };
                    if skip_escalated
                        && escalated.contains(&(key.1.clone(), pending.revision.get()))
                    {
                        continue;
                    }
                    if collected.len() >= limit {
                        has_more = true;
                        break 'pages;
                    }
                    collected.push(key.1.clone());
                    last_collected = Some(key);
                }
                match body
                    .get("next_cursor")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                {
                    Some(next) => page_cursor = Some(next),
                    None => break 'pages,
                }
            }
            let continuation = if has_more {
                last_collected.as_ref().map(|(created_at, candidate_id)| {
                    encode_absorb_pending_cursor(
                        space_id,
                        subject_id,
                        context,
                        created_at,
                        candidate_id,
                    )
                })
            } else {
                None
            };
            Ok((collected, has_more, continuation))
        }
        .await;
        finish_transaction!(transaction, listed, |_, error| internal(format!(
            "list pending candidates transaction could not commit: {error}"
        )))
    }

    async fn record_candidate_escalation(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        idempotency_key: &str,
        escalation: &AbsorbEscalation,
    ) -> Result<(), SpiError> {
        let requester = principal_id(principal);
        let space = SpaceId::new(space_id.to_string());
        let now = crate::spoke::policy::timestamp(Utc::now());
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN IMMEDIATE").await?;
        let recorded = async {
            self.adapter
                .require_space_grants(&mut transaction, principal, space_id, &["recall"])
                .await?;
            let Some(candidate) = SqliteMemoryRepository
                .candidate(&mut transaction, &space, &escalation.candidate_id)
                .await
                .map_err(|error| {
                    internal(format!(
                        "absorb escalation candidate could not be read: {error}"
                    ))
                })?
            else {
                return Ok(());
            };
            if !matches!(candidate.state, CandidateState::Pending { .. }) {
                return Ok(());
            }
            let revision = candidate.revision.as_u64().unwrap_or(0);
            let receipt_id = current_escalation_slot(
                &mut transaction,
                space_id,
                subject_id,
                &escalation.candidate_id,
                revision,
            )
            .await?;
            let mut result = serde_json::to_value(escalation).map_err(|error| {
                internal(format!("absorb escalation could not be encoded: {error}"))
            })?;
            if let Some(object) = result.as_object_mut() {
                object.insert("candidate_revision".to_string(), json!(revision));
            }
            let marker = MemoryJournalRow {
                seq: 0,
                receipt_id: receipt_id.clone(),
                space_id: space.clone(),
                subject_id: SubjectId::new(subject_id.to_string()),
                requester: CallerId::new(requester),
                operation: ABSORB_ESCALATION_OP.to_string(),
                idempotency_key: Some(idempotency_key.to_string()),
                state: "applied".to_string(),
                targets: Vec::new(),
                result: Some(result),
                created_at: now.clone(),
                updated_at: now,
            };
            match SqliteMemoryRepository
                .journal_intent(&mut transaction, &space, &receipt_id)
                .await
                .map_err(|error| {
                    internal(format!("absorb escalation could not be read: {error}"))
                })? {
                Some(existing)
                    if existing.operation != ABSORB_ESCALATION_OP
                        || existing.state != "applied" =>
                {
                    return Err(internal(format!(
                        "escalation receipt {receipt_id} holds an inconsistent marker"
                    )))
                }
                Some(_) => {}
                None => SqliteMemoryRepository
                    .insert_journal_intent(&mut transaction, &marker)
                    .await
                    .map_err(|error| {
                        internal(format!("absorb escalation could not be written: {error}"))
                    })?,
            }
            Ok(())
        }
        .await;
        finish_transaction!(transaction, recorded, |_, error| internal(format!(
            "absorb escalation transaction could not commit: {error}"
        )))
    }

    async fn recorded_candidate_escalation(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        _idempotency_key: &str,
        candidate_id: &str,
    ) -> Result<Option<AbsorbEscalation>, SpiError> {
        let space = SpaceId::new(space_id.to_string());
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let loaded = async {
            self.adapter
                .require_space_grants(&mut transaction, principal, space_id, &["recall"])
                .await?;
            let Some(candidate) = SqliteMemoryRepository
                .candidate(&mut transaction, &space, candidate_id)
                .await
                .map_err(|error| {
                    internal(format!(
                        "absorb escalation candidate could not be read: {error}"
                    ))
                })?
            else {
                return Ok(None);
            };
            if !matches!(candidate.state, CandidateState::Pending { .. }) {
                return Ok(None);
            }
            let revision = candidate.revision.as_u64().unwrap_or(0);
            let receipt_id = current_escalation_slot(
                &mut transaction,
                space_id,
                subject_id,
                candidate_id,
                revision,
            )
            .await?;
            let Some(existing) = SqliteMemoryRepository
                .journal_intent(&mut transaction, &space, &receipt_id)
                .await
                .map_err(|error| {
                    internal(format!("absorb escalation could not be read: {error}"))
                })?
            else {
                return Ok(None);
            };
            if existing.space_id.as_str() != space.as_str()
                || existing.subject_id.as_str() != subject_id
                || existing.operation != ABSORB_ESCALATION_OP
                || existing.state != "applied"
                || !existing.targets.is_empty()
            {
                return Err(internal(format!(
                    "escalation receipt {receipt_id} holds an inconsistent marker"
                )));
            }
            let raw = existing.result.ok_or_else(|| {
                internal(format!(
                    "escalation receipt {receipt_id} holds no result payload"
                ))
            })?;
            let recorded_revision = raw.get("candidate_revision").and_then(Value::as_u64);
            let escalation: AbsorbEscalation =
                serde_json::from_value(raw.clone()).map_err(|error| {
                    internal(format!(
                        "escalation receipt {receipt_id} did not decode: {error}"
                    ))
                })?;
            if escalation.candidate_id != candidate_id || escalation.rationale.trim().is_empty() {
                return Err(internal(format!(
                    "escalation receipt {receipt_id} holds an invalid escalation payload"
                )));
            }
            if recorded_revision.is_some_and(|recorded| recorded != revision) {
                return Ok(None);
            }
            Ok(Some(escalation))
        }
        .await;
        finish_transaction!(transaction, loaded, |_, error| internal(format!(
            "absorb escalation read transaction could not commit: {error}"
        )))
    }

    async fn record_judge_provenance(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: &str,
        idempotency_key: &str,
        target_id: &str,
        provenance: &JudgeProvenance,
    ) -> Result<(), SpiError> {
        let requester = principal_id(principal);
        let space = SpaceId::new(space_id.to_string());
        let now = crate::spoke::policy::timestamp(Utc::now());
        let digest = blake3::hash(
            format!(
                "{space_id}:{subject_id}:{idempotency_key}:{target_id}:{}:{}",
                provenance.model, provenance.route
            )
            .as_bytes(),
        )
        .to_hex();
        let receipt_id = format!("jdg_{}", &digest.as_str()[..24]);
        let mut result = serde_json::to_value(provenance)
            .map_err(|error| internal(format!("judge provenance could not be encoded: {error}")))?;
        if let Some(object) = result.as_object_mut() {
            object.insert("target_id".to_string(), json!(target_id));
        }
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN IMMEDIATE").await?;
        let recorded = async {
            self.adapter
                .require_space_grants(&mut transaction, principal, space_id, &["recall"])
                .await?;
            // Match `review_candidate` write admission before mutating `memory_candidates` or
            // persisting a direct-settlement (`!escalated`) receipt on a candidate row.
            let candidate_head = SqliteMemoryRepository
                .candidate_head(&mut transaction, &space, target_id)
                .await
                .map_err(|error| {
                    internal(format!("candidate head could not be read: {error}"))
                })?;
            let can_mirror_candidate = if let Some(head) = candidate_head.as_ref() {
                let auth_now = Utc::now();
                let grant_rows =
                    mindcore_sqlite::decodable_grants(&mut transaction, &space, Some(requester))
                        .await
                        .map_err(|error| {
                            internal(format!("candidate write grants could not be read: {error}"))
                        })?;
                let live_grants = admission::live_wire_grants(&grant_rows, auth_now)
                    .map_err(|reject| internal(reject.into_spoke().message))?;
                let write_reqs = [
                    admission::placement_requirement("review", &head.subject_id, &head.capture_scope),
                    admission::placement_requirement(
                        "records_write",
                        &head.subject_id,
                        &head.capture_scope,
                    ),
                ];
                let space_writable = SqliteMemoryRepository
                    .space(&mut transaction, &space)
                    .await
                    .map_err(|error| internal(format!("space state could not be read: {error}")))?
                    .is_some_and(|row| row.status != "frozen");
                let has_write_grant = admission::one_grant_covers(
                    &live_grants,
                    requester,
                    space_id,
                    auth_now,
                    &write_reqs,
                );
                if !provenance.escalated {
                    if !space_writable {
                        return Err(SpiError::PolicyRejected(format!(
                            "space {space_id} is frozen"
                        )));
                    }
                    if !has_write_grant {
                        return Err(SpiError::PolicyRejected(format!(
                            "principal {requester} lacks review/records_write authority on candidate {target_id}"
                        )));
                    }
                }
                space_writable && has_write_grant && !provenance.escalated
            } else {
                false
            };
            let marker = MemoryJournalRow {
                seq: 0,
                receipt_id: receipt_id.clone(),
                space_id: space.clone(),
                subject_id: SubjectId::new(subject_id.to_string()),
                requester: CallerId::new(requester),
                operation: JUDGE_DECISION_OP.to_string(),
                idempotency_key: Some(idempotency_key.to_string()),
                state: "applied".to_string(),
                targets: Vec::new(),
                result: Some(result),
                created_at: now.clone(),
                updated_at: now,
            };
            if SqliteMemoryRepository
                .journal_intent(&mut transaction, &space, &receipt_id)
                .await
                .map_err(|error| internal(format!("judge provenance could not be read: {error}")))?
                .is_none()
            {
                SqliteMemoryRepository
                    .insert_journal_intent(&mut transaction, &marker)
                    .await
                    .map_err(|error| {
                        internal(format!("judge provenance could not be written: {error}"))
                    })?;
            }
            // Mirror compact non-breaking provenance into `extensions_json` on matching candidate
            // rows only under verified write authority (zero migration; `0027_memory_extensions.sql`).
            if can_mirror_candidate {
                let existing_ext: Option<String> = sqlx::query_scalar(
                    "SELECT extensions_json FROM memory_candidates \
                     WHERE space_id = ?1 AND candidate_id = ?2",
                )
                .bind(space_id)
                .bind(target_id)
                .fetch_optional(&mut **transaction)
                .await
                .map_err(|error| {
                    internal(format!("candidate extensions could not be read: {error}"))
                })?;
                if let Some(raw_ext) = existing_ext {
                    let mut ext_obj: Map<String, Value> = serde_json::from_str(&raw_ext)
                        .map_err(|error| {
                            internal(format!("candidate extensions invalid: {error}"))
                        })?;
                    let mindcore_entry = ext_obj
                        .entry("mindcore".to_string())
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(mindcore_map) = mindcore_entry.as_object_mut() {
                        mindcore_map.insert(
                            "judge".to_string(),
                            json!({
                                "model": provenance.model,
                                "contract_digest": provenance.contract_digest,
                                "escalated": provenance.escalated,
                                "receipt": receipt_id,
                            }),
                        );
                    }
                    let updated_ext = serde_json::to_string(&ext_obj).map_err(|error| {
                        internal(format!("candidate extensions encode failed: {error}"))
                    })?;
                    sqlx::query(
                        "UPDATE memory_candidates SET extensions_json = ?1 \
                         WHERE space_id = ?2 AND candidate_id = ?3",
                    )
                    .bind(updated_ext)
                    .bind(space_id)
                    .bind(target_id)
                    .execute(&mut **transaction)
                    .await
                    .map_err(|error| {
                        internal(format!("candidate extensions update failed: {error}"))
                    })?;
                }
            }
            Ok(())
        }
        .await;
        finish_transaction!(transaction, recorded, |_, error| internal(format!(
            "judge provenance transaction could not commit: {error}"
        )))
    }

    async fn review_candidate(
        &self,
        principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let space = SpaceId::new(request.space_id.to_string());
        let Some(publisher) = self.publisher.as_ref() else {
            let mut lease = self.lease().await?;
            let mut transaction = Self::begin(&mut lease, "BEGIN IMMEDIATE").await?;
            let settled = async {
                self.revalidate_cited(&mut transaction, principal, &request.space_id, cited)
                    .await?;
                match self
                    .adapter
                    .review_candidate(&mut transaction, principal, render(request, "review")?)
                    .await
                {
                    SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => {
                        let intent = self
                            .staged_intent(&mut transaction, &space, &receipt_id)
                            .await?;
                        let settled = self
                            .staged_revisions(&mut transaction, &space, &intent)
                            .await?;
                        match self
                            .adapter
                            .settle_journal(&mut transaction, &space, &receipt_id)
                            .await
                        {
                            SpokeResult::Ok(_) => Ok(settled),
                            SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
                        }
                    }
                    SpokeResult::Ok(MemoryStage::Ready(body)) => {
                        self.ready_revisions(&mut transaction, &space, &body).await
                    }
                    SpokeResult::Ok(other) => Err(internal(format!(
                        "expected a journaled or ready stage, got {other:?}"
                    ))),
                    SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
                }
            }
            .await;
            return finish_transaction!(transaction, settled, |_, error| {
                uncertain_commit("review settlement", error)
            });
        };
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let staged = async {
            self.revalidate_cited(&mut transaction, principal, &request.space_id, cited)
                .await?;
            let receipt_id = journal_pending(
                self.adapter
                    .review_candidate(&mut transaction, principal, render(request, "review")?)
                    .await,
            )?;
            let intent = self
                .staged_intent(&mut transaction, &space, &receipt_id)
                .await?;
            let settled = self
                .staged_revisions(&mut transaction, &space, &intent)
                .await?;
            Ok::<_, SpiError>((receipt_id, settled, intent.targets))
        }
        .await;
        let (receipt_id, settled, targets) = match staged {
            Ok(staged) => {
                if let Err(error) = transaction.commit().await {
                    return Err(uncertain_commit(
                        &format!("review staging for receipt {}", staged.0),
                        error,
                    ));
                }
                // The handle owns one connection and the settlement leg takes its own lease: the
                // staging lease goes back before that acquisition, or settlement would wait on the
                // connection this call still holds.
                drop(lease);
                staged
            }
            Err(error) => {
                let _ = transaction.rollback().await;
                return Err(error);
            }
        };
        self.settle_staged(publisher, &space, &[(receipt_id, targets)])
            .await?
            .ok_or_else(|| internal("the settled review carries no receipt".to_string()))?;
        Ok(settled)
    }

    async fn update_candidate(
        &self,
        principal: &Principal,
        space_id: &str,
        update: &MemoryRecordsUpdateRequest,
        dismiss: &MemoryCandidatesDismissRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError> {
        let space = SpaceId::new(space_id.to_string());
        let target_record_id = match update {
            MemoryRecordsUpdateRequest::Variant0 { record_id, .. }
            | MemoryRecordsUpdateRequest::Variant1 { record_id, .. } => record_id.as_str(),
        };
        let Some(publisher) = self.publisher.as_ref() else {
            let mut lease = self.lease().await?;
            let mut transaction = Self::begin(&mut lease, "BEGIN IMMEDIATE").await?;
            let settled = async {
                self.revalidate_update_placement(
                    &mut transaction,
                    &space,
                    dismiss.candidate_id.as_str(),
                    target_record_id,
                )
                .await?;
                self.revalidate_cited(&mut transaction, principal, space_id, cited)
                    .await?;
                let mut to_settle = Vec::with_capacity(2);
                let mut settled = Vec::new();
                for stage in [
                    self.adapter
                        .update_record(&mut transaction, principal, render(update, "update")?)
                        .await,
                    self.adapter
                        .dismiss_candidate(&mut transaction, principal, render(dismiss, "dismiss")?)
                        .await,
                ] {
                    match stage {
                        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => {
                            let intent = self
                                .staged_intent(&mut transaction, &space, &receipt_id)
                                .await?;
                            settled.extend(
                                self.staged_revisions(&mut transaction, &space, &intent)
                                    .await?,
                            );
                            to_settle.push(receipt_id);
                        }
                        SpokeResult::Ok(MemoryStage::Ready(body)) => {
                            settled.extend(
                                self.ready_revisions(&mut transaction, &space, &body)
                                    .await?,
                            );
                        }
                        SpokeResult::Ok(other) => {
                            return Err(internal(format!(
                                "expected a journaled or ready stage, got {other:?}"
                            )));
                        }
                        SpokeResult::Reject(reject) => {
                            return Err(SpiError::Settlement(reject));
                        }
                    }
                }
                for receipt_id in to_settle {
                    if let SpokeResult::Reject(reject) = self
                        .adapter
                        .settle_journal(&mut transaction, &space, &receipt_id)
                        .await
                    {
                        return Err(SpiError::Settlement(reject));
                    }
                }
                Ok(settled)
            }
            .await;
            return finish_transaction!(transaction, settled, |_, error| {
                uncertain_commit("update settlement", error)
            });
        };
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let staged = async {
            self.revalidate_update_placement(
                &mut transaction,
                &space,
                dismiss.candidate_id.as_str(),
                target_record_id,
            )
            .await?;
            self.revalidate_cited(&mut transaction, principal, space_id, cited)
                .await?;
            let update_receipt = journal_pending(
                self.adapter
                    .update_record(&mut transaction, principal, render(update, "update")?)
                    .await,
            )?;
            let dismiss_receipt = journal_pending(
                self.adapter
                    .dismiss_candidate(&mut transaction, principal, render(dismiss, "dismiss")?)
                    .await,
            )?;
            let mut intents = Vec::with_capacity(2);
            let mut settled = Vec::new();
            for receipt_id in [&update_receipt, &dismiss_receipt] {
                let intent = self
                    .staged_intent(&mut transaction, &space, receipt_id)
                    .await?;
                settled.extend(
                    self.staged_revisions(&mut transaction, &space, &intent)
                        .await?,
                );
                intents.push((receipt_id.clone(), intent.targets));
            }
            Ok::<_, SpiError>((settled, intents, update_receipt, dismiss_receipt))
        }
        .await;
        let (settled, intents) = match staged {
            Ok(staged) => {
                if let Err(error) = transaction.commit().await {
                    let (.., update_receipt, dismiss_receipt) = &staged;
                    return Err(uncertain_commit(
                        &format!("update staging for receipts {update_receipt}, {dismiss_receipt}"),
                        error,
                    ));
                }
                // The settlement leg takes its own lease of this handle's only connection.
                drop(lease);
                (staged.0, staged.1)
            }
            Err(error) => {
                let _ = transaction.rollback().await;
                return Err(error);
            }
        };
        let _ = self.settle_staged(publisher, &space, &intents).await?;
        Ok(settled)
    }

    async fn settled_record(
        &self,
        principal: &Principal,
        space_id: &str,
        record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let record = async {
            let body = ready(
                self.adapter
                    .get_record(
                        &mut transaction,
                        principal,
                        json!({ "space_id": space_id, "record_id": record_id }),
                    )
                    .await,
                "memory.records.get",
            )?;
            let record = decode_record(body)?;
            Ok(match record {
                RetainedRecord::LiveRecord(live) => Some(SettledRecord {
                    record_id: live.record_id.as_str().to_string(),
                    revision: live.revision.get(),
                    text: live.content.text,
                }),
                RetainedRecord::TombstonedRecord(_) => None,
            })
        }
        .await;
        finish_transaction!(transaction, record, |_, error| internal(format!(
            "settled record read transaction could not commit: {error}"
        )))
    }

    async fn settle_recall(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        _identity: Option<&EmbeddingIdentity>,
        expected: &SnapshotFact,
        _fills: &[RecordFill],
        plan: &KnowledgeReadPlan,
        knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError> {
        let mut lease = self.lease().await?;
        let mut transaction =
            TransactionGuard::begin(&mut lease, "BEGIN")
                .await
                .map_err(|error| {
                    internal(format!(
                        "recall release transaction could not begin: {error}"
                    ))
                })?;
        let released = async {
            let records = self
                .authorized_page(&mut transaction, principal, request)
                .await?;
            if page_fact(&records) != expected.0 {
                return Err(revision_conflict(
                    "the authorized page moved while provider work ran; retry the recall",
                ));
            }
            self.release_knowledge(
                &mut transaction,
                principal,
                request,
                &expected.1,
                plan,
                knowledge_budget,
            )
            .await
        }
        .await;
        match released {
            Ok(knowledge) => {
                let _ = transaction.commit().await;
                Ok(knowledge)
            }
            Err(error) => {
                let _ = transaction.rollback().await;
                Err(error)
            }
        }
    }

    async fn fill_record_vectors(
        &self,
        principal: &Principal,
        space_id: &str,
        identity: &EmbeddingIdentity,
        fills: &[RecordFill],
    ) -> Result<(), SpiError> {
        if fills.is_empty() {
            return Ok(());
        }
        let identity_hash = vector_identity(identity)?;
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let filled = async {
            for fill in fills {
                let body = ready(
                    self.adapter
                        .get_record(
                            &mut transaction,
                            principal,
                            json!({ "space_id": space_id, "record_id": fill.record.record_id }),
                        )
                        .await,
                    "memory.records.get",
                )?;
                let current = match decode_record(body)? {
                    RetainedRecord::LiveRecord(live) => live.revision.get(),
                    RetainedRecord::TombstonedRecord(_) => continue,
                };
                if current != fill.record.revision {
                    continue;
                }
                match vectors::upsert_record_vector(
                    &mut **transaction,
                    &fill.record.record_id,
                    &identity_hash,
                    fill.record.revision,
                    &fill.vector,
                )
                .await
                {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
                }
            }
            Ok(())
        }
        .await;
        finish_transaction!(transaction, filled, |_, error| internal(format!(
            "vector fill transaction could not commit: {error}"
        )))
    }

    async fn recorded_update(
        &self,
        principal: &Principal,
        space_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, SpiError> {
        let key = ReceiptKey {
            space: SpaceId::new(space_id.to_string()),
            requester: CallerId::new(principal_id(principal)),
            operation: "memory.records.update".to_string(),
            idempotency_key: idempotency_key.to_string(),
        };
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let receipt = async {
            let receipt = SqliteMemoryRepository
                .review_receipt(&mut transaction, &key)
                .await
                .map_err(|error| internal(format!("update receipt could not be read: {error}")))?;
            Ok::<_, SpiError>(receipt)
        }
        .await;
        let receipt = finish_transaction!(transaction, receipt, |_, error| internal(format!(
            "update receipt transaction could not commit: {error}"
        )))?;
        let Some(ReceiptRead::Retained(receipt)) = receipt else {
            return Ok(None);
        };
        let ReceiptState::Committed { result, .. } = receipt.state else {
            return Ok(None);
        };
        Ok(result
            .get("record_id")
            .and_then(Value::as_str)
            .map(str::to_string))
    }

    #[cfg(feature = "deliberation")]
    async fn deliberate_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        self.require_bound_carrier(space_id, holder)?;
        let mut lease = self.lease().await?;
        let mut transaction = Self::begin(&mut lease, "BEGIN").await?;
        let snapshot = async {
            let records = match subject_id {
                Some(subject_id) => {
                    let records = ready(
                        self.adapter
                            .recall(
                                &mut transaction,
                                principal,
                                json!({
                                    "space_id": space_id,
                                    "subject_id": subject_id,
                                    "selection": { "mode": "subject_all" },
                                    "budget": { "max_items": max_items },
                                }),
                            )
                            .await,
                        "memory.recall",
                    );
                    decode_records(records?)?
                }
                None => {
                    self.adapter
                        .revalidate_space(&mut transaction, principal, space_id)
                        .await?;
                    let space = SpaceId::new(space_id.to_string());
                    self.adapter
                        .withhold_space_if_unsettled(&mut transaction, &space)
                        .await
                        .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
                    Vec::new()
                }
            };
            let collection = self
                .admitted_collection(&mut transaction, principal, space_id, &[KNOWLEDGE_READ])
                .await?;
            let carrier = match read_entry(&mut transaction, &collection, holder.id.as_str()).await
            {
                SpokeResult::Ok(carrier) => carrier,
                SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
            };
            carrier_holder(holder, carrier.entry_id.as_str())?;
            let carrier_revision = carrier.revision.ok_or_else(|| {
                internal(format!(
                    "carrier {} holds no assigned revision",
                    carrier.entry_id
                ))
            })?;
            let cognition = carrier_records(&carrier);
            let mind_state = match derive_mind_state(&carrier) {
                Ok(view) => Some(mind_state_value(&view, space_id).map_err(|error| {
                    internal(format!(
                        "the mind state of {} cannot be projected: {error}",
                        carrier.entry_id
                    ))
                })?),
                Err(MindError::NoRecords) => None,
                Err(error) => {
                    return Err(internal(format!(
                        "carrier {} cannot be derived: {error}",
                        carrier.entry_id
                    )))
                }
            };
            Ok(DeliberateSnapshot {
                records,
                cognition,
                carrier_revision,
                mind_state,
            })
        }
        .await;
        finish_transaction!(transaction, snapshot, |_, error| internal(format!(
            "deliberation read transaction could not commit: {error}"
        )))
    }

    #[cfg(feature = "deliberation")]
    async fn commit_cognition(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        expected_carrier_revision: u64,
        record: Value,
        cited: &[CitedRecord],
        deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        match self
            .cognition_outcome_with_receipt(
                principal,
                space_id,
                subject_id,
                holder,
                expected_carrier_revision,
                record,
                cited,
                deadline,
                None,
            )
            .await?
        {
            CognitionCommit::Committed { mind_state_version } => Ok(mind_state_version),
            CognitionCommit::Replayed(_) => Err(internal(
                "an unkeyed cognition commit replayed a keyed receipt".to_string(),
            )),
        }
    }

    #[cfg(feature = "deliberation")]
    async fn cognition_outcome_with_receipt(
        &self,
        principal: &Principal,
        space_id: &str,
        subject_id: Option<&str>,
        holder: &CognitionReference,
        expected_carrier_revision: u64,
        record: Value,
        cited: &[CitedRecord],
        deadline: std::time::Instant,
        receipt: Option<&CognitionReceipt>,
    ) -> Result<CognitionCommit, SpiError> {
        lint_cognition_record(&record)?;
        self.require_bound_carrier(space_id, holder)?;
        // The handle's own acquisition window is the caller's deadline, never a ceiling the
        // configured timeout could quietly replace: a lease that does not arrive before it answers
        // the same refusal the pool's timed acquire did.
        let mut lease = self
            .connection
            .acquire_with_timeout(deadline.saturating_duration_since(std::time::Instant::now()))
            .await
            .map_err(|error| match error {
                StoreError::AcquireTimeout | StoreError::InvalidAcquireTimeout => {
                    SpiError::DeadlineExceeded
                }
                other => internal(format!(
                    "cognition settlement connection could not open: {other}"
                )),
            })?;
        #[cfg(test)]
        if let Some(step) = &self.after_acquire {
            step(deadline);
        }
        deadline_still_open(std::time::Instant::now(), deadline)?;
        let mut transaction = Self::begin(&mut lease, "BEGIN IMMEDIATE").await?;
        let cognition =
            async {
                if let Some(receipt) = receipt {
                    match SqliteMemoryRepository
                        .review_receipt(&mut transaction, &receipt.key)
                        .await
                    {
                        Ok(Some(ReceiptRead::Retained(retained))) => {
                            if retained.payload_digest != receipt.payload_digest {
                                return Err(SpiError::Settlement(
                                    Reject::terminal(
                                        SpokeRejectCode::IdempotencyConflict,
                                        "idempotency_key was used for a different deliberation",
                                    )
                                    .into_spoke(),
                                ));
                            }
                            match retained.state {
                                ReceiptState::Committed { result, .. } => {
                                    self.adapter
                                        .require_space_grants(
                                            &mut transaction,
                                            principal,
                                            space_id,
                                            &[RECALL, KNOWLEDGE_READ, KNOWLEDGE_WRITE],
                                        )
                                        .await?;
                                    let space = SpaceId::new(space_id.to_string());
                                    let admission = admission::Admission {
                                        operation: DELIBERATE_OPERATION,
                                        space: &space,
                                        principal: principal_id(principal),
                                        coverage: admission::Coverage::Requirements(Vec::new()),
                                        issuance: None,
                                        subject_gate: None,
                                        placement_gate: None,
                                        freeze_gated: true,
                                    };
                                    admission::gate(
                                        &SqliteMemoryRepository,
                                        &mut transaction,
                                        &admission,
                                    )
                                    .await
                                    .map_err(|reject| {
                                        SpiError::Settlement(reject.into_spoke())
                                    })?;
                                    let outcome: DeliberateOutcome =
                                        serde_json::from_value(result).map_err(|_| {
                                            internal(
                                                "the deliberation receipt outcome does not decode"
                                                    .to_string(),
                                            )
                                        })?;
                                    return Ok(CognitionCommit::Replayed(Box::new(outcome)));
                                }
                                ReceiptState::Pending => {
                                    return Err(SpiError::Settlement(
                                        Reject::retryable(
                                            SpokeRejectCode::InternalError,
                                            "the deliberation under this idempotency key is still in flight",
                                        )
                                        .into_spoke(),
                                    ));
                                }
                                ReceiptState::Failed { error, .. } => {
                                    return Err(SpiError::Settlement(SpokeReject {
                                        code: SpokeRejectCode::try_from_str(&error.code)
                                            .unwrap_or(SpokeRejectCode::InternalError),
                                        message: error.message.clone(),
                                        details: (!error.details.is_empty())
                                            .then(|| error.details.clone()),
                                    }));
                                }
                            }
                        }
                        Ok(Some(ReceiptRead::Evicted { payload_digest, .. })) => {
                            if payload_digest != receipt.payload_digest {
                                return Err(SpiError::Settlement(
                                    Reject::terminal(
                                        SpokeRejectCode::IdempotencyConflict,
                                        "idempotency_key was used for a different deliberation",
                                    )
                                    .into_spoke(),
                                ));
                            }
                            return Err(SpiError::Settlement(
                                Reject::terminal(
                                    SpokeRejectCode::ReceiptExpired,
                                    "the deliberation receipt under this idempotency key was reclaimed",
                                )
                                .into_spoke(),
                            ));
                        }
                        Ok(None) => {}
                        Err(_) => {
                            return Err(internal(
                                "the deliberation receipt could not be read".to_string(),
                            ))
                        }
                    }
                }
                let collection = self
                    .admitted_collection(
                        &mut transaction,
                        principal,
                        space_id,
                        &[KNOWLEDGE_READ, KNOWLEDGE_WRITE],
                    )
                    .await?;
                let space = SpaceId::new(space_id.to_string());
                match subject_id {
                    Some(subject_id) => {
                        self.revalidate_subject(&mut transaction, principal, space_id, subject_id)
                            .await?;
                        self.adapter
                            .withhold_if_unsettled(&mut transaction, &space, subject_id)
                            .await
                            .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
                    }
                    None => {
                        self.adapter
                            .revalidate_space(&mut transaction, principal, space_id)
                            .await?;
                        self.adapter
                            .withhold_space_if_unsettled(&mut transaction, &space)
                            .await
                            .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
                    }
                }
                let admission = admission::Admission {
                    operation: DELIBERATE_OPERATION,
                    space: &space,
                    principal: principal_id(principal),
                    coverage: admission::Coverage::Requirements(Vec::new()),
                    issuance: None,
                    subject_gate: subject_id,
                    placement_gate: None,
                    freeze_gated: true,
                };
                admission::gate(&SqliteMemoryRepository, &mut transaction, &admission)
                    .await
                    .map_err(|reject| SpiError::Settlement(reject.into_spoke()))?;
                self.revalidate_cited(&mut transaction, principal, space_id, cited)
                    .await?;
                let header =
                    match read_carrier_header(&mut **transaction, &collection, holder.id.as_str())
                        .await
                    {
                        SpokeResult::Ok(header) => header,
                        SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
                    };
                carrier_holder(holder, holder.id.as_str())?;
                let current = header.revision;
                if current != expected_carrier_revision {
                    return Err(SpiError::Settlement(
                        Reject::retryable(
                            SpokeRejectCode::RevisionConflict,
                            format!(
                            "carrier {} moved to revision {current}, the verdict was derived from \
                             {expected_carrier_revision}; retry the deliberation",
                            holder.id.as_str()
                        ),
                        )
                        .into_spoke(),
                    ));
                }
                let assigned = match append_cognition(
                    &mut transaction,
                    &collection,
                    holder.id.as_str(),
                    current,
                    &record,
                )
                .await
                {
                    SpokeResult::Ok(assigned) => assigned,
                    SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::InvalidInput => {
                        return Err(SpiError::InvalidInput(format!(
                            "cognition record could not be appended: {}",
                            reject.message
                        )));
                    }
                    SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
                };
                let Some(receipt) = receipt else {
                    return Ok(CognitionCommit::Committed {
                        mind_state_version: assigned,
                    });
                };
                let outcome = DeliberateOutcome::Settled {
                    verdict: receipt.verdict.clone(),
                    record: receipt.record.clone(),
                    mind_state_version: assigned,
                    judgment: receipt.judgment.clone(),
                };
                let result = serde_json::to_value(&outcome).map_err(|error| {
                    internal(format!("the deliberation outcome does not print: {error}"))
                })?;
                let now = crate::spoke::policy::timestamp(Utc::now());
                let committed = ReviewReceiptIr {
                    receipt_id: mint("rct"),
                    space_id: receipt.key.space.as_str().to_owned(),
                    requester: receipt.key.requester.as_str().to_owned(),
                    operation: receipt.key.operation.clone(),
                    idempotency_key: Some(receipt.key.idempotency_key.clone()),
                    payload_digest: receipt.payload_digest.clone(),
                    created_at: now.clone(),
                    state: ReceiptState::Committed {
                        completed_at: now,
                        result,
                    },
                    extensions: Map::new(),
                };
                SqliteMemoryRepository
                    .insert_receipt(&mut transaction, &committed, None)
                    .await
                    .map_err(|error| {
                        internal(format!(
                            "the deliberation receipt could not be recorded: {error}"
                        ))
                    })?;
                Ok(CognitionCommit::Committed {
                    mind_state_version: assigned,
                })
            }
            .await;
        finish_transaction!(transaction, cognition, |_, error| uncertain_commit(
            "cognition settlement",
            error
        ))
    }
}

/// Run canonical Write Lint over a cognition record before it commits.
#[cfg(feature = "deliberation")]
fn lint_cognition_record(record: &Value) -> Result<(), SpiError> {
    let violations = mindcore_base::write_lint::lint_cognition_record(record);
    if violations.is_empty() {
        return Ok(());
    }
    let report = mindcore_base::write_lint::WriteLintReport::from_violations(violations);
    let violations =
        serde_json::to_value(&report.violations).unwrap_or_else(|_| Value::Array(Vec::new()));
    Err(SpiError::Settlement(
        Reject::terminal(SpokeRejectCode::InvalidInput, "write failed lint checks")
            .detail("code", json!(mindcore_base::write_lint::WRITE_LINT_FAILED))
            .detail("violations", violations)
            .into_spoke(),
    ))
}

/// The ready body of one adapter operation, or its refusal.
fn ready(stage: SpokeResult<MemoryStage>, operation: &str) -> Result<Value, SpiError> {
    match stage {
        SpokeResult::Ok(MemoryStage::Ready(body)) => Ok(body),
        SpokeResult::Ok(other) => Err(internal(format!(
            "{operation} returned an unserveable stage: {other:?}"
        ))),
        SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
    }
}

/// The receipt id of one staged journaled intent, or its refusal.
fn journal_pending(stage: SpokeResult<MemoryStage>) -> Result<String, SpiError> {
    match stage {
        SpokeResult::Ok(MemoryStage::JournalPending { receipt_id, .. }) => Ok(receipt_id),
        SpokeResult::Ok(other) => Err(internal(format!(
            "expected a journaled stage, got {other:?}"
        ))),
        SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
    }
}

/// The record ids one staged result names: a review lists them, an update
/// names its single target. A candidate-only result names none.
fn result_record_ids(result: Option<&Value>) -> Vec<&str> {
    let Some(result) = result else {
        return Vec::new();
    };
    match result.get("record_ids").and_then(Value::as_array) {
        Some(ids) => ids.iter().filter_map(Value::as_str).collect(),
        None => result
            .get("record_id")
            .and_then(Value::as_str)
            .into_iter()
            .collect(),
    }
}

fn render<T: serde::Serialize>(request: &T, operation: &str) -> Result<Value, SpiError> {
    serde_json::to_value(request).map_err(|error| {
        internal(format!(
            "{operation} request could not be rendered: {error}"
        ))
    })
}

/// Durable escalation marker key: candidate identity and revision, independent of the caller's
/// idempotency key. Attempt 0 keeps the historical id; later attempts mix in the attempt index so
/// a re-escalation after dismissal lands under a fresh, visible marker.
fn escalation_receipt_id_for_attempt(
    space_id: &str,
    subject_id: &str,
    candidate_id: &str,
    candidate_revision: u64,
    attempt: u32,
) -> Result<String, SpiError> {
    let mut key_material = json!({
        "space_id": space_id,
        "subject_id": subject_id,
        "candidate_id": candidate_id,
        "candidate_revision": candidate_revision,
    });
    if attempt > 0 {
        key_material["attempt"] = json!(attempt);
    }
    let digest = match spoke_operations::jcs_sha256_hex(&key_material) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return Err(SpiError::Settlement(reject)),
    };
    Ok(format!("esc_{digest}"))
}

/// First deterministic escalation receipt id whose attempt slot has not been dismissed: starts at
/// attempt 0 and steps forward past every dismissed id.
async fn current_escalation_slot(
    transaction: &mut Tx<'_>,
    space_id: &str,
    subject_id: &str,
    candidate_id: &str,
    candidate_revision: u64,
) -> Result<String, SpiError> {
    let dismissed = dismissed_escalation_ids(transaction, space_id).await?;
    let mut attempt = 0u32;
    loop {
        let receipt_id = escalation_receipt_id_for_attempt(
            space_id,
            subject_id,
            candidate_id,
            candidate_revision,
            attempt,
        )?;
        if !dismissed.contains(&receipt_id) {
            return Ok(receipt_id);
        }
        attempt = attempt.checked_add(1).ok_or_else(|| {
            internal("escalation receipt attempt slots are exhausted".to_string())
        })?;
    }
}

/// Cosine similarity in `[-1.0, 1.0]`, returning `None` on mismatched lengths,
/// zero norms, or non-finite values.
fn cosine_sim(left: &[f32], right: &[f32]) -> Option<f64> {
    if left.len() != right.len() || left.is_empty() {
        return None;
    }
    let mut dot = 0.0f64;
    let mut left_norm = 0.0f64;
    let mut right_norm = 0.0f64;
    for (l, r) in left.iter().zip(right.iter()) {
        let l = f64::from(*l);
        let r = f64::from(*r);
        if !l.is_finite() || !r.is_finite() {
            return None;
        }
        dot += l * r;
        left_norm += l * l;
        right_norm += r * r;
    }
    let denom = left_norm.sqrt() * right_norm.sqrt();
    if denom == 0.0 || !denom.is_finite() {
        return None;
    }
    let sim = (dot / denom).clamp(-1.0, 1.0);
    sim.is_finite().then_some(sim)
}

fn candidate_matches_context(candidate: &MemoryCandidate, context: Option<&str>) -> bool {
    let Some(expected) = context else {
        return true;
    };
    match candidate {
        MemoryCandidate::PendingCandidate(pending) => match &pending.capture_scope {
            PlacementScope::Context(ctx) => ctx.as_str() == expected,
            PlacementScope::Shared => false,
        },
        MemoryCandidate::ConsumedCandidate(_) => false,
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AbsorbPendingCursor {
    v: u8,
    op: String,
    space_id: String,
    subject_id: String,
    context: Option<String>,
    created_at: String,
    candidate_id: String,
}

fn encode_absorb_pending_cursor(
    space_id: &str,
    subject_id: &str,
    context: Option<&str>,
    created_at: &str,
    candidate_id: &str,
) -> String {
    serde_json::to_string(&json!({
        "v": 1,
        "op": "absorb_pending",
        "space_id": space_id,
        "subject_id": subject_id,
        "context": context,
        "created_at": created_at,
        "candidate_id": candidate_id,
    }))
    .expect("an absorb_pending cursor always serializes")
}

fn decode_absorb_pending_cursor(
    raw: &str,
    space_id: &str,
    subject_id: &str,
    context: Option<&str>,
) -> Result<(String, String), SpiError> {
    let invalid = |message: &str| {
        SpiError::Settlement(Reject::terminal(SpokeRejectCode::CursorInvalid, message).into_spoke())
    };
    let decoded: AbsorbPendingCursor = serde_json::from_str(raw)
        .map_err(|_| invalid("absorb_pending cursor is not a valid cursor"))?;
    if decoded.v != 1
        || decoded.op != "absorb_pending"
        || decoded.space_id != space_id
        || decoded.subject_id != subject_id
        || decoded.context.as_deref() != context
        || decoded.created_at.is_empty()
        || decoded.candidate_id.is_empty()
    {
        return Err(invalid(
            "absorb_pending cursor does not belong to this request",
        ));
    }
    Ok((decoded.created_at, decoded.candidate_id))
}

/// The candidate's own placement, read back as the recall selection it admits.
fn selection(scope: &PlacementScope) -> Value {
    match scope {
        PlacementScope::Shared => json!({ "mode": "shared_only" }),
        PlacementScope::Context(context_id) => json!({
            "mode": "selected_contexts",
            "context_ids": [context_id],
            "include_shared": true,
        }),
    }
}

fn candidate_ids(body: &Value) -> Result<Vec<String>, SpiError> {
    let ids = body
        .pointer("/result/candidate_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| internal("memory.capture carries no candidate_ids".to_string()))?;
    ids.iter()
        .map(|id| {
            id.as_str()
                .map(str::to_string)
                .ok_or_else(|| internal("a captured candidate id is not a string".to_string()))
        })
        .collect()
}

/// The durable absorb decision a replayed capture receipt holds, when its
/// own absorb run recorded one: the candidates that run left pending, in
/// receipt order.
///
/// Read on the capture's admitted transaction, keyed by the receipt id the
/// body carries. A row under that receipt id that is not this marker, names
/// another space than the admitted capture, or names anything but a nonempty
/// receipt-ordered part of what the receipt holds, is storage corruption:
/// never permission to project the candidate's current state.
async fn absorb_decision(
    transaction: &mut Tx<'_>,
    space_id: &str,
    subject_id: &str,
    body: &Value,
    capture_candidates: &[String],
) -> Result<Option<Vec<Value>>, SpiError> {
    let receipt_id = body
        .get("receipt_id")
        .and_then(Value::as_str)
        .ok_or_else(|| internal("a replayed capture carries no receipt_id".to_string()))?;
    let space = SpaceId::new(space_id.to_string());
    let Some(marker) = SqliteMemoryRepository
        .journal_by_receipt(transaction, receipt_id)
        .await
        .map_err(|error| {
            internal(format!(
                "absorb decision {receipt_id} could not be read: {error}"
            ))
        })?
    else {
        return Ok(None);
    };
    let requester = body.get("requester_principal_id").and_then(Value::as_str);
    let key = body.get("idempotency_key").and_then(Value::as_str);
    let (pending, escalations) = match marker.result {
        Some(Value::Object(mut result)) => {
            let valid_shape = match result.len() {
                1 => result.contains_key("pending_candidate_ids"),
                2 => {
                    result.contains_key("pending_candidate_ids")
                        && result.contains_key("escalations")
                }
                _ => false,
            };
            if !valid_shape {
                (None, None)
            } else {
                let pending =
                    result
                        .remove("pending_candidate_ids")
                        .and_then(|value| match value {
                            Value::Array(ids) if ids.iter().all(Value::is_string) => Some(ids),
                            _ => None,
                        });
                let escalations = result.remove("escalations");
                (pending, escalations)
            }
        }
        _ => (None, None),
    };
    if marker.operation != ABSORB_DECISION_OP
        || marker.state != "applied"
        || !marker.targets.is_empty()
        || marker.space_id.as_str() != space.as_str()
        || marker.subject_id.as_str() != subject_id
        || Some(marker.requester.as_str()) != requester
        || marker.idempotency_key.as_deref() != key
    {
        return Err(internal(format!(
            "capture receipt {receipt_id} holds a malformed absorb decision"
        )));
    }
    let Some(pending) = pending else {
        return Err(internal(format!(
            "capture receipt {receipt_id} holds a malformed absorb decision"
        )));
    };
    let mut held = capture_candidates.iter();
    if pending.is_empty()
        || !pending
            .iter()
            .all(|id| held.any(|candidate| Some(candidate.as_str()) == id.as_str()))
    {
        return Err(internal(format!(
            "absorb decision {receipt_id} is not a nonempty receipt-ordered part of the capture receipt"
        )));
    }
    if let Some(raw_escalations) = escalations {
        let pending_set: HashSet<&str> = pending.iter().filter_map(Value::as_str).collect();
        let Some(items) = raw_escalations.as_array() else {
            return Err(internal(format!(
                "capture receipt {receipt_id} holds a malformed absorb escalation list"
            )));
        };
        for item in items {
            let Some(obj) = item.as_object() else {
                return Err(internal(format!(
                    "capture receipt {receipt_id} holds a non-object absorb escalation"
                )));
            };
            if !obj.keys().all(|k| {
                matches!(
                    k.as_str(),
                    "candidate_id" | "rationale" | "cited_record_ids" | "candidate_revision"
                )
            }) {
                return Err(internal(format!(
                    "capture receipt {receipt_id} holds an absorb escalation with unknown fields"
                )));
            }
            let escalation: AbsorbEscalation =
                serde_json::from_value(item.clone()).map_err(|_| {
                    internal(format!(
                        "capture receipt {receipt_id} holds an invalid absorb escalation"
                    ))
                })?;
            if !pending_set.contains(escalation.candidate_id.as_str())
                || escalation.rationale.trim().is_empty()
            {
                return Err(internal(format!(
                    "capture receipt {receipt_id} holds an absorb escalation outside pending_candidate_ids or with empty rationale"
                )));
            }
        }
    }
    Ok(Some(pending))
}

/// Whether one candidate the caller's own capture receipt holds is still
/// pending or was consumed.
///
/// The id comes from that receipt, so this read stays inside the capture's own
/// authority: it reports one lifecycle bit and never the candidate's content,
/// review or consumption, which keep their own grants.
async fn replayed_lifecycle(
    transaction: &mut Tx<'_>,
    space_id: &str,
    candidate_id: &str,
) -> Result<CandidateLifecycle, SpiError> {
    let space = SpaceId::new(space_id.to_string());
    let candidate = SqliteMemoryRepository
        .candidate(transaction, &space, candidate_id)
        .await
        .map_err(|error| {
            internal(format!(
                "candidate {candidate_id} could not be read: {error}"
            ))
        })?
        .ok_or_else(|| {
            internal(format!(
                "the capture receipt names absent candidate {candidate_id}"
            ))
        })?;
    Ok(match candidate.state {
        CandidateState::Pending { .. } => CandidateLifecycle::Pending,
        CandidateState::Consumed { .. } => CandidateLifecycle::Consumed,
    })
}

fn decode_records(body: Value) -> Result<Vec<RetainedRecord>, SpiError> {
    let Value::Object(mut body) = body else {
        return Err(internal(
            "memory.recall ready stage is not a response object".to_string(),
        ));
    };
    let records = body
        .remove("records")
        .ok_or_else(|| internal("memory.recall ready stage carries no records".to_string()))?;
    serde_json::from_value(records)
        .map_err(|error| internal(format!("memory.recall records do not decode: {error}")))
}

fn decode_record(body: Value) -> Result<RetainedRecord, SpiError> {
    let record = body
        .get("record")
        .cloned()
        .ok_or_else(|| internal("memory.records.get carries no record".to_string()))?;
    serde_json::from_value(record).map_err(|error| {
        internal(format!(
            "memory.records.get record does not decode: {error}"
        ))
    })
}

fn not_authorized(message: String) -> SpiError {
    SpiError::Settlement(Reject::not_authorized(message).into_spoke())
}

/// The release's refusal for a snapshot that moved while providers ran: retryable, and identical
/// whether the page, a Knowledge row or a covering grant moved.
fn revision_conflict(message: &str) -> SpiError {
    SpiError::Settlement(Reject::retryable(SpokeRejectCode::RevisionConflict, message).into_spoke())
}

/// The storage partition of one serving embedder.
fn vector_identity(identity: &EmbeddingIdentity) -> Result<String, SpiError> {
    match vectors::identity_hash(
        &identity.provider_id,
        &identity.model_id,
        &identity.model_version,
        identity.dim,
    ) {
        SpokeResult::Ok(hash) => Ok(hash),
        SpokeResult::Reject(reject) => Err(SpiError::Settlement(reject)),
    }
}

/// The holder must be this carrier entry in the Mindcore realm: the carrier
/// record invariant accepts nothing else. The carrier row is addressed by its
/// own id, so the id check identifies the holder's row.
#[cfg(feature = "deliberation")]
fn carrier_holder(holder: &CognitionReference, entry_id: &str) -> Result<(), SpiError> {
    if holder.kind == CognitionReferenceKind::KnowledgeEntry
        && holder.namespace.as_str() == CARRIER_NAMESPACE
        && holder.id.as_str() == entry_id
    {
        return Ok(());
    }
    Err(SpiError::InvalidInput(format!(
        "holder {}:{}:{} is not the carrier knowledge_entry:{CARRIER_NAMESPACE}:{}",
        holder.kind,
        holder.namespace.as_str(),
        holder.id.as_str(),
        entry_id
    )))
}

fn internal(message: String) -> SpiError {
    let mut details = Map::new();
    details.insert("retry_class".to_string(), Value::String("retryable".into()));
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::InternalError,
        message,
        details: Some(details),
    })
}

/// A failure after the staging commit: the journal intent is durable and its
/// publication or settlement is unconfirmed, so the outcome is unknown. The
/// cause is preserved and the receipts name the recovery path.
/// Whether a settlement refusal is the seam's fixed join failure.
fn joins_are_unfinished(reject: &spoke_operations::SpokeReject) -> bool {
    reject.message == "the host blocking service failed to finish a job"
        && reject
            .details
            .as_ref()
            .and_then(|details| details.get("kind"))
            .and_then(Value::as_str)
            == Some("blocking_join_failed")
}

fn unresolved(receipts: &[&str], stage: &str, cause: String) -> SpiError {
    SpiError::Settlement(
        Reject::uncertain(format!(
            "{stage} failed after receipts {} were staged: {cause}",
            receipts.join(", ")
        ))
        .into_spoke(),
    )
}

/// A write transaction whose commit failed left its outcome unknown: the row
/// may or may not be durable, so the caller must resolve it instead of retrying
/// on the assumption that nothing happened.
fn uncertain_commit(operation: &str, error: sqlx::Error) -> SpiError {
    SpiError::Settlement(
        Reject::uncertain(format!("{operation} committed an unknown outcome: {error}"))
            .into_spoke(),
    )
}

/// An acquire can complete with the deadline already past: the handle hands out
/// the connection that was idle when the wait began. The begin that follows is
/// where the write starts, so the expiry is rechecked here rather than trusted
/// to the acquisition window. Pure in `now` so the refusal is testable without
/// a connection.
#[cfg(feature = "deliberation")]
fn deadline_still_open(
    now: std::time::Instant,
    deadline: std::time::Instant,
) -> Result<(), SpiError> {
    if now >= deadline {
        return Err(SpiError::DeadlineExceeded);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh settlement ids come from the staged result, never from a
    /// publication path: a review lists its records, an update names one.
    #[test]
    fn a_settlement_result_names_the_records_to_warm() {
        assert_eq!(
            result_record_ids(Some(&json!({
                "outcome": "promoted",
                "record_ids": ["rec_a", "rec_b"],
            }))),
            ["rec_a", "rec_b"]
        );
        assert_eq!(
            result_record_ids(Some(&json!({ "record_id": "rec_a", "revision": 4 }))),
            ["rec_a"]
        );
        assert!(result_record_ids(Some(&json!({ "outcome": "dismissed" }))).is_empty());
        assert!(result_record_ids(None).is_empty());
    }

    #[cfg(feature = "deliberation")]
    #[test]
    fn an_acquired_connection_is_refused_once_its_deadline_elapsed() {
        let start = std::time::Instant::now();
        let deadline = start + std::time::Duration::from_secs(1);
        assert!(
            deadline_still_open(start, deadline).is_ok(),
            "time left lets the begin start"
        );
        let SpiError::DeadlineExceeded = deadline_still_open(deadline, deadline)
            .expect_err("the deadline instant itself is closed")
        else {
            panic!("an elapsed deadline refuses with a deadline refusal");
        };
        let SpiError::DeadlineExceeded =
            deadline_still_open(deadline + std::time::Duration::from_secs(1), deadline)
                .expect_err("a passed deadline refuses")
        else {
            panic!("a passed deadline refuses with a deadline refusal");
        };
    }

    #[test]
    fn a_failed_write_commit_is_uncertain_never_retryable() {
        let error = uncertain_commit("cognition settlement", sqlx::Error::Protocol("boom".into()));
        let SpiError::Settlement(reject) = error else {
            panic!("a failed commit is a settlement refusal");
        };
        assert_eq!(reject.code, SpokeRejectCode::OutcomeUncertain);
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("retry_class"))
                .and_then(Value::as_str),
            Some("uncertain")
        );
    }

    #[test]
    fn an_unresolved_staging_keeps_its_receipts_and_cause() {
        let error = unresolved(
            &["rct_update", "rct_dismiss"],
            "publication",
            "invalid input: the medium is read-only".to_string(),
        );
        let SpiError::Settlement(reject) = error else {
            panic!("an unresolved staging is a settlement refusal");
        };
        assert_eq!(reject.code, SpokeRejectCode::OutcomeUncertain);
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("retry_class"))
                .and_then(Value::as_str),
            Some("uncertain")
        );
        assert!(reject.message.contains("rct_update, rct_dismiss"));
        assert!(reject.message.contains("the medium is read-only"));
    }

    /// A lease can arrive with the caller's deadline already past: the settle acquired it and only
    /// the re-check refuses. The seam receives the caller's own absolute deadline and records the
    /// instant the lease was in hand, so the case proves the handover happened with time left —
    /// merely outliving the deadline is refused at acquisition, which is why the settle would pass
    /// with the re-check deleted.
    #[cfg(feature = "deliberation")]
    #[tokio::test]
    async fn a_lease_in_hand_after_the_deadline_is_refused() {
        let dir = tempfile::TempDir::new().expect("temporary directory");
        let connection = mindcore_sqlite::MindStore::open(&dir.path().join("workflows.db"))
            .await
            .expect("open store")
            .connection();
        // The window starts once the store is open: its migration must not eat the deadline.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(100);
        let handover: Arc<std::sync::Mutex<Option<std::time::Instant>>> =
            Arc::new(std::sync::Mutex::new(None));
        let binding = MemoryWorkflowBinding::new(connection, false).with_after_acquire({
            let handover = Arc::clone(&handover);
            move |seam_deadline| {
                assert_eq!(
                    seam_deadline, deadline,
                    "the seam and the re-check share the caller's absolute deadline"
                );
                *handover.lock().expect("handover") = Some(std::time::Instant::now());
                while std::time::Instant::now() < seam_deadline {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            }
        });
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": "prn_1",
            "extensions": {},
        }))
        .expect("principal");
        let holder: CognitionReference = serde_json::from_value(json!({
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ent_carrier",
        }))
        .expect("holder");

        let error = binding
            .commit_cognition(
                &principal,
                "spc_1",
                None,
                &holder,
                1,
                json!({ "record_id": "rec_1" }),
                &[],
                deadline,
            )
            .await
            .expect_err("a lease in hand after the deadline refuses the settle");
        let handover = handover
            .lock()
            .expect("handover")
            .expect("the settle acquired its lease before the re-check");
        assert!(
            handover < deadline,
            "the lease arrived with time left: handover {handover:?} vs deadline {deadline:?}"
        );
        assert!(matches!(error, SpiError::DeadlineExceeded), "got {error:?}");
        binding
            .connection
            .acquire()
            .await
            .expect("a refused settle hands the connection back");
    }
}
