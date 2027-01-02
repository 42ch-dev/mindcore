//! The `mindcore-perspective-v2` session driver: the next role call a host answers, the answer it
//! checkpoints, and the settlement that follows.
//!
//! The journal is the only recovery authority. Every call the driver asks for is derived from the
//! journal rows plus the manifest's pinned sources, so a reopened handle continues exactly where
//! the last call stopped: a checkpointed reply is revalidated and never asked again, an answered
//! call id replays its reply, and a reply that differs from the committed one is an idempotency
//! conflict. The driver makes no role call itself; it renders a [`RoleRequest`] and returns it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_sqlite::ingest::{
    self as journal, access_checkpoints, batch_checkpoints, checkpoints, record_proposal,
    set_chunk_state, AccessCheckpoint, BatchCheckpoint, ChunkCheckpoint, IngestChunk, ProposalRow,
    RunKey, STATE_COMMITTED, STATE_FAILED, STATE_PENDING, STATE_REJECTED,
};
use mindcore_sqlite::TenantDb;
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};

use crate::ingest::perspective::{
    access_payload, access_schema, access_window, checkpoint_validated_access, claim_review_schema,
    claim_schema, documents_payload, documents_review_payload, settle_claims,
    validate_access_output, validate_claim_output, validate_claim_review, AccessDecision,
    AccessQuote, AccessRecord, AdmittedItem, DocumentLeg, Perspective, PinnedDocument,
    ReviewedFactClaim, ValidatedFactClaim, ACCESS_PROMPT, CLAIM_REVIEW_PROMPT, DOCUMENTS_PROMPT,
};
use crate::ingest::production::{ProductionPin, ProductionRun, ProductionSources, StartProduction};
use crate::ingest::{internal, invalid, validate_run_id, DocumentImportResult};
use crate::mind::Mind;

/// What one production start asks for: a caller-chosen run id, the committed import it reads and
/// the batch's optional descriptive note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionStart {
    pub run_id: String,
    pub import: DocumentImportResult,
    pub source_note: Option<String>,
}

/// One source an ordered pins start names: an already admitted document of this Mind, the version
/// the run reads and the full BLAKE3 digest of that version's bytes. A pin conveys no authority;
/// the start resolves it through the caller's own admission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePin {
    pub entry_id: String,
    pub version: u64,
    pub digest: String,
}

/// What one ordered pins start asks for: a caller-chosen run id, the ordered already-admitted
/// sources and the batch's optional descriptive note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionPinsStart {
    pub run_id: String,
    pub sources: Vec<SourcePin>,
    pub source_note: Option<String>,
}

/// What one start over a generated import's public identity asks for: a caller-chosen run id, the
/// document gate identity its import result answered, the ordered committed documents and the
/// batch's optional descriptive note. The identity is resolved through the real receipt; no
/// receipt travels here.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProductionImportStart {
    pub run_id: String,
    pub request_id: String,
    pub request_digest: String,
    pub sources: Vec<SourcePin>,
    pub source_note: Option<String>,
}

/// The internal pins one public ordered selection resolves to.
fn ordered_pins(sources: &[SourcePin]) -> Vec<ProductionPin<'_>> {
    sources
        .iter()
        .map(|source| ProductionPin {
            document_id: source.entry_id.as_str(),
            version: source.version,
            digest: source.digest.as_str(),
        })
        .collect()
}

/// One role the host answers for a production run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IngestRole {
    Access,
    Extractor,
    Reviewer,
    Synthesis,
}

impl IngestRole {
    /// The role's name in a role request.
    pub fn as_str(self) -> &'static str {
        match self {
            IngestRole::Access => "access",
            IngestRole::Extractor => "extractor",
            IngestRole::Reviewer => "reviewer",
            IngestRole::Synthesis => "synthesis",
        }
    }
}

/// One role call the host must answer: the stable call identity, the document a document leg
/// belongs to (`None` only for a judgment batch), the system prompt, the closed output schema and
/// the bounded payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleRequest {
    pub call_id: String,
    pub document_id: Option<String>,
    pub role: IngestRole,
    pub system_prompt: String,
    pub output_schema: Value,
    pub payload: String,
}

/// One host answer to a [`RoleRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RoleReply {
    Output(Value),
    Failed(String),
}

/// The next thing a run needs: one role call, or its finished status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestStep {
    Needs(RoleRequest),
    Finished(IngestStatusView),
}

/// One document's progress as the caller reads it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocumentProgress {
    pub document_id: String,
    pub version: u64,
    pub path: Option<String>,
    pub state: DocumentProgressState,
}

/// The five document outcomes the contract names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DocumentProgressState {
    Settled,
    Pending,
    Uncertain,
    NothingToInfer,
    Failed,
}

/// One run's progress and counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestStatusView {
    pub run_id: String,
    pub state: String,
    pub documents: Vec<DocumentProgress>,
    pub total_documents: u32,
    pub settled_documents: u32,
}

/// One run as the caller-scoped listing answers it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IngestRunSummary {
    pub run_id: String,
    pub state: String,
    pub methodology: String,
    pub profile_digest: Option<String>,
    pub total_documents: u32,
    pub settled_documents: u32,
}

/// The artifacts one run contributed: settled record ids and the carrier positions of the judgment
/// records it appended or revised.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunContributions {
    pub run_id: String,
    pub memory_record_ids: Vec<String>,
    pub knowledge_entry_ids: Vec<String>,
    pub cognition_append_seqs: Vec<u64>,
    pub revised_cognition_append_seqs: Vec<u64>,
}

/// One document of the run: its pinned version, its chunks in ordinal order and its display path.
pub(super) struct DocumentPlan {
    pub(super) document_id: String,
    pub(super) version: u64,
    pub(super) digest: String,
    pub(super) bytes: Arc<String>,
    pub(super) path: Option<String>,
    pub(super) chunks: Vec<IngestChunk>,
}

/// One pinned document version the run reads.
pub(super) struct PinnedBytes {
    pub(super) document_id: String,
    pub(super) version: u64,
    pub(super) digest: String,
    pub(super) bytes: Arc<String>,
}

/// One live driver session over a journaled production run.
pub(super) struct Session<'a> {
    pub(super) mind: &'a Mind,
    pub(super) authority: Arc<TenantDb>,
    pub(super) requester: String,
    pub(super) space_id: String,
    pub(super) run: ProductionRun,
    pub(super) perspective: Perspective,
    pub(super) documents: Vec<DocumentPlan>,
    pub(super) access: BTreeMap<String, AccessCheckpoint>,
    pub(super) checkpoints: BTreeMap<String, ChunkCheckpoint>,
    pub(super) proposals: Vec<ProposalRow>,
    pub(super) batches: BTreeMap<u32, BatchCheckpoint>,
    pub(super) pins: Vec<PinnedBytes>,
    /// Validated receipt dates of documents outside this run, cached by document and version.
    pub(super) prior_dates: BTreeMap<(String, u64), Option<AccessQuote>>,
    /// Pinned document versions outside this run, read through the caller's own admission.
    pub(super) extra_pins:
        BTreeMap<(String, u64), crate::ingest::production_judgment::PinnedDocumentOwned>,
    pub(super) cited: Option<Vec<AdmittedItem>>,
}

/// The refusal a plan lookup that found nothing answers.
fn missing(what: &str) -> SpokeReject {
    SpokeReject {
        code: SpokeRejectCode::InvalidInput,
        message: format!("the answer names no {what} of this run"),
        details: None,
    }
}

impl Mind {
    /// Start one production run over a committed import and answer its current status.
    ///
    /// The caller's live grants, saved profile, freeze state, bound settlement policy and every
    /// pin are checked by the start itself; a replay of the same run id answers the journaled run.
    pub async fn start_production(
        &self,
        request: &ProductionStart,
    ) -> SpokeResult<IngestStatusView> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let started = self
            .start_production_run(&StartProduction {
                run_id: &request.run_id,
                sources: ProductionSources::Import(&request.import),
                source_note: request.source_note.as_deref(),
                settlement_policy: None,
            })
            .await;
        self.started_status(started).await
    }

    /// Start one production run over the caller's ordered, already-admitted sources.
    ///
    /// This is the companion start for a selection this Mind already holds, wholly or in part: each
    /// pin must resolve through the caller's own admission to the version and full digest it names,
    /// so a present document is never imported again. Both starts journal the same canonical
    /// manifest for the same ordered input, so a replay of either answers the journaled run.
    pub async fn start_production_pins(
        &self,
        request: &ProductionPinsStart,
    ) -> SpokeResult<IngestStatusView> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let pins = ordered_pins(&request.sources);
        let started = self
            .start_production_run(&StartProduction {
                run_id: &request.run_id,
                sources: ProductionSources::Pins(&pins),
                source_note: request.source_note.as_deref(),
                settlement_policy: None,
            })
            .await;
        self.started_status(started).await
    }

    /// Start one production run from the public identity a generated import answered.
    ///
    /// The request names the gate identity and the ordered documents its result committed; the
    /// real receipt is resolved through this caller's own admission and must name exactly those
    /// documents, in that order, at those versions. A changed digest, another caller's or Mind's
    /// request id, or a reordered, substituted or missing document refuses before the journal, and
    /// the same ordered input journals the same canonical manifest as the full result start.
    pub async fn start_production_import(
        &self,
        request: &ProductionImportStart,
    ) -> SpokeResult<IngestStatusView> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let pins = ordered_pins(&request.sources);
        let started = self
            .start_production_run(&StartProduction {
                run_id: &request.run_id,
                sources: ProductionSources::ImportIdentity {
                    request_id: &request.request_id,
                    request_digest: &request.request_digest,
                    pins: &pins,
                },
                source_note: request.source_note.as_deref(),
                settlement_policy: None,
            })
            .await;
        self.started_status(started).await
    }

    /// The status both public starts answer for one just-started or replayed run.
    async fn started_status(
        &self,
        started: SpokeResult<ProductionRun>,
    ) -> SpokeResult<IngestStatusView> {
        let started = match started {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let session = match Session::from_run(self, started).await {
            Ok(session) => session,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        finish(session.status())
    }

    /// The next role call this run needs, or its finished status.
    ///
    /// When a [`mindcore_spi::Judge`] is attached, high-certainty `Access::None`
    /// classifications and non-revising document claim reviews (`accept`/`reject`)
    /// are resolved and checkpointed automatically before returning the next step.
    /// Judge errors propagate unchanged (never coerced to `none` or `reject`).
    pub async fn ingest_step(&self, run_id: &str) -> SpokeResult<IngestStep> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        let mut session = match Session::resume(self, run_id).await {
            Ok(session) => session,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        let Some(judge) = self.judge() else {
            return finish(session.next().await);
        };
        // P1 ACL-first (Judge path only): enforce space freeze, live knowledge_read/write grants,
        // and active-only subject status before any Judge call without altering legacy `judge: None`.
        if let Err(reject) = session.require_judge_writable().await {
            return SpokeResult::Reject(reject);
        }
        loop {
            let step = match session.next().await {
                Ok(step) => step,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            let IngestStep::Needs(ref request) = step else {
                return SpokeResult::Ok(step);
            };
            let auto_result: Option<(Value, Vec<mindcore_spi::JudgeProvenance>)> = match request
                .role
            {
                IngestRole::Access => {
                    match try_judge_ingest_access(judge.as_ref(), &request.payload).await {
                        Ok(Some((value, prov))) => Some((value, vec![prov])),
                        Ok(None) => None,
                        Err(error) => return SpokeResult::Reject(crate::workflow_reject(error)),
                    }
                }
                IngestRole::Reviewer => {
                    let include_kind_field = request.document_id.is_some();
                    match crate::ingest::try_judge_ingest_review(
                        judge.as_ref(),
                        &request.payload,
                        include_kind_field,
                    )
                    .await
                    {
                        Ok(res) => res,
                        Err(error) => return SpokeResult::Reject(crate::workflow_reject(error)),
                    }
                }
                _ => None,
            };
            let Some((value, provenances)) = auto_result else {
                return SpokeResult::Ok(step);
            };
            // Atomic TOCTOU-safe checkpoint: re-verifies space freeze + live space-wide grants +
            // subject fence and writes OD-005 provenance inside the same `BEGIN IMMEDIATE`
            // transaction so checkpoint and provenance commit or roll back together.
            if let Err(reject) = session
                .checkpoint_atomic_for_judge(request, &value, &provenances)
                .await
            {
                return SpokeResult::Reject(reject);
            }
        }
    }

    /// Validate and checkpoint one role answer, then answer the next step.
    ///
    /// The answer must name the call the run is waiting for. The same call id with the same reply
    /// replays; another reply is `IDEMPOTENCY_CONFLICT`; a failed reply writes no checkpoint and is
    /// asked again by the next step.
    pub async fn ingest_answer(
        &self,
        run_id: &str,
        call_id: &str,
        reply: &RoleReply,
    ) -> SpokeResult<IngestStep> {
        if let SpokeResult::Reject(reject) = self.ensure_writable() {
            return SpokeResult::Reject(reject);
        }
        onward(self.answer(run_id, call_id, reply).await)
    }

    /// One production run's current progress, documents and counts.
    pub async fn ingest_status_view(&self, run_id: &str) -> SpokeResult<IngestStatusView> {
        let session = match Session::resume(self, run_id).await {
            Ok(session) => session,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        finish(session.status())
    }

    /// This caller's runs on this Mind, newest first with the unfinished production run leading.
    pub async fn list_ingest_runs(&self) -> SpokeResult<Vec<IngestRunSummary>> {
        let runs = match self.production_runs().await {
            SpokeResult::Ok(runs) => runs,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(
            runs.into_iter()
                .map(|run| IngestRunSummary {
                    run_id: run.run_id,
                    state: run.state,
                    methodology: run.methodology,
                    profile_digest: run.profile_digest,
                    total_documents: run.total_documents,
                    settled_documents: run.settled_documents,
                })
                .collect(),
        )
    }

    /// One run's settled artifacts and the carrier positions of the judgments it wrote.
    pub async fn run_contributions(&self, run_id: &str) -> SpokeResult<RunContributions> {
        let mut session = match Session::resume(self, run_id).await {
            Ok(session) => session,
            Err(reject) => return SpokeResult::Reject(reject),
        };
        finish(session.contributions().await)
    }

    /// The answer path, in `Result` form so one failure short-circuits cleanly.
    async fn answer(
        &self,
        run_id: &str,
        call_id: &str,
        reply: &RoleReply,
    ) -> Result<IngestStep, SpokeReject> {
        let mut session = Session::resume(self, run_id).await?;
        // A frozen Mind writes nothing, not even the replay of an answer already journaled.
        session.require_writable().await?;
        if let Some(step) = session.replay(call_id, reply).await? {
            return Ok(step);
        }
        let expected = match session.next().await? {
            IngestStep::Needs(request) => request,
            IngestStep::Finished(_) => {
                return Err(invalid_reject(format!(
                    "run {run_id} has no call left to answer"
                )))
            }
        };
        if expected.call_id != call_id {
            return Err(invalid_reject(format!(
                "the answer names {call_id}, but the run is waiting for {}",
                expected.call_id
            )));
        }
        match reply {
            RoleReply::Failed(detail) => session.failed(&expected, detail).await?,
            RoleReply::Output(value) => session.checkpoint(&expected, value).await?,
        }
        session.next().await
    }
}

/// Adapt one internal result to the crate's envelope.
fn finish<T>(result: Result<T, SpokeReject>) -> SpokeResult<T> {
    match result {
        Ok(value) => SpokeResult::Ok(value),
        Err(reject) => SpokeResult::Reject(reject),
    }
}

fn onward(result: Result<IngestStep, SpokeReject>) -> SpokeResult<IngestStep> {
    finish(result)
}

/// One refusal in `Result` form, for the internal paths.
pub(super) fn invalid_reject(message: impl Into<String>) -> SpokeReject {
    match invalid::<()>(message) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => unreachable!("invalid always refuses"),
    }
}

/// Whether a settlement refusal refuses the call itself instead of failing one claim: a revoked
/// grant or a frozen space answers every write of the run the same way, and a refusal marked
/// retryable failed before it wrote anything, so neither may become a permanent document failure.
fn settlement_refusal(reject: &SpokeReject) -> bool {
    if matches!(
        reject.code,
        SpokeRejectCode::NotAuthorized | SpokeRejectCode::SpaceFrozen
    ) {
        return true;
    }
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("retry_class"))
        .and_then(Value::as_str)
        == Some("retryable")
}

/// One internal refusal in `Result` form.
pub(super) fn internal_reject(message: impl Into<String>) -> SpokeReject {
    match internal::<()>(message) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => unreachable!("internal always refuses"),
    }
}

/// Adapt a crate result to `Result`, so the driver's failures short-circuit with `?`.
pub(super) fn lift<T>(result: SpokeResult<T>) -> Result<T, SpokeReject> {
    match result {
        SpokeResult::Ok(value) => Ok(value),
        SpokeResult::Reject(reject) => Err(reject),
    }
}

impl<'a> Session<'a> {
    /// Load one run through the production recovery path and its journal rows.
    async fn resume(mind: &'a Mind, run_id: &str) -> Result<Self, SpokeReject> {
        lift(validate_run_id(run_id))?;
        let run = lift(mind.recover_production(run_id).await)?;
        Self::from_run(mind, run).await
    }

    /// Build the session over an already recovered run: its journal rows, pinned sources and
    /// document plan.
    async fn from_run(mind: &'a Mind, run: ProductionRun) -> Result<Self, SpokeReject> {
        if run.manifest.methodology_version != journal::PERSPECTIVE_METHODOLOGY_VERSION {
            return Err(invalid_reject(format!(
                "run {} journals another methodology",
                run.run_id
            )));
        }
        // The session runs only for a caller whose live grants still admit this Mind: the
        // carrier read is the same authorized read every step needs, so it is the probe.
        lift(mind.knowledge_get(mind.carrier_entry_id(), None).await)?;
        let (_, authority, requester, scope) = lift(mind.ingest_authority().await)?;
        let space_id = scope.scope_id.as_str().to_owned();
        if run.profile.subject_id.is_empty() {
            return Err(invalid_reject(format!(
                "run {} pins no primary subject",
                run.run_id
            )));
        }
        let key = RunKey {
            space_id: &space_id,
            requester: &requester,
            run_id: &run.run_id,
        };
        let access: BTreeMap<String, AccessCheckpoint> =
            lift(access_checkpoints(&authority.connection, key).await)?
                .into_iter()
                .map(|checkpoint| (checkpoint.document_id.clone(), checkpoint))
                .collect();
        let checkpoints: BTreeMap<String, ChunkCheckpoint> =
            lift(checkpoints(&authority.connection, key).await)?
                .into_iter()
                .map(|checkpoint| (checkpoint.chunk_id.clone(), checkpoint))
                .collect();
        let proposals = lift(journal::proposals(&authority.connection, key).await)?;
        let batches: BTreeMap<u32, BatchCheckpoint> =
            lift(batch_checkpoints(&authority.connection, key).await)?
                .into_iter()
                .map(|batch| (batch.ordinal, batch))
                .collect();
        let mut pins = Vec::with_capacity(run.manifest.sources.len());
        for source in &run.manifest.sources {
            let bytes = lift(
                mind.read_document(&source.document_id, source.version)
                    .await,
            )?
            .bytes;
            if blake3::hash(bytes.as_bytes()).to_hex().to_string() != source.digest {
                return Err(invalid_reject(
                    "a pinned source no longer hashes to its manifest digest",
                ));
            }
            pins.push(PinnedBytes {
                document_id: source.document_id.clone(),
                version: source.version,
                digest: source.digest.clone(),
                bytes: Arc::new(bytes),
            });
        }
        let mut documents = Vec::with_capacity(pins.len());
        for pin in &pins {
            let mut chunks: Vec<IngestChunk> = run
                .chunks
                .iter()
                .filter(|chunk| {
                    chunk.document_id == pin.document_id && chunk.version == pin.version
                })
                .cloned()
                .collect();
            chunks.sort_by_key(|chunk| chunk.ordinal);
            if chunks.is_empty() {
                return Err(
                    match internal::<()>(format!(
                        "run {} journals no chunk for {}",
                        run.run_id, pin.document_id
                    )) {
                        SpokeResult::Reject(reject) => reject,
                        SpokeResult::Ok(_) => unreachable!("internal always refuses"),
                    },
                );
            }
            let path = match mind.read_source(&pin.document_id, pin.version).await {
                SpokeResult::Ok(source) => source.path,
                SpokeResult::Reject(_) => None,
            };
            documents.push(DocumentPlan {
                document_id: pin.document_id.clone(),
                version: pin.version,
                digest: pin.digest.clone(),
                bytes: Arc::clone(&pin.bytes),
                path,
                chunks,
            });
        }
        let perspective = Perspective {
            name: run.profile.name.clone(),
            tags: run.profile.tags.clone(),
            description: run.profile.description.clone(),
            aliases: run.profile.aliases.clone(),
        };
        Ok(Session {
            mind,
            authority,
            space_id,
            requester,
            run,
            perspective,
            documents,
            access,
            checkpoints,
            proposals,
            batches,
            pins,
            prior_dates: BTreeMap::new(),
            extra_pins: BTreeMap::new(),
            cited: None,
        })
    }

    pub(super) fn key_parts(&self) -> (String, String, String) {
        (
            self.space_id.clone(),
            self.requester.clone(),
            self.run.run_id.clone(),
        )
    }

    pub(super) fn note(&self) -> Option<&str> {
        self.run.manifest.source_note.as_deref()
    }

    pub(super) fn is_terminal(&self) -> bool {
        matches!(
            self.run.state.as_str(),
            journal::STATE_COMPLETED | journal::STATE_FAILED | journal::STATE_PARTIAL
        )
    }

    pub(super) fn chunk_checkpoint(&self, chunk: &IngestChunk) -> Option<&ChunkCheckpoint> {
        self.checkpoints.get(&chunk.chunk_id)
    }

    pub(super) fn checkpoint_exists(&self, chunk: &IngestChunk, reviewer: bool) -> bool {
        self.chunk_checkpoint(chunk).is_some_and(|checkpoint| {
            if reviewer {
                checkpoint.reviewer_output.is_some()
            } else {
                checkpoint.extractor_output.is_some()
            }
        })
    }

    /// The documents leg over one chunk and its journaled receipt.
    pub(super) fn leg<'s>(
        &'s self,
        document: &'s DocumentPlan,
        chunk: &'s IngestChunk,
        access: &'s AccessRecord,
    ) -> DocumentLeg<'s> {
        DocumentLeg {
            document: PinnedDocument {
                document_id: &document.document_id,
                version: document.version,
                digest: &document.digest,
                bytes: document.bytes.as_str(),
            },
            chunk,
            access,
        }
    }

    /// The Mind's most recently settled citable items, loaded once per session.
    pub(super) async fn cited(&mut self) -> Result<&[AdmittedItem], SpokeReject> {
        if self.cited.is_none() {
            self.cited = Some(lift(AdmittedItem::citable(self.mind).await)?);
        }
        Ok(self.cited.as_deref().unwrap_or_default())
    }

    /// The journaled access decision of one document, revalidated against its pinned bytes.
    pub(super) fn access_record(
        &self,
        document: &DocumentPlan,
    ) -> Result<Option<AccessRecord>, SpokeReject> {
        let Some(checkpoint) = self.access.get(&document.document_id) else {
            return Ok(None);
        };
        if checkpoint.version != document.version {
            return Err(internal_reject(format!(
                "the journaled access decision for {} is bound to version {}",
                document.document_id, checkpoint.version
            )));
        }
        let value: Value = serde_json::from_str(&checkpoint.output)
            .map_err(|_| internal_reject("the journaled access decision is not JSON"))?;
        if lift(jcs_sha256_hex(&value))? != checkpoint.digest {
            return Err(internal_reject(
                "the journaled access decision does not match its digest",
            ));
        }
        match validate_access_output(&value, document.bytes.as_str()) {
            SpokeResult::Ok(record) => Ok(Some(record)),
            SpokeResult::Reject(_) => Err(internal_reject(format!(
                "the journaled access decision for {} no longer resolves in the pinned bytes",
                document.document_id
            ))),
        }
    }

    /// The stable call identity of one role leg.
    pub(super) fn call_id(
        &self,
        leg: &str,
        document_id: Option<&str>,
        chunk_id: Option<&str>,
        batch: Option<u32>,
    ) -> Result<String, SpokeReject> {
        let digest = lift(jcs_sha256_hex(&json!({
            "space_id": self.space_id,
            "requester": self.requester,
            "run_id": self.run.run_id,
            "leg": leg,
            "document_id": document_id,
            "chunk_id": chunk_id,
            "batch": batch,
        })))?;
        Ok(format!("call_{}", &digest[..32]))
    }

    /// The next thing the run needs.
    pub(super) async fn next(&mut self) -> Result<IngestStep, SpokeReject> {
        if self.is_terminal() {
            return Ok(IngestStep::Finished(self.status()?));
        }
        if self.authority.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
            return Err(crate::spoke::reject::read_only_secondary_reject());
        }
        self.require_writable().await?;
        if self.run.state == journal::STATE_DECLARED {
            let (space, requester, run_id) = self.key_parts();
            lift(
                journal::begin(
                    &self.authority.connection,
                    RunKey {
                        space_id: &space,
                        requester: &requester,
                        run_id: &run_id,
                    },
                )
                .await,
            )?;
            self.run.state = journal::STATE_EXTRACTING.to_owned();
        }
        for index in 0..self.documents.len() {
            if let Some(request) = self.document_step(index).await? {
                return Ok(IngestStep::Needs(request));
            }
        }
        self.judgment_step().await
    }

    /// Advance one document until it needs a role call or has no work left.
    async fn document_step(&mut self, index: usize) -> Result<Option<RoleRequest>, SpokeReject> {
        let access = self.access_record(&self.documents[index])?;
        let Some(access) = access else {
            return Ok(Some(self.access_request(&self.documents[index])?));
        };
        if access.access == AccessDecision::None {
            self.nothing_to_infer(index).await?;
            return Ok(None);
        }
        for chunk in 0..self.documents[index].chunks.len() {
            if let Some(request) = self.chunk_step(index, chunk, &access).await? {
                return Ok(Some(request));
            }
        }
        Ok(None)
    }

    /// Advance one chunk until it needs a role call or is accounted for.
    async fn chunk_step(
        &mut self,
        document: usize,
        index: usize,
        access: &AccessRecord,
    ) -> Result<Option<RoleRequest>, SpokeReject> {
        let chunk = self.documents[document].chunks[index].clone();
        if self.chunk_done(&chunk) {
            return Ok(None);
        }
        if !self.checkpoint_exists(&chunk, false) {
            let request = self.extractor_request(document, index, access).await?;
            return Ok(Some(request));
        }
        let claims = self.stored_claims(document, index, access).await?;
        if claims.is_empty() {
            self.mark_rejected(&chunk, "the extractor yielded no claims for this chunk")
                .await?;
            return Ok(None);
        }
        if !self.checkpoint_exists(&chunk, true) {
            let request = self
                .reviewer_request(document, index, access, &claims)
                .await?;
            return Ok(Some(request));
        }
        self.settle_chunk(document, index, access, &claims).await?;
        Ok(None)
    }

    /// The space's live freeze state: a frozen Mind accepts no journal write from this session.
    pub(super) async fn require_writable(&self) -> Result<(), SpokeReject> {
        lift(super::production::production_open(&self.authority, &self.space_id).await)
    }

    /// Strict ACL admission scoped exclusively to the automatic `Judge` ingest path.
    pub(super) async fn require_judge_writable(&self) -> Result<(), SpokeReject> {
        let mut lease = self.authority.connection.acquire().await.map_err(|error| {
            internal_reject(format!("the space state read could not begin: {error}"))
        })?;
        let mut transaction = mindcore_sqlite::TransactionGuard::begin(&mut lease, "BEGIN")
            .await
            .map_err(|error| {
                internal_reject(format!("the space state read could not begin: {error}"))
            })?;
        let check = verify_ingest_judge_write_admission(
            &mut transaction,
            &self.space_id,
            &self.requester,
            &self.run.manifest.subject_id,
        )
        .await;
        let _ = transaction.rollback().await;
        check
    }

    pub(super) fn judge_target_id(&self, request: &RoleRequest) -> String {
        if let Ok((doc, idx)) = self.chunk_of(request) {
            return self.documents[doc].chunks[idx].chunk_id.clone();
        }
        if let Ok(doc) = self.document_of(request) {
            if let Some(first) = self.documents[doc].chunks.first() {
                return first.chunk_id.clone();
            }
            return self.documents[doc].document_id.clone();
        }
        request.call_id.clone()
    }

    /// Atomically verify space freeze, live space-wide write grants, and subject fence,
    /// write the Judge-served checkpoint, and record OD-005 provenance inside one
    /// `BEGIN IMMEDIATE` write transaction so checkpoint and provenance commit or roll back
    /// together.
    ///
    /// All read-only validation and batch/claim loading executes BEFORE acquiring the
    /// single SQLite connection lease so no nested acquire can self-deadlock.
    pub(super) async fn checkpoint_atomic_for_judge(
        &mut self,
        request: &RoleRequest,
        value: &Value,
        provenances: &[mindcore_spi::JudgeProvenance],
    ) -> Result<(), SpokeReject> {
        enum PreparedCheckpoint {
            Access {
                document_id: String,
                encoded: String,
                digest: String,
            },
            DocumentReview {
                chunk_id: String,
                output: String,
                digest: String,
            },
            JudgmentReview {
                review_ord: u32,
                input_digest: String,
                output: String,
                digest: String,
            },
            Fallback,
        }

        let prepared = match request.role {
            IngestRole::Access => {
                let document = self.document_of(request)?;
                let (document_id, bytes) = {
                    let plan = &self.documents[document];
                    (plan.document_id.clone(), plan.bytes.clone())
                };
                if let SpokeResult::Reject(reject) = validate_access_output(value, &bytes) {
                    self.failed(request, "invalid access reply").await?;
                    return Err(reject);
                }
                let encoded = serde_json::to_string(value)
                    .map_err(|_| internal_reject("the access decision is not representable"))?;
                let digest = lift(jcs_sha256_hex(value))?;
                PreparedCheckpoint::Access {
                    document_id,
                    encoded,
                    digest,
                }
            }
            IngestRole::Reviewer if request.document_id.is_some() => {
                let (document, index) = self.chunk_of(request)?;
                let access = match self.access_record(&self.documents[document])? {
                    Some(access) => access,
                    None => {
                        return Err(internal_reject(
                            "a chunk answer arrived before its document's receipt",
                        ))
                    }
                };
                let claims = self.stored_claims(document, index, &access).await?;
                lift(validate_claim_review(value, &claims))?;
                let output = serde_json::to_string(value)
                    .map_err(|_| internal_reject("the reviewer reply is not representable"))?;
                let digest = lift(jcs_sha256_hex(value))?;
                let chunk_id = self.documents[document].chunks[index].chunk_id.clone();
                PreparedCheckpoint::DocumentReview {
                    chunk_id,
                    output,
                    digest,
                }
            }
            IngestRole::Reviewer => {
                // Judgment review leg (`document_id: None`, `reviewer_schema_for(false)`).
                let ordinal = self.review_batch_of(request).await?;
                let review_ord = crate::ingest::production_judgment::review_row(ordinal);
                if self.batches.contains_key(&review_ord) {
                    return Err(internal_reject("the judgment review is already answered"));
                }
                let items = self.batch_items(ordinal).await?;
                let inputs = self.batch_inputs(ordinal, &items).await?;
                let syn_ord = crate::ingest::production_judgment::synthesis_row(ordinal);
                let synthesis = match self.batches.get(&syn_ord).cloned() {
                    Some(synthesis) => synthesis,
                    None => {
                        return Err(internal_reject(
                            "the judgment review arrived before its synthesis",
                        ))
                    }
                };
                let validated = self.validated_synthesis(&synthesis, &inputs)?;
                lift(crate::ingest::perspective::validate_judgment_review(
                    value, &validated,
                ))?;
                let input_digest = self.review_input_digest(&inputs, &validated)?;
                let output = serde_json::to_string(value)
                    .map_err(|_| internal_reject("the judgment review is not representable"))?;
                let digest = lift(jcs_sha256_hex(value))?;
                PreparedCheckpoint::JudgmentReview {
                    review_ord,
                    input_digest,
                    output,
                    digest,
                }
            }
            _ => PreparedCheckpoint::Fallback,
        };

        if matches!(prepared, PreparedCheckpoint::Fallback) {
            return self.checkpoint(request, value).await;
        }

        let (space, requester, run_id) = self.key_parts();
        let subject_id = self.run.manifest.subject_id.clone();
        let target_id = self.judge_target_id(request);
        let mut lease = self.authority.connection.acquire().await.map_err(|error| {
            internal_reject(format!("checkpoint transaction could not acquire: {error}"))
        })?;
        let mut transaction =
            mindcore_sqlite::TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE")
                .await
                .map_err(|error| {
                    internal_reject(format!("checkpoint transaction could not begin: {error}"))
                })?;
        if let Err(reject) =
            verify_ingest_judge_write_admission(&mut transaction, &space, &requester, &subject_id)
                .await
        {
            let _ = transaction.rollback().await;
            return Err(reject);
        }
        let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let outcome: Result<(), SpokeReject> = match prepared {
            PreparedCheckpoint::Access {
                document_id,
                encoded,
                digest,
            } => {
                let written = sqlx::query(
                    "UPDATE ingest_chunks SET access_json = ?, access_digest = ?, updated_at = ? \
                     WHERE space_id = ? AND requester = ? AND run_id = ? AND document_id = ? \
                       AND access_json IS NULL AND access_digest IS NULL \
                       AND ordinal = (SELECT MIN(ordinal) FROM ingest_chunks \
                                      WHERE space_id = ? AND requester = ? AND run_id = ? \
                                        AND document_id = ?)",
                )
                .bind(&encoded)
                .bind(&digest)
                .bind(&now)
                .bind(&space)
                .bind(&requester)
                .bind(&run_id)
                .bind(&document_id)
                .bind(&space)
                .bind(&requester)
                .bind(&run_id)
                .bind(&document_id)
                .execute(&mut **transaction)
                .await
                .map_err(|error| {
                    internal_reject(format!("access checkpoint write failed: {error}"))
                })?;
                if written.rows_affected() != 1 {
                    Err(SpokeReject {
                        code: SpokeRejectCode::IdempotencyConflict,
                        message: "the document's access reply is already journaled".to_owned(),
                        details: None,
                    })
                } else {
                    Ok(())
                }
            }
            PreparedCheckpoint::DocumentReview {
                chunk_id,
                output,
                digest,
            } => {
                let written = sqlx::query(
                    "UPDATE ingest_chunks SET reviewer_output_json = ?, reviewer_digest = ?, \
                     state = ?, reason = NULL, updated_at = ? \
                     WHERE space_id = ? AND requester = ? AND run_id = ? AND chunk_id = ? \
                       AND reviewer_output_json IS NULL AND reviewer_digest IS NULL",
                )
                .bind(&output)
                .bind(&digest)
                .bind(mindcore_sqlite::ingest::STATE_REVIEWING)
                .bind(&now)
                .bind(&space)
                .bind(&requester)
                .bind(&run_id)
                .bind(&chunk_id)
                .execute(&mut **transaction)
                .await
                .map_err(|error| {
                    internal_reject(format!("reviewer checkpoint write failed: {error}"))
                })?;
                if written.rows_affected() != 1 {
                    Err(SpokeReject {
                        code: SpokeRejectCode::IdempotencyConflict,
                        message: "the chunk's reviewer reply is already journaled".to_owned(),
                        details: None,
                    })
                } else {
                    Ok(())
                }
            }
            PreparedCheckpoint::JudgmentReview {
                review_ord,
                input_digest,
                output,
                digest,
            } => {
                let written = sqlx::query(
                    "INSERT INTO ingest_batches \
                     (space_id, requester, run_id, ordinal, input_digest, output_json, output_digest, \
                      created_at) \
                     SELECT ?, ?, ?, ?, ?, ?, ?, ? \
                     WHERE EXISTS (SELECT 1 FROM ingest_runs \
                                   WHERE space_id = ? AND requester = ? AND run_id = ?) \
                     ON CONFLICT (space_id, requester, run_id, ordinal) DO NOTHING",
                )
                .bind(&space)
                .bind(&requester)
                .bind(&run_id)
                .bind(i64::from(review_ord))
                .bind(&input_digest)
                .bind(&output)
                .bind(&digest)
                .bind(&now)
                .bind(&space)
                .bind(&requester)
                .bind(&run_id)
                .execute(&mut **transaction)
                .await
                .map_err(|error| {
                    internal_reject(format!("judgment review checkpoint write failed: {error}"))
                })?;
                if written.rows_affected() != 1 {
                    Err(SpokeReject {
                        code: SpokeRejectCode::IdempotencyConflict,
                        message: "the judgment review is already journaled".to_owned(),
                        details: None,
                    })
                } else {
                    Ok(())
                }
            }
            PreparedCheckpoint::Fallback => unreachable!("handled before acquiring lease"),
        };
        if let Err(reject) = outcome {
            let _ = transaction.rollback().await;
            return Err(reject);
        }
        for (call_index, prov) in provenances.iter().enumerate() {
            if let Err(error) = crate::ingest::record_ingest_judge_provenance_in(
                &mut transaction,
                &space,
                &subject_id,
                &requester,
                &run_id,
                &target_id,
                call_index,
                prov,
            )
            .await
            {
                let _ = transaction.rollback().await;
                return Err(crate::workflow_reject(error));
            }
        }
        transaction
            .commit()
            .await
            .map_err(|error| internal_reject(format!("checkpoint commit failed: {error}")))?;
        drop(lease);
        match request.role {
            IngestRole::Access => {
                self.reload_access().await?;
                let document = self.document_of(request)?;
                let chunks = self.documents[document].chunks.clone();
                for chunk in chunks {
                    if chunk.state == STATE_FAILED && !self.checkpoint_exists(&chunk, false) {
                        self.set_state(&chunk, journal::STATE_DECLARED, None)
                            .await?;
                    }
                }
                Ok(())
            }
            IngestRole::Reviewer if request.document_id.is_none() => self.reload_batches().await,
            IngestRole::Reviewer => {
                self.reload_checkpoints().await?;
                self.reload_chunks().await
            }
            _ => Ok(()),
        }
    }

    /// Whether one chunk has no work left: nothing to infer, or every claim settled and no
    /// retryable settlement remains. A role that failed without a checkpoint is not done, and a
    /// chunk still `pending` after its claims committed — a crash between the proposal and the
    /// chunk state update — re-enters settlement so it can finish instead of wedging the run.
    fn chunk_done(&self, chunk: &IngestChunk) -> bool {
        if chunk.state == STATE_REJECTED {
            return true;
        }
        if !self.checkpoint_exists(chunk, true) {
            return false;
        }
        let retryable = self
            .proposals
            .iter()
            .any(|proposal| proposal.chunk_id == chunk.chunk_id && proposal.retryable);
        !retryable && matches!(chunk.state.as_str(), STATE_COMMITTED | STATE_FAILED)
    }

    /// The access call one undecided document needs.
    fn access_request(&self, document: &DocumentPlan) -> Result<RoleRequest, SpokeReject> {
        let window = access_window(document.bytes.as_str());
        let payload = access_payload(&self.perspective, self.note(), &window);
        Ok(RoleRequest {
            call_id: self.call_id("access", Some(&document.document_id), None, None)?,
            document_id: Some(document.document_id.clone()),
            role: IngestRole::Access,
            system_prompt: ACCESS_PROMPT.to_owned(),
            output_schema: access_schema().clone(),
            payload,
        })
    }

    /// The extractor call one chunk needs.
    async fn extractor_request(
        &mut self,
        document: usize,
        index: usize,
        access: &AccessRecord,
    ) -> Result<RoleRequest, SpokeReject> {
        let call_id = {
            let plan = &self.documents[document];
            self.call_id(
                "extractor",
                Some(&plan.document_id),
                Some(&plan.chunks[index].chunk_id),
                None,
            )?
        };
        let document_id = self.documents[document].document_id.clone();
        let path = self.documents[document].path.clone();
        let note = self.note().map(str::to_owned);
        let cited = self.cited().await?.to_vec();
        let payload = {
            let plan = &self.documents[document];
            let leg = self.leg(plan, &plan.chunks[index], access);
            documents_payload(
                &self.perspective,
                note.as_deref(),
                path.as_deref(),
                &leg,
                &cited,
            )
        };
        Ok(RoleRequest {
            call_id,
            document_id: Some(document_id),
            role: IngestRole::Extractor,
            system_prompt: DOCUMENTS_PROMPT.to_owned(),
            output_schema: claim_schema().clone(),
            payload,
        })
    }

    /// The documents reviewer call one chunk needs.
    async fn reviewer_request(
        &mut self,
        document: usize,
        index: usize,
        access: &AccessRecord,
        claims: &[ValidatedFactClaim],
    ) -> Result<RoleRequest, SpokeReject> {
        let call_id = {
            let plan = &self.documents[document];
            self.call_id(
                "reviewer",
                Some(&plan.document_id),
                Some(&plan.chunks[index].chunk_id),
                None,
            )?
        };
        let document_id = self.documents[document].document_id.clone();
        let path = self.documents[document].path.clone();
        let note = self.note().map(str::to_owned);
        let cited = self.cited().await?.to_vec();
        let payload = {
            let plan = &self.documents[document];
            let leg = self.leg(plan, &plan.chunks[index], access);
            documents_review_payload(
                &self.perspective,
                note.as_deref(),
                path.as_deref(),
                &leg,
                &cited,
                claims,
            )
        };
        Ok(RoleRequest {
            call_id,
            document_id: Some(document_id),
            role: IngestRole::Reviewer,
            system_prompt: CLAIM_REVIEW_PROMPT.to_owned(),
            output_schema: claim_review_schema().clone(),
            payload,
        })
    }

    /// The stored extractor reply, revalidated against the pinned chunk and every cited item.
    pub(super) async fn stored_claims(
        &mut self,
        document: usize,
        index: usize,
        access: &AccessRecord,
    ) -> Result<Vec<ValidatedFactClaim>, SpokeReject> {
        let chunk = self.documents[document].chunks[index].clone();
        let Some(checkpoint) = self.chunk_checkpoint(&chunk) else {
            return Err(internal_reject("a chunk carries no checkpoint row"));
        };
        let Some(output) = checkpoint.extractor_output.clone() else {
            return Err(internal_reject(
                "the extractor checkpoint of a chunk is missing",
            ));
        };
        let stored = self.documents[document].chunks[index]
            .extractor_digest
            .clone();
        let value: Value = serde_json::from_str(&output)
            .map_err(|_| internal_reject("the journaled extractor reply is not JSON"))?;
        if stored.as_deref() != Some(lift(jcs_sha256_hex(&value))?.as_str()) {
            return Err(internal_reject(
                "the journaled extractor reply does not match its digest",
            ));
        }
        let admitted = self.admitted_with_priors(&value).await?;
        let leg = {
            let plan = &self.documents[document];
            self.leg(plan, &plan.chunks[index], access)
        };
        match validate_claim_output(&value, &leg, &admitted) {
            SpokeResult::Ok(claims) => Ok(claims),
            SpokeResult::Reject(_) => Err(internal_reject(
                "the journaled extractor reply no longer resolves in the pinned chunk",
            )),
        }
    }

    /// The citable list plus every prior id the stored reply cites, each resolved by identity.
    ///
    /// The reply was validated against the then-current citable window when it was checkpointed;
    /// a resume revalidates it against that window widened by the ids it actually cites, so a
    /// later settlement never invalidates a durable reply while no unseen id can enter.
    pub(super) async fn admitted_with_priors(
        &mut self,
        value: &Value,
    ) -> Result<Vec<AdmittedItem>, SpokeReject> {
        let mut admitted: Vec<AdmittedItem> = self.cited().await?.to_vec();
        let priors: BTreeSet<String> = value
            .get("claims")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|claim| claim.get("prior").and_then(Value::as_array))
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        for prior in priors {
            if admitted.iter().any(|item| item.item_id() == prior) {
                continue;
            }
            match AdmittedItem::settled(self.mind, &prior).await {
                SpokeResult::Ok(Some(item)) => admitted.push(item),
                SpokeResult::Ok(None) => {
                    return Err(invalid_reject(format!(
                    "the journaled extractor reply cites {prior}, which this Mind has not settled"
                )))
                }
                SpokeResult::Reject(reject) => return Err(reject),
            }
        }
        Ok(admitted)
    }

    /// The stored reviewer reply, revalidated against the exact claims it decided.
    pub(super) fn stored_review(
        &self,
        chunk: &IngestChunk,
        claims: &[ValidatedFactClaim],
    ) -> Result<Vec<ReviewedFactClaim>, SpokeReject> {
        let Some(checkpoint) = self.chunk_checkpoint(chunk) else {
            return Err(internal_reject("a chunk carries no checkpoint row"));
        };
        let Some(output) = checkpoint.reviewer_output.as_deref() else {
            return Err(internal_reject(
                "the reviewer checkpoint of a chunk is missing",
            ));
        };
        let value: Value = serde_json::from_str(output)
            .map_err(|_| internal_reject("the journaled reviewer reply is not JSON"))?;
        if chunk.reviewer_digest.as_deref() != Some(lift(jcs_sha256_hex(&value))?.as_str()) {
            return Err(internal_reject(
                "the journaled reviewer reply does not match its digest",
            ));
        }
        match validate_claim_review(&value, claims) {
            SpokeResult::Ok(reviewed) => Ok(reviewed),
            SpokeResult::Reject(_) => Err(internal_reject(
                "the journaled reviewer reply no longer decides the claims it settled",
            )),
        }
    }

    /// Replay detection: whether `call_id` is a journaled answer whose reply matches.
    async fn replay(
        &mut self,
        call_id: &str,
        reply: &RoleReply,
    ) -> Result<Option<IngestStep>, SpokeReject> {
        let value = match reply {
            RoleReply::Output(value) => Some(value),
            RoleReply::Failed(_) => None,
        };
        for document in 0..self.documents.len() {
            let document_id = self.documents[document].document_id.clone();
            if self.call_id("access", Some(&document_id), None, None)? == call_id {
                let Some(checkpoint) = self.access.get(&document_id) else {
                    return Ok(None);
                };
                let stored = checkpoint.digest.clone();
                return self.replayed(&stored, value).await;
            }
            for index in 0..self.documents[document].chunks.len() {
                let chunk = self.documents[document].chunks[index].clone();
                if self.call_id("extractor", Some(&document_id), Some(&chunk.chunk_id), None)?
                    == call_id
                {
                    if !self.checkpoint_exists(&chunk, false) {
                        return Ok(None);
                    }
                    let Some(stored) = chunk.extractor_digest.clone() else {
                        return Ok(None);
                    };
                    return self.replayed(&stored, value).await;
                }
                if self.call_id("reviewer", Some(&document_id), Some(&chunk.chunk_id), None)?
                    == call_id
                {
                    if !self.checkpoint_exists(&chunk, true) {
                        return Ok(None);
                    }
                    let Some(stored) = chunk.reviewer_digest.clone() else {
                        return Ok(None);
                    };
                    return self.replayed(&stored, value).await;
                }
            }
        }
        let count = self.batch_count().await?;
        for ordinal in 0..count {
            if self.call_id("synthesis", None, None, Some(ordinal))? == call_id {
                let Some(row) = self
                    .batches
                    .get(&crate::ingest::production_judgment::synthesis_row(ordinal))
                    .cloned()
                else {
                    return Ok(None);
                };
                return self.replayed(&row.output_digest, value).await;
            }
            if self.call_id("judgment-reviewer", None, None, Some(ordinal))? == call_id {
                let Some(row) = self
                    .batches
                    .get(&crate::ingest::production_judgment::review_row(ordinal))
                    .cloned()
                else {
                    return Ok(None);
                };
                return self.replayed(&row.output_digest, value).await;
            }
        }
        Ok(None)
    }

    pub(super) async fn replayed(
        &mut self,
        stored: &str,
        value: Option<&Value>,
    ) -> Result<Option<IngestStep>, SpokeReject> {
        let Some(value) = value else {
            return Err(SpokeReject {
                code: SpokeRejectCode::IdempotencyConflict,
                message: "the call already holds a journaled answer".to_owned(),
                details: None,
            });
        };
        if lift(jcs_sha256_hex(value))? != stored {
            return Err(SpokeReject {
                code: SpokeRejectCode::IdempotencyConflict,
                message: "the call was answered with another reply".to_owned(),
                details: None,
            });
        }
        Ok(Some(self.next().await?))
    }

    /// Record one answered role call on the journal, after validation.
    pub(super) async fn checkpoint(
        &mut self,
        request: &RoleRequest,
        value: &Value,
    ) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        let key = RunKey {
            space_id: &space,
            requester: &requester,
            run_id: &run_id,
        };
        match request.role {
            IngestRole::Access => {
                let document = self.document_of(request)?;
                let plan = &self.documents[document];
                let record = match validate_access_output(value, &plan.bytes) {
                    SpokeResult::Ok(record) => record,
                    SpokeResult::Reject(reject) => {
                        self.failed(request, "invalid access reply").await?;
                        return Err(reject);
                    }
                };
                checkpoint_validated_access(
                    &self.authority.connection,
                    key,
                    &plan.document_id,
                    &record,
                )
                .await?;
                self.reload_access().await?;
                let chunks = self.documents[document].chunks.clone();
                for chunk in chunks {
                    if chunk.state == STATE_FAILED && !self.checkpoint_exists(&chunk, false) {
                        self.set_state(&chunk, journal::STATE_DECLARED, None)
                            .await?;
                    }
                }
                Ok(())
            }
            IngestRole::Reviewer if request.document_id.is_none() => {
                self.checkpoint_judgment_review(request, value).await
            }
            IngestRole::Extractor => {
                let (document, index) = self.chunk_of(request)?;
                let access = match self.access_record(&self.documents[document])? {
                    Some(access) => access,
                    None => {
                        return Err(internal_reject(
                            "a chunk answer arrived before its document's receipt",
                        ))
                    }
                };
                let admitted = self.admitted_with_priors(value).await?;
                {
                    let plan = &self.documents[document];
                    let leg = self.leg(plan, &plan.chunks[index], &access);
                    lift(validate_claim_output(value, &leg, &admitted))?;
                }
                let output = serde_json::to_string(value)
                    .map_err(|_| internal_reject("the extractor reply is not representable"))?;
                let digest = lift(jcs_sha256_hex(value))?;
                let chunk_id = self.documents[document].chunks[index].chunk_id.clone();
                lift(
                    journal::checkpoint_extractor(
                        &self.authority.connection,
                        key,
                        &chunk_id,
                        &output,
                        &digest,
                    )
                    .await,
                )?;
                self.reload_checkpoints().await?;
                self.reload_chunks().await
            }
            IngestRole::Reviewer => {
                let (document, index) = self.chunk_of(request)?;
                let access = match self.access_record(&self.documents[document])? {
                    Some(access) => access,
                    None => {
                        return Err(internal_reject(
                            "a chunk answer arrived before its document's receipt",
                        ))
                    }
                };
                let claims = self.stored_claims(document, index, &access).await?;
                lift(validate_claim_review(value, &claims))?;
                let output = serde_json::to_string(value)
                    .map_err(|_| internal_reject("the reviewer reply is not representable"))?;
                let digest = lift(jcs_sha256_hex(value))?;
                let chunk_id = self.documents[document].chunks[index].chunk_id.clone();
                lift(
                    journal::checkpoint_reviewer(
                        &self.authority.connection,
                        key,
                        &chunk_id,
                        &output,
                        &digest,
                    )
                    .await,
                )?;
                self.reload_checkpoints().await?;
                self.reload_chunks().await
            }
            IngestRole::Synthesis => self.checkpoint_synthesis(request, value).await,
        }
    }

    /// Mark the work one failed reply left undone as uncertain, without a checkpoint.
    pub(super) async fn failed(
        &mut self,
        request: &RoleRequest,
        detail: &str,
    ) -> Result<(), SpokeReject> {
        let reason = format!("the {} role failed: {detail}", request.role.as_str());
        let affected = self.chunk_of_opt(request).or_else(|| match request.role {
            IngestRole::Access => self.document_of_opt(request).map(|document| (document, 0)),
            _ => None,
        });
        if let Some((document, index)) = affected {
            let chunk = self.documents[document].chunks[index].clone();
            self.mark_failed(&chunk, &reason).await?;
        }
        Ok(())
    }

    /// The document a request names, when the plan holds it.
    pub(super) fn document_of_opt(&self, request: &RoleRequest) -> Option<usize> {
        let document_id = request.document_id.as_deref()?;
        self.documents
            .iter()
            .position(|document| document.document_id == document_id)
    }

    pub(super) fn document_of(&self, request: &RoleRequest) -> Result<usize, SpokeReject> {
        self.document_of_opt(request)
            .ok_or_else(|| missing("document"))
    }

    /// The document and chunk a request names, when the plan holds it.
    pub(super) fn chunk_of_opt(&self, request: &RoleRequest) -> Option<(usize, usize)> {
        let document = self.document_of_opt(request)?;
        let plan = &self.documents[document];
        let leg = match request.role {
            IngestRole::Extractor => "extractor",
            IngestRole::Reviewer => "reviewer",
            _ => return None,
        };
        plan.chunks.iter().enumerate().find_map(|(index, chunk)| {
            match self.call_id(leg, Some(&plan.document_id), Some(&chunk.chunk_id), None) {
                Ok(call) if call == request.call_id => Some((document, index)),
                _ => None,
            }
        })
    }

    pub(super) fn chunk_of(&self, request: &RoleRequest) -> Result<(usize, usize), SpokeReject> {
        self.chunk_of_opt(request).ok_or_else(|| missing("chunk"))
    }

    pub(super) async fn reload_access(&mut self) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        let access = lift(
            access_checkpoints(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
            )
            .await,
        )?;
        self.access = access
            .into_iter()
            .map(|checkpoint| (checkpoint.document_id.clone(), checkpoint))
            .collect();
        Ok(())
    }

    pub(super) async fn reload_checkpoints(&mut self) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        let checkpoints = lift(
            checkpoints(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
            )
            .await,
        )?;
        self.checkpoints = checkpoints
            .into_iter()
            .map(|checkpoint| (checkpoint.chunk_id.clone(), checkpoint))
            .collect();
        Ok(())
    }

    pub(super) async fn reload_chunks(&mut self) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        let run =
            match journal::status(&self.authority.connection, &space, &requester, &run_id).await {
                SpokeResult::Ok(Some(run)) => run,
                SpokeResult::Ok(None) => {
                    return Err(internal_reject("the run left the journal"));
                }
                SpokeResult::Reject(reject) => return Err(reject),
            };
        self.run.chunks = run.chunks.clone();
        self.run.state = run.state;
        for document in &mut self.documents {
            for chunk in &mut document.chunks {
                if let Some(stored) = run
                    .chunks
                    .iter()
                    .find(|stored| stored.chunk_id == chunk.chunk_id)
                {
                    chunk.state = stored.state.clone();
                    chunk.reason = stored.reason.clone();
                    chunk.extractor_digest = stored.extractor_digest.clone();
                    chunk.reviewer_digest = stored.reviewer_digest.clone();
                }
            }
        }
        Ok(())
    }

    pub(super) async fn reload_proposals(&mut self) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        self.proposals = lift(
            journal::proposals(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
            )
            .await,
        )?;
        Ok(())
    }

    /// Mark every chunk of a receipt-less document as nothing to infer.
    async fn nothing_to_infer(&mut self, document: usize) -> Result<(), SpokeReject> {
        let chunks: Vec<IngestChunk> = self.documents[document].chunks.clone();
        for chunk in &chunks {
            if chunk.state == STATE_REJECTED {
                continue;
            }
            self.mark_rejected(
                chunk,
                "the document carries no receipt for this perspective",
            )
            .await?;
        }
        Ok(())
    }

    pub(super) async fn mark_rejected(
        &mut self,
        chunk: &IngestChunk,
        reason: &str,
    ) -> Result<(), SpokeReject> {
        self.set_state(chunk, STATE_REJECTED, Some(reason)).await
    }

    pub(super) async fn mark_failed(
        &mut self,
        chunk: &IngestChunk,
        reason: &str,
    ) -> Result<(), SpokeReject> {
        self.set_state(chunk, STATE_FAILED, Some(reason)).await
    }

    async fn set_state(
        &mut self,
        chunk: &IngestChunk,
        state: &str,
        reason: Option<&str>,
    ) -> Result<(), SpokeReject> {
        let (space, requester, run_id) = self.key_parts();
        lift(
            set_chunk_state(
                &self.authority.connection,
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
                &chunk.chunk_id,
                state,
                reason,
            )
            .await,
        )?;
        self.reload_chunks().await
    }

    /// Settle every reviewed claim of one chunk one at a time, recording each proposal.
    async fn settle_chunk(
        &mut self,
        document: usize,
        index: usize,
        access: &AccessRecord,
        claims: &[ValidatedFactClaim],
    ) -> Result<(), SpokeReject> {
        let chunk = self.documents[document].chunks[index].clone();
        let reviewed = self.stored_review(&chunk, claims)?;
        if self.chunk_checkpoint(&chunk).is_none() {
            return Err(internal_reject(
                "a reviewed chunk carries no checkpoint row",
            ));
        }
        let (Some(extractor_digest), Some(reviewer_digest)) = (
            chunk.extractor_digest.clone(),
            chunk.reviewer_digest.clone(),
        ) else {
            return Err(internal_reject("a reviewed chunk carries no role digest"));
        };
        let (space, requester, run_id) = self.key_parts();
        let bytes = Arc::clone(&self.documents[document].bytes);
        let digest = self.documents[document].digest.clone();
        let document_id = self.documents[document].document_id.clone();
        let subject = self.run.manifest.subject_id.clone();
        let leg = DocumentLeg {
            document: PinnedDocument {
                document_id: &document_id,
                version: chunk.version,
                digest: &digest,
                bytes: bytes.as_str(),
            },
            chunk: &chunk,
            access,
        };
        let mut settled_any = false;
        let mut failed = false;
        let mut retryable = false;
        for claim in &reviewed {
            let proposal_id = match crate::ingest::perspective::claim_proposal_id(
                RunKey {
                    space_id: &space,
                    requester: &requester,
                    run_id: &run_id,
                },
                &chunk,
                claim.claim().index(),
            ) {
                Ok(id) => id,
                Err(reject) => return Err(reject),
            };
            if let Some(existing) = self
                .proposals
                .iter()
                .find(|proposal| proposal.proposal_id == proposal_id)
            {
                if !existing.retryable {
                    match existing.outcome.as_str() {
                        STATE_COMMITTED => settled_any = true,
                        STATE_FAILED => failed = true,
                        _ => {}
                    }
                    continue;
                }
            }
            let (outcome, detail, is_retryable, record_ids) =
                if claim.action() == crate::ingest::methodology::ReviewAction::Reject {
                    (
                        "rejected".to_owned(),
                        Some(claim.reason().to_owned()),
                        false,
                        Vec::new(),
                    )
                } else {
                    match settle_claims(
                        self.mind,
                        RunKey {
                            space_id: &space,
                            requester: &requester,
                            run_id: &run_id,
                        },
                        &subject,
                        &leg,
                        std::slice::from_ref(claim),
                    )
                    .await
                    {
                        SpokeResult::Ok(settled) => (
                            STATE_COMMITTED.to_owned(),
                            None,
                            false,
                            settled
                                .first()
                                .map(|item| item.record_ids.clone())
                                .unwrap_or_default(),
                        ),
                        SpokeResult::Reject(reject)
                            if reject.code == SpokeRejectCode::OutcomeUncertain =>
                        {
                            (
                                STATE_PENDING.to_owned(),
                                Some(reject.message),
                                true,
                                Vec::new(),
                            )
                        }
                        // A revoked grant, a frozen space or a refusal that failed before it
                        // wrote anything refuses the call itself; it is not this claim's
                        // permanent failure and leaves no journal disposition behind.
                        SpokeResult::Reject(reject) if settlement_refusal(&reject) => {
                            return Err(reject)
                        }
                        SpokeResult::Reject(reject) => (
                            STATE_FAILED.to_owned(),
                            Some(reject.message),
                            false,
                            Vec::new(),
                        ),
                    }
                };
            let Some(fact) = claim.claim().facts().first() else {
                return Err(internal_reject("a reviewed claim carries no fact"));
            };
            let row = ProposalRow {
                proposal_id,
                chunk_id: chunk.chunk_id.clone(),
                claim_index: claim.claim().index(),
                kind: claim.kind().to_owned(),
                text: claim.text().to_owned(),
                // Settlement writes exactly the evidence it journals here, so a later read can
                // prove the durable record still carries it instead of trusting that record's
                // mutable anchor, which any authorized writer may replace afterwards.
                anchor: json!({
                    "document_id": fact.document_id,
                    "version": fact.version,
                    "chunk_id": chunk.chunk_id,
                    "byte_start": fact.byte_start,
                    "byte_end": fact.byte_end,
                    "digest": fact.digest,
                    "as_of": claim.claim().as_of(),
                    "facts": claim.claim().facts(),
                }),
                extractor_digest: extractor_digest.clone(),
                reviewer_digest: Some(reviewer_digest.clone()),
                action: Some(match claim.action() {
                    crate::ingest::methodology::ReviewAction::Accept => "accept".to_owned(),
                    crate::ingest::methodology::ReviewAction::Reject => "reject".to_owned(),
                    crate::ingest::methodology::ReviewAction::Revise => "revise".to_owned(),
                }),
                reviewer_reason: Some(claim.reason().to_owned()),
                outcome: outcome.clone(),
                detail,
                retryable: is_retryable,
                candidate_id: None,
                capture_receipt_id: None,
                review_receipt_id: None,
                record_ids,
                decision: None,
            };
            lift(
                record_proposal(
                    &self.authority.connection,
                    RunKey {
                        space_id: &space,
                        requester: &requester,
                        run_id: &run_id,
                    },
                    &row,
                )
                .await,
            )?;
            match outcome.as_str() {
                STATE_COMMITTED => settled_any = true,
                STATE_FAILED => failed = true,
                STATE_PENDING => retryable = true,
                _ => {}
            }
        }
        self.reload_proposals().await?;
        if settled_any {
            // A later chunk's role call must see the items this settlement just made citable.
            self.cited = None;
        }
        let state = if retryable {
            STATE_PENDING
        } else if failed {
            STATE_FAILED
        } else if settled_any {
            STATE_COMMITTED
        } else {
            STATE_REJECTED
        };
        let reason = if retryable {
            "a settlement of this chunk is uncertain and is retried"
        } else if failed {
            "a settlement of this chunk failed"
        } else {
            "the reviewed claims of this chunk settled"
        };
        self.set_state(&chunk, state, Some(reason)).await?;
        if retryable {
            return Err(SpokeReject {
                code: SpokeRejectCode::OutcomeUncertain,
                message: format!(
                    "the settlement of chunk {} is uncertain; the next step retries it",
                    chunk.chunk_id
                ),
                details: None,
            });
        }
        Ok(())
    }
}

/// Pre-classify an `IngestRole::Access` request using `judge`.
///
/// Short-circuits only when companion `Noul` `any_access_fits` falls in
/// `JudgeBand::No` (`ChoiceGate::NoApplicableOption` -> `access: "none"`,
/// which requires no verbatim `anchors` or `date_quote`). Every substantive
/// non-`none` access class, uncertain-band companion `Noul`, redline, or
/// uncertain choice returns `Ok(None)` so the caller falls back to `Reasoner`.
/// Judge errors propagate unchanged.
async fn try_judge_ingest_access(
    judge: &dyn mindcore_spi::Judge,
    payload: &str,
) -> Result<Option<(Value, mindcore_spi::JudgeProvenance)>, mindcore_spi::SpiError> {
    let Ok(parsed) = serde_json::from_str::<Value>(payload) else {
        return Ok(None);
    };
    let criteria = mindcore_spi::compose_ingest_access_judge_criteria()?;
    let request = mindcore_spi::JudgeRequest {
        model: None,
        state: json!({
            "perspective": parsed.get("perspective").cloned().unwrap_or(Value::Null),
            "document_window": {
                "head": parsed.get("document_head").cloned().unwrap_or(Value::Null),
                "tail": parsed.get("document_tail").cloned().unwrap_or(Value::Null),
            },
        }),
        questions: criteria.questions.clone(),
        assets: None,
    };
    let response = judge.evaluate(&request).await?;
    mindcore_spi::validate_judge_response(&request, &response)?;
    match mindcore_spi::evaluate_ingest_access_judge(
        &criteria,
        &response,
        &mindcore_spi::JudgeThresholds::default(),
    )? {
        mindcore_spi::IngestAccessJudgeOutcome::NoneShortCircuit => {
            let provenance = mindcore_spi::JudgeProvenance::from_response(
                &criteria,
                &response,
                "judge_ingest_access_none",
                false,
                None,
            );
            Ok(Some((
                json!({
                    "access": "none",
                    "anchors": [],
                    "date_quote": null,
                }),
                provenance,
            )))
        }
        mindcore_spi::IngestAccessJudgeOutcome::EscalateToReasoner { .. } => Ok(None),
    }
}

/// Verify space freeze, live `knowledge_read`/`knowledge_write` grants, and
/// `active`-only subject status inside an active transaction for Judge paths.
async fn verify_ingest_judge_write_admission(
    transaction: &mut mindcore_sqlite::TransactionGuard<'_>,
    space_id: &str,
    requester: &str,
    subject_id: &str,
) -> Result<(), SpokeReject> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM memory_spaces WHERE space_id = ?1")
            .bind(space_id)
            .fetch_optional(&mut ***transaction)
            .await
            .map_err(|error| internal_reject(format!("space state read failed: {error}")))?;
    match status.as_deref() {
        Some("frozen") => {
            return Err(SpokeReject {
                code: SpokeRejectCode::SpaceFrozen,
                message: format!(
                    "space {space_id} is frozen; a perspective run writes only on a writable Mind"
                ),
                details: None,
            });
        }
        Some(_) => {}
        None => return Err(internal_reject("the Mind's space could not be read")),
    }
    let space = mindcore_base::ids::SpaceId::new(space_id.to_owned());
    let now = chrono::Utc::now();
    let rows = mindcore_sqlite::decodable_grants(&mut *transaction, &space, Some(requester))
        .await
        .map_err(|error| internal_reject(format!("grant admission read failed: {error}")))?;
    let grants = crate::spoke::admission::live_wire_grants(&rows, now)
        .map_err(|reject| reject.into_spoke())?;
    let requirements = [
        crate::spoke::admission::space_all_requirement("knowledge_read"),
        crate::spoke::admission::space_all_requirement("knowledge_write"),
    ];
    if !crate::spoke::admission::one_grant_covers(&grants, requester, space_id, now, &requirements)
    {
        return Err(SpokeReject {
            code: SpokeRejectCode::NotAuthorized,
            message: format!(
                "principal {requester} lacks a live space-wide knowledge_read/knowledge_write grant in space {space_id}"
            ),
            details: None,
        });
    }
    if !subject_id.is_empty() {
        let subject_status: Option<String> = sqlx::query_scalar(
            "SELECT status FROM memory_subjects WHERE space_id = ?1 AND subject_id = ?2",
        )
        .bind(space_id)
        .bind(subject_id)
        .fetch_optional(&mut ***transaction)
        .await
        .map_err(|error| internal_reject(format!("subject fence read failed: {error}")))?;
        if let Some(status) = subject_status.as_deref() {
            if status != "active" {
                return Err(SpokeReject {
                    code: SpokeRejectCode::NotAuthorized,
                    message: format!("subject {subject_id} is {status} in space {space_id}"),
                    details: None,
                });
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod judge_fast_path_tests {
    use super::*;
    use mindcore_spi::{
        SystemOneJsonJudge, INGEST_ACCESS_L2_AMBIGUITY_REDLINE, INGEST_ACCESS_Q_COMPANION,
        INGEST_ACCESS_Q_KIND, INGEST_ACCESS_Q_PROMPT_INJECTION,
        INGEST_REVIEW_L2_UNGROUNDED_REDLINE, INGEST_REVIEW_Q_CONTRADICTS,
        INGEST_REVIEW_Q_NEEDS_REVISION, INGEST_REVIEW_Q_PROMPT_INJECTION,
        INGEST_REVIEW_Q_SUPPORTED,
    };

    fn review_judge(
        supported: f64,
        needs_rev: f64,
        contradicts: f64,
    ) -> SystemOneJsonJudge<
        impl Fn(String) -> std::future::Ready<Result<String, mindcore_spi::SpiError>> + Send + Sync,
    > {
        SystemOneJsonJudge::new(move |_| {
            std::future::ready(Ok(json!({
                "model": "jev-1.16.0-test",
                "answers": {
                    INGEST_REVIEW_Q_SUPPORTED: { "type": "noul", "noul": supported },
                    INGEST_REVIEW_Q_NEEDS_REVISION: { "type": "noul", "noul": needs_rev },
                    INGEST_REVIEW_Q_CONTRADICTS: { "type": "noul", "noul": contradicts },
                    INGEST_REVIEW_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
                    INGEST_REVIEW_L2_UNGROUNDED_REDLINE: { "type": "noul", "noul": 0.01 },
                },
                "usage": { "input_tokens": 50, "output_tokens": 10 }
            })
            .to_string()))
        })
    }

    fn access_judge(
        kind: &str,
        p_kind: f64,
        companion: f64,
    ) -> SystemOneJsonJudge<
        impl Fn(String) -> std::future::Ready<Result<String, mindcore_spi::SpiError>> + Send + Sync,
    > {
        let kind = kind.to_string();
        SystemOneJsonJudge::new(move |_| {
            let mut probs = serde_json::Map::new();
            let rem = (1.0 - p_kind) / 3.0;
            for opt in ["experienced", "learned", "receipt", "own_record"] {
                probs.insert(
                    opt.to_string(),
                    json!(if opt == kind { p_kind } else { rem }),
                );
            }
            let conf = mindcore_spi::choice_confidence(p_kind, 4);
            std::future::ready(Ok(json!({
                "model": "jev-1.16.0-test",
                "answers": {
                    INGEST_ACCESS_Q_KIND: {
                        "type": "choice",
                        "choice": kind,
                        "confidence": conf,
                        "probabilities": probs,
                    },
                    INGEST_ACCESS_Q_COMPANION: { "type": "noul", "noul": companion },
                    INGEST_ACCESS_Q_PROMPT_INJECTION: { "type": "noul", "noul": 0.01 },
                    INGEST_ACCESS_L2_AMBIGUITY_REDLINE: { "type": "noul", "noul": 0.01 },
                },
                "usage": { "input_tokens": 60, "output_tokens": 12 }
            })
            .to_string()))
        })
    }

    #[tokio::test]
    async fn ingest_review_fast_path_accept_reject_and_revise_escalation() {
        let payload = json!({
            "chunk_text": "The gate closes at dusk.",
            "claims": [{ "index": 0, "content": { "text": "The gate closes at dusk." } }]
        })
        .to_string();

        let (accept, accept_prov) =
            crate::ingest::try_judge_ingest_review(&review_judge(0.95, 0.05, 0.02), &payload, true)
                .await
                .unwrap()
                .expect("accept fast-path");
        assert_eq!(accept["decisions"][0]["action"], "accept");
        assert!(accept["decisions"][0].get("kind").is_some());
        assert_eq!(accept_prov[0].route, "judge_ingest_review_accept");

        let (reject, reject_prov) = crate::ingest::try_judge_ingest_review(
            &review_judge(0.05, 0.05, 0.02),
            &payload,
            false,
        )
        .await
        .unwrap()
        .expect("reject fast-path");
        assert_eq!(reject["decisions"][0]["action"], "reject");
        assert!(reject["decisions"][0].get("kind").is_none());
        assert_eq!(reject_prov[0].route, "judge_ingest_review_reject");

        let revise =
            crate::ingest::try_judge_ingest_review(&review_judge(0.65, 0.85, 0.02), &payload, true)
                .await
                .unwrap();
        assert!(revise.is_none(), "needs_revision must escalate to Reasoner");

        let err_judge = SystemOneJsonJudge::new(|_| async {
            Err(mindcore_spi::SpiError::JudgeFailed("529".into()))
        });
        assert!(matches!(
            crate::ingest::try_judge_ingest_review(&err_judge, &payload, true).await,
            Err(mindcore_spi::SpiError::JudgeFailed(_))
        ));
    }

    #[tokio::test]
    async fn ingest_access_fast_path_none_short_circuit_and_non_none_escalation() {
        let payload = json!({
            "perspective": { "id": "p1" },
            "document_head": "Unrelated weather forecast.",
            "document_tail": ""
        })
        .to_string();

        // Low companion Noul (`any_access_fits: 0.05`) over the 4 substantive options
        // short-circuits cleanly to `access: "none"`.
        let (none_reply, none_prov) =
            try_judge_ingest_access(&access_judge("receipt", 0.92, 0.05), &payload)
                .await
                .unwrap()
                .expect("none short-circuit");
        assert_eq!(
            none_reply,
            json!({ "access": "none", "anchors": [], "date_quote": null })
        );
        assert_eq!(none_prov.route, "judge_ingest_access_none");

        let exp_reply = try_judge_ingest_access(&access_judge("experienced", 0.92, 0.95), &payload)
            .await
            .unwrap();
        assert!(
            exp_reply.is_none(),
            "non-none access must escalate for verbatim anchors"
        );

        let uncertain_comp =
            try_judge_ingest_access(&access_judge("experienced", 0.92, 0.50), &payload)
                .await
                .unwrap();
        assert!(
            uncertain_comp.is_none(),
            "uncertain companion noul must escalate to Reasoner"
        );
    }
}
