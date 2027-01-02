//! `mindcore-spi` — the MIND ladder contract crate.
//!
//! Host-facing capability and workflow contracts for embedding, structured
//! reasoning, settlement policy and domain lenses, pinned to the published
//! SPOKE DTOs. This crate depends on the SPOKE base crates, the storage-agnostic
//! `mindcore-base` domain core, and serde/async infrastructure: no `mindcore-*` storage crate,
//! no Nexus, no network or model SDK enters the contract surface.
//!
//! [`SpiMindWorkflows`] implements `recall_context`, `absorb`, `consolidate`
//! and `deliberate` over a DTO-only [`WorkflowBinding`].
//! [`PromptReasoner`] is the only included capability bridge: it adapts a
//! text-prompt executor closure (the Nexus `PromptExecutor` seam, bound by the
//! caller) to [`Reasoner`].

pub mod adoption;
pub mod drain;
pub mod frame;
pub mod frame_binding;
pub mod host;
pub mod judge;
#[cfg(feature = "deliberation")]
pub mod judgment;
pub mod knowledge;
pub mod prompts;
pub mod retrieval;
pub mod routing;
pub mod workflows;

pub use adoption::{
    adopt_knowledge_entry, adopt_knowledge_entry_typed, AdoptionDestinationPort, AdoptionOutcome,
};
pub use drain::{MutatingWorkRegistry, WorkerRegistration};
pub use frame::{FrameDeps, FrameRequest, MindFrame, RetrievalMod};
pub use host::{
    off_caller, off_caller_guarded, off_caller_owned, Blocking, BlockingJoin, BlockingOutcome,
    Cancelled, Completion, DeadlineTimer, HostServices, Timer,
};
pub use judge::{
    builtin_judge_absorb_modules, builtin_judge_consolidate_modules,
    builtin_judge_ingest_access_modules, builtin_judge_ingest_review_modules, check_redlines,
    choice_confidence, compose_absorb_judge_criteria, compose_consolidate_judge_criteria,
    compose_ingest_access_judge_criteria, compose_ingest_review_judge_criteria,
    evaluate_absorb_judge, evaluate_choice_gate, evaluate_consolidate_judge,
    evaluate_ingest_access_judge, evaluate_ingest_review_judge, evaluate_noul_band,
    evaluate_score_gate, is_score_bimodal, noul_confidence, score_confidence, score_tail_mass,
    validate_judge_extensions, validate_judge_response, AbsorbJudgeOutcome, ChoiceGate,
    ComposedJudgeCriteria, ConsolidateJudgeOutcome, IngestAccessJudgeOutcome,
    IngestReviewJudgeOutcome, Judge, JudgeAnswer, JudgeAsset, JudgeBand, JudgeBoxBounds,
    JudgeContractLayer, JudgeCriteriaModule, JudgeProvenance, JudgeQuestion, JudgeRequest,
    JudgeResponse, JudgeRule, JudgeThresholds, JudgeUsage, NoulCriteria, ScoreGate,
    SystemOneJsonJudge, ABSORB_L2_CROSS_SCOPE_REDLINE, ABSORB_L2_SECRET_REDLINE,
    ABSORB_Q_CONTRADICTS, ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT, ABSORB_Q_MULTI_FACT,
    ABSORB_Q_NOISE, ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES,
    CONSOLIDATE_L2_SPEC_ECHO_REDLINE, CONSOLIDATE_Q_CONTRADICTION, CONSOLIDATE_Q_DURABLE_PATTERN,
    CONSOLIDATE_Q_POLICY_REDLINE, CONSOLIDATE_Q_STALE_KNOWLEDGE,
    INGEST_ACCESS_L2_AMBIGUITY_REDLINE, INGEST_ACCESS_Q_COMPANION, INGEST_ACCESS_Q_KIND,
    INGEST_ACCESS_Q_PROMPT_INJECTION, INGEST_REVIEW_L2_UNGROUNDED_REDLINE,
    INGEST_REVIEW_Q_CONTRADICTS, INGEST_REVIEW_Q_NEEDS_REVISION, INGEST_REVIEW_Q_PROMPT_INJECTION,
    INGEST_REVIEW_Q_SUPPORTED, JUDGE_ABSORB_METHODOLOGY, JUDGE_CONSOLIDATE_METHODOLOGY,
    JUDGE_INGEST_ACCESS_METHODOLOGY, JUDGE_INGEST_REVIEW_METHODOLOGY, MAX_CHOICE_OPTIONS,
    MAX_SCORE_LEVELS,
};
pub use knowledge::{
    AdmittedReadBinding, AnchoredEntry, AttemptCredential, BatchCredential, BatchOutcome,
    ChangeEntry, CommitRef, Compilation, Compiler, CurrentView, DocumentDiff, DocumentHead,
    DocumentRef, DocumentStore, DocumentVersion, Finding, HydratedSpan, KnowledgeError,
    LineageBinding, LineageKind, LineageRecord, MetadataCard, PublishOutcome, ReadAdmission,
    ReadBinding, ReadCapabilities, ReadScope, ReadTarget, SearchHit, Section, SectionHandle,
    StageRequest, StagedCandidate, StagingCredential, StoreCapabilities, UnpublishedReason,
    Violation,
};
pub use mindcore_base::knowledge::AdoptionWritePort;
pub use prompts::{
    builtin_absorb_modules, builtin_consolidate_modules, compose_absorb_prompt,
    compose_consolidate_prompt, compose_deliberate_prompt, AbsorbPromptComposer, ComposedPrompt,
    PromptExtension, PromptLayer, PromptModule, CONSOLIDATE_METHODOLOGY, DELIBERATE_METHODOLOGY,
    MEMORY_PROMOTE_METHODOLOGY,
};
pub use retrieval::{
    ChannelReadiness, RetrievalCandidate, RetrievalChannel, RetrievalInput, RetrievalReadiness,
    RetrievalResponse, RuleHead, RuleSuppression, RuleVersionFence, Suppression, VectorQuery,
    VisibleSet,
};
pub use routing::{
    contract_digest, decision_schema, validate_recall_decision, ActiveRecallDecision,
    ActiveRecallRouter, CodecRefusal, DecisionRefusal, Delivered, EnvelopeGroup, EnvelopeItem,
    EphemeralShortIdCodec, Epistemic, HostSelection, RecallEnvelope, RecallEnvelopeRequest,
    RecallGroup, RecallRecord, RecallSelectionBudget, Route, RouteDegrade, RouteGroupKind,
    RouteRecallRequest, RoutedPack, RouterCapabilities, RouterIdentity, RoutingPrompt, Selection,
    ShortIdEntry, ShortIdTable, CONTRACT_DIGEST, DECISION_SCHEMA_TEMPLATE, DIRECTIVE_GRAMMAR,
    PROMPT_SKELETON, VALIDATOR_VERSION,
};
pub use workflows::{
    pack_knowledge, page_fact, snapshot_fact, AbsorbSnapshot, CandidateLifecycle, CaptureOutcome,
    CapturedCandidate, CitedRecord, KnowledgePack, KnowledgePin, KnowledgeReadPlan, PageFact,
    PageVector, PageVectors, RecallSnapshot, RecordFill, SettledRecord, SettledRevision,
    SnapshotFact, SpiMindWorkflows, WorkflowBinding,
};
#[cfg(feature = "deliberation")]
pub use workflows::{CognitionCommit, CognitionReceipt, DeliberateSnapshot};

use std::future::Future;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use spoke_operations::SpokeReject;
#[cfg(feature = "deliberation")]
use spoke_operations::SpokeRejectCode;
#[cfg(feature = "deliberation")]
use spoke_schemas::data::cognition::{CognitionReference, CognitionTarget};
use spoke_schemas::ops::memory_candidates_review_request::Decision;
#[cfg(feature = "deliberation")]
use spoke_schemas::Judgment;
use spoke_schemas::{
    CognitionRecord, KnowledgeEntry, MemoryCandidate, MemoryCaptureRequest, MemoryRecallRequest,
    MemoryRecordsUpdateRequest, Principal, RetainedRecord,
};

/// Everything a capability call or workflow can surface, in typed form.
///
/// [`SpiError::Settlement`] preserves the structured [`SpokeReject`] —
/// including its retry details — so revision and outcome-uncertain refusals
/// never collapse into provider failures.
///
/// `OD-002` `#[non_exhaustive]` evaluation: kept exhaustive in `0.x` so callers
/// explicitly handle every typed error variant (including [`Self::JudgeUnavailable`],
/// [`Self::JudgeFailed`], and [`Self::InvalidJudgeOutput`]) rather than silently
/// folding them into a wildcard arm. By contrast, [`JudgeQuestion`] and
/// [`JudgeAnswer`] carry `#[non_exhaustive]` for wire-primitive extensibility.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum SpiError {
    /// No embedder was injected, or the embedder declared no serving identity.
    #[error("embeddings are unavailable")]
    EmbeddingsUnavailable,
    /// The embedding provider failed.
    #[error("embedding failed: {0}")]
    EmbeddingFailed(String),
    /// No reasoner was injected where one is required.
    #[error("reasoner is unavailable")]
    ReasonerUnavailable,
    /// No router was injected where a route is required.
    #[error("router is unavailable")]
    RouterUnavailable,
    /// The prompt transport or provider refused; never a partial success.
    #[error("reasoner failed: {0}")]
    ReasonerFailed(String),
    /// The reasoner returned text that is not complete valid JSON.
    #[error("invalid reasoner output: {0}")]
    InvalidReasonerOutput(String),
    /// No judge was injected where one is required.
    #[error("judge is unavailable")]
    JudgeUnavailable,
    /// The judge transport or provider refused; never coerced to `"no"` or `drop`.
    #[error("judge failed: {0}")]
    JudgeFailed(String),
    /// The judge returned JSON that failed strict schema or probability validation.
    #[error("invalid judge output: {0}")]
    InvalidJudgeOutput(String),
    /// Caller input failed contract validation.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// The policy hook rejected the settlement draft.
    #[error("policy rejected settlement: {0}")]
    PolicyRejected(String),
    /// A SPOKE write was rejected; the typed reject travels unchanged.
    #[error("settlement rejected ({code}): {message}", code = .0.code, message = .0.message)]
    Settlement(SpokeReject),
    /// The caller's deadline elapsed before a workflow finished.
    #[error("deadline exceeded")]
    DeadlineExceeded,
}

/// Stable identity of the model behind an [`Embedder`].
///
/// Equality covers all four fields, including `model_version` and the declared
/// `dim`. A serving identity has nonempty identifiers/version and a positive
/// dimension; vectors returned by `embed_batch` preserve batch order and
/// count and each has length `dim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddingIdentity {
    /// Provider namespace (e.g. an ACP host or vendor id).
    pub provider_id: String,
    /// Model identifier as served by the provider.
    pub model_id: String,
    /// Model version pin; two builds of the same model differ here.
    pub model_version: String,
    /// Declared vector dimension.
    pub dim: usize,
}

/// Embedding capability. Object-safe; hosts pass `&dyn Embedder`.
///
/// `identity()` returns `None` when the provider cannot name a stable
/// serving identity — the caller must not assume dimension or provenance.
#[async_trait]
pub trait Embedder: Send + Sync {
    /// The serving identity of this embedder, when stable and known.
    fn identity(&self) -> Option<&EmbeddingIdentity>;

    /// Embed a batch of texts, preserving input order and count.
    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError>;
}

/// Explicitly empty embedder: every call reports unavailability.
///
/// `identity()` returns `None` rather than a fake zero-dimensional identity,
/// so callers cannot mistake the absence of embeddings for a real model.
#[derive(Debug, Clone, Copy)]
pub struct NoEmbeddings;

#[async_trait]
impl Embedder for NoEmbeddings {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        None
    }

    async fn embed_batch(&self, _texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        Err(SpiError::EmbeddingsUnavailable)
    }
}

/// The cognitive task a structured reasoning request serves.
///
/// Serialized snake_case in the wire envelope built by [`PromptReasoner`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CognitiveTaskKind {
    /// Salience classification and decision proposal for captured candidates.
    Absorb,
    /// Verdict synthesis over supplied evidence toward a cognition record.
    Deliberate,
    /// Cross-layer consolidation from Memory records into Knowledge and Cognition.
    Consolidate,
    /// Reordering an authorized candidate set for recall.
    Rerank,
    /// Selecting which authorized memory items the main model is shown for the
    /// current turn: hints only, decided by the frozen routing contract.
    Route,
    /// Extracting anchored claims from one admitted source chunk under the
    /// run's methodology.
    IngestExtract,
    /// Deciding each extracted claim of one chunk: accept, reject or revise
    /// within that chunk.
    IngestReview,
}

/// One structured reasoning request. All content is already authorized —
/// the reasoner never widens the payload.
#[derive(Debug, Clone, Copy)]
pub struct StructuredReasonRequest<'a> {
    /// Which workflow leg produced this request.
    pub task_kind: CognitiveTaskKind,
    /// The fixed system prompt of the calling workflow; a lens may contribute
    /// declarative fragments to it but never replaces the skeleton.
    pub system_prompt: &'a str,
    /// The authorized user payload, passed through as a JSON string.
    pub user_payload: &'a str,
    /// The output schema the returned JSON must satisfy; the workflow
    /// validates it and all evidence/record IDs itself — the reasoner
    /// only parses.
    pub output_schema: &'a Value,
}

/// Structured-reasoning capability. Object-safe; hosts pass `&dyn Reasoner`.
#[async_trait]
pub trait Reasoner: Send + Sync {
    /// Produce one complete JSON value for `request`, or fail.
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError>;
}

/// [`Reasoner`] over a text-prompt executor closure.
///
/// The closure bridges this crate to a host's prompt plane without importing
/// it: Nexus binds `PromptExecutor::execute(PromptRequest)` — supplying its
/// own run/task/role, cancellation and `ToolPolicy::DenyAll` — maps a
/// transport refusal to [`SpiError::ReasonerFailed`] and returns
/// `PromptResult.full_text` on success. All prompt/provider calls made
/// through this bridge run outside a transaction.
pub struct PromptReasoner<F>(F);

impl<F> PromptReasoner<F> {
    /// Wrap an executor closure `Fn(prompt) -> Result<full_text, SpiError>`.
    pub fn new(execute: F) -> Self {
        Self(execute)
    }
}

#[async_trait]
impl<F, Fut> Reasoner for PromptReasoner<F>
where
    F: Fn(String) -> Fut + Send + Sync,
    Fut: Future<Output = Result<String, SpiError>> + Send,
{
    /// Render the system prompt followed by a JSON envelope and make exactly
    /// one prompt call. The complete returned text must parse as JSON;
    /// malformed text is [`SpiError::InvalidReasonerOutput`] — no prose
    /// stripping, retry, or partial success.
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let envelope = json!({
            "task_kind": request.task_kind,
            "user_payload": request.user_payload,
            "output_schema": request.output_schema,
        });
        let prompt = format!(
            "{system}\n\n```json\n{envelope}\n```",
            system = request.system_prompt,
            envelope = serde_json::to_string(&envelope)
                .map_err(|e| SpiError::InvalidInput(e.to_string()))?,
        );
        let text = (self.0)(prompt).await?;
        serde_json::from_str(&text).map_err(|e| SpiError::InvalidReasonerOutput(e.to_string()))
    }
}

/// One settlement awaiting policy evaluation, borrowed from the workflow.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum SettlementDraft<'a> {
    /// An existing pending candidate with the decision the workflow proposes
    /// to submit to `memory.candidates.review`.
    CandidateReview {
        /// The captured pending candidate.
        candidate: &'a MemoryCandidate,
        /// The proposed review decision.
        proposed: &'a Decision,
    },
    /// A pending candidate that would replace one record's content in place.
    /// The wire review decision has no update action, so the workflow
    /// composes `memory.records.update` with `memory.candidates.dismiss`.
    CandidateUpdate {
        /// The captured pending candidate.
        candidate: &'a MemoryCandidate,
        /// The typed update the draft would submit.
        proposed: &'a MemoryRecordsUpdateRequest,
    },
    /// A proposed cognition record; review returns a proposal without
    /// claiming persistence.
    Cognition {
        /// The cognition record under review.
        proposed: &'a CognitionRecord,
    },
    /// A validated consolidation decision over the prompted snapshot.
    ConsolidateKnowledge {
        /// The distilled knowledge entry the workflow would settle.
        proposed: &'a KnowledgeEntry,
    },
    /// A proposed cognition record synthesized by consolidation.
    ConsolidateCognition {
        /// The cognition record the workflow would append.
        proposed: &'a CognitionRecord,
    },
}

/// The policy verdict for a [`SettlementDraft`].
///
/// For a pending candidate: [`AutoSettle`] submits the proposed typed
/// decision to `memory.candidates.review`; [`RequireHumanReview`] leaves the
/// candidate `pending` with no review write; [`Reject`] submits the same
/// review operation with `action: "drop"` and the reason as rationale.
/// Settle/drop still require current grants, CAS and a receipt on the
/// caller's transaction, and revalidate every record the decision cited —
/// refusals propagate, never a second write route.
/// For a candidate update draft, [`AutoSettle`] composes
/// `memory.records.update` with `memory.candidates.dismiss`; the other two
/// verdicts resolve exactly as they do for a review draft.
/// For a cognition draft, rejection surfaces as [`SpiError::PolicyRejected`].
/// For a consolidation draft, [`AutoSettle`] returns the validated proposal,
/// [`RequireHumanReview`] converts it into a structured escalation, and
/// [`Reject`] surfaces as [`SpiError::PolicyRejected`].
///
/// [`AutoSettle`]: Self::AutoSettle
/// [`RequireHumanReview`]: Self::RequireHumanReview
/// [`Reject`]: Self::Reject
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyDecision {
    /// Submit the proposed settlement now.
    AutoSettle,
    /// Leave the draft unsettled for a human decision.
    RequireHumanReview {
        /// Why an automatic grant was not made.
        reason: String,
    },
    /// Drop the proposal, with the recorded rationale.
    Reject {
        /// Why the draft must not settle.
        reason: String,
    },
}

/// Settlement policy hook. Object-safe; hosts pass `&dyn PolicyHook`.
#[async_trait]
pub trait PolicyHook: Send + Sync {
    /// Evaluate one settlement draft.
    async fn evaluate_settlement(
        &self,
        draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError>;
}

/// Default autonomous settlement policy used when no hook is injected.
///
/// Returns [`PolicyDecision::AutoSettle`] for every validated draft: schema,
/// citation, and [`DomainLens::validate_proposal`] checks still run before
/// policy, and storage writes still enforce live grants, CAS, and receipts.
#[derive(Debug, Clone, Copy, Default)]
pub struct BoundedAutoPolicy;

#[async_trait]
impl PolicyHook for BoundedAutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

/// Conservative policy that holds every settlement draft for human review.
#[derive(Debug, Clone, Copy, Default)]
pub struct HumanReviewPolicy;

#[async_trait]
impl PolicyHook for HumanReviewPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::RequireHumanReview {
            reason: "human review policy holds every settlement for human review".to_string(),
        })
    }
}

/// Conservative legacy default policy retained for `0.x` compatibility.
///
/// Delegates every draft to [`HumanReviewPolicy`]. Note that
/// [`SpiMindWorkflows`] now defaults to [`BoundedAutoPolicy`] when
/// [`MindCapabilities::policy_hook`] is `None`; inject [`HumanReviewPolicy`]
/// or `DefaultPolicy` explicitly to hold every settlement for human review.
#[derive(Debug, Clone, Copy)]
pub struct DefaultPolicy;

#[async_trait]
impl PolicyHook for DefaultPolicy {
    async fn evaluate_settlement(
        &self,
        draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        HumanReviewPolicy.evaluate_settlement(draft).await
    }
}

/// Declarative prompt fragments a domain lens contributes to one task kind.
///
/// Fragments are text only: no database handle, no unfiltered evidence, and
/// they cannot replace the fixed prompt skeleton, the output schema,
/// evidence validation or authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LensOutput<'a> {
    /// Persona and stance framing for the task.
    pub persona_and_stance: &'a str,
    /// What makes an item salient for this domain.
    pub salience_criteria: &'a str,
    /// The evidence standard claims must meet.
    pub evidence_bar: &'a str,
    /// Hard refusal lines the domain imposes.
    pub redlines: &'a [&'a str],
}

/// The structured recommendation of one deliberation verdict, separated from
/// its descriptive prose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recommendation {
    /// The verdict records nothing.
    None,
    /// The verdict promotes one record whose `target_kind` names what it
    /// promotes (for example an observation, a belief or an ADR).
    Promote {
        /// What the promoted record is, in the lens's own vocabulary.
        target_kind: String,
    },
}

/// One proposal a workflow validated against its authorized snapshot, handed
/// to [`DomainLens::validate_proposal`] before policy or any write.
///
/// It carries what the workflow would settle — never raw reasoner text, a
/// storage handle or an unfiltered evidence set. Every id it cites already
/// passed the workflow's reference check against the admitted snapshot.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum ProposalDraft<'a> {
    /// One validated absorb decision over the prompted record page.
    Absorb {
        /// The decision: `promote`, `update`, `fragment`, `drop`, `dismiss`, or `escalate`.
        action: &'a str,
        /// The record an `update` decision replaces.
        target_record_id: Option<&'a str>,
        /// The validated rationale; `Some` for `drop`, `dismiss`, or `escalate`,
        /// so a lens can key a redline on what the decision claims.
        rationale: Option<&'a str>,
        /// The page ids the decision cites.
        cited_ids: &'a [&'a str],
    },
    /// One validated deliberation verdict.
    Cognition {
        /// The structured recommendation.
        recommendation: &'a Recommendation,
        /// The stamped record a promotion would append; `None` when the
        /// recommendation is [`Recommendation::None`].
        record: Option<&'a CognitionRecord>,
        /// The supplied evidence ids and visible record ids the verdict cites.
        cited_ids: &'a [&'a str],
    },
    /// One validated consolidation item over the prompted snapshot.
    Consolidate {
        /// The decision: `distill_knowledge`, `append_cognition`, `escalate`, or `no_change`.
        action: &'a str,
        /// The validated rationale; `Some` for `escalate`, so a lens can key a redline on it.
        rationale: Option<&'a str>,
        /// The live Knowledge entry a distillation would supersede, when named.
        supersedes_entry_id: Option<&'a str>,
        /// The admitted evidence ids the item cites.
        cited_ids: &'a [&'a str],
        /// The stamped Knowledge entry a distillation would settle.
        entry: Option<&'a KnowledgeEntry>,
        /// The reasoner-provided cognition record an append would settle.
        record: Option<&'a CognitionRecord>,
    },
}

/// Domain lens: declarative prompt fragments keyed by task kind.
///
/// `None` in place of a lens means the fixed skeleton alone is used.
/// Synchronous and pure — a lens has no capability surface of its own.
pub trait DomainLens: Send + Sync {
    /// Fragments for one cognitive task kind.
    fn describe(&self, task_kind: CognitiveTaskKind) -> LensOutput<'_>;

    /// Refuse a proposal this domain will not settle, or accept it.
    ///
    /// Runs after the workflow's schema and reference validation and before
    /// the policy hook or any write, in both `absorb` and `deliberate`. A
    /// refusal surfaces as [`SpiError::PolicyRejected`] and settles nothing;
    /// `admitted` is the exact reference set the snapshot authorized.
    fn validate_proposal(&self, draft: &ProposalDraft<'_>, admitted: &[&str])
        -> Result<(), String>;
}

/// Capabilities injected into one workflow call.
///
/// An absent embedder or [`SpiError::EmbeddingsUnavailable`] selects lexical
/// recall; other provider errors are never silently downgraded. `absorb`
/// without a reasoner keeps the deterministic classifier path; `deliberate`
/// and `consolidate` without one return [`SpiError::ReasonerUnavailable`].
/// An absent embedder or [`SpiError::EmbeddingsUnavailable`] selects lexical
/// clustering for `consolidate`. `services` is the
/// host's own timer and worker seam: it is passed in, never looked up, so one
/// call never mixes two hosts' execution ownership.
///
/// `OD-002` `#[non_exhaustive]` evaluation: kept constructible directly in the
/// `0.x` minor bump so existing callers keep exhaustive compile-time checks for
/// newly added first-class capabilities (`judge`); [`JudgeQuestion`] and
/// [`JudgeAnswer`] are `#[non_exhaustive]` for wire-primitive extensibility.
pub struct MindCapabilities<'a> {
    /// Embedding capability, when the host provides one.
    pub embedder: Option<&'a dyn Embedder>,
    /// Structured-reasoning capability, when the host provides one.
    pub reasoner: Option<&'a dyn Reasoner>,
    /// System One decision-model capability, when the host provides one.
    pub judge: Option<&'a dyn Judge>,
    /// Active-recall routing capability, when the host provides one. No
    /// default installs a router.
    pub router: Option<&'a dyn ActiveRecallRouter>,
    /// Settlement policy hook; [`BoundedAutoPolicy`] when `None`.
    pub policy_hook: Option<&'a dyn PolicyHook>,
    /// Optional Layer 3 prompt extensions validated and appended after built-in
    /// methodology modules on `absorb` and `deliberate`.
    pub prompt_extensions: &'a [PromptExtension],
    /// The host's timer and blocking seams, composed at the host boundary.
    pub services: &'a HostServices,
}

/// An authorized context pack for one recall.
#[derive(Debug, Clone)]
pub struct ContextPack {
    /// Records admitted to the context, with source/revision data.
    pub records: Vec<RetainedRecord>,
    /// Knowledge projections admitted to the context.
    pub knowledge: Vec<KnowledgeEntry>,
    /// Tokens spent packing this response. `max_tokens` caps packing
    /// separately from the SPOKE recall wire-byte budget.
    pub tokens_used: usize,
}

/// The outcome of one candidate through `absorb`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AbsorbCandidateOutcome {
    /// The candidate settled; `record_ids` are the records it produced.
    Settled {
        /// The reviewed candidate id.
        candidate_id: String,
        /// Record ids created or updated by the settlement.
        record_ids: Vec<String>,
    },
    /// The candidate remains pending for review.
    Pending {
        /// The pending candidate id.
        candidate_id: String,
    },
    /// The candidate was dropped.
    Dropped {
        /// The dropped candidate id.
        candidate_id: String,
    },
}

/// Structured escalation detail produced when an `absorb` decision selects
/// `escalate` instead of settling or dropping a candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AbsorbEscalation {
    /// The pending candidate id requiring human attention.
    pub candidate_id: String,
    /// Explanation of the contradiction, ambiguity, or redline conflict.
    pub rationale: String,
    /// Record ids from the prompted evidence page cited by the escalation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cited_record_ids: Vec<String>,
}

/// Request to sweep and absorb already-pending candidates for one subject.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsorbPendingRequest<'a> {
    /// Subject whose pending candidates will be listed and evaluated.
    pub subject_id: &'a str,
    /// Optional capture/source context filter passed to the binding.
    pub context: Option<&'a str>,
    /// Maximum number of pending candidates to process (`1..=256`).
    pub max_candidates: usize,
    /// Base idempotency key used to derive deterministic per-candidate leg keys.
    pub idempotency_key: &'a str,
    /// Opaque keyset cursor from a previous report's `next_cursor`.
    pub cursor: Option<&'a str>,
    /// Skip pending candidates that already hold a durable escalation marker.
    pub skip_escalated: bool,
}

/// Outcome of one pending candidate processed by [`SpiMindWorkflows::absorb_pending`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsorbPendingItem {
    /// The candidate id that was processed.
    pub candidate_id: String,
    /// The resulting absorb outcome.
    pub outcome: AbsorbCandidateOutcome,
    /// Present when the reasoner returned `escalate`.
    pub escalation: Option<AbsorbEscalation>,
}

/// Summary returned by [`SpiMindWorkflows::absorb_pending`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AbsorbPendingReport {
    /// Outcomes for each pending candidate processed in order.
    pub items: Vec<AbsorbPendingItem>,
    /// Whether additional pending candidates remain beyond `max_candidates`.
    pub has_more: bool,
    /// Opaque keyset cursor for the next page, when `has_more` is set.
    pub next_cursor: Option<String>,
}

/// Which cross-layer targets an explicit consolidation call may write to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConsolidateTarget {
    /// Distill Memory records into Knowledge entries.
    Knowledge,
    /// Synthesize Memory and Knowledge into Cognition records.
    Cognition,
    /// Both Knowledge and Cognition.
    Both,
}

/// One explicit consolidation request over a subject's live Memory records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsolidateRequest<'a> {
    /// Subject whose live Memory records are consolidated.
    pub subject_id: &'a str,
    /// Optional capture/source context filter passed to the binding.
    pub context: Option<&'a str>,
    /// Maximum number of records to read (`1..=256`).
    pub max_records: usize,
    /// Which layers this call may write to.
    pub target: ConsolidateTarget,
    /// Caller-supplied idempotency key for the whole call.
    pub idempotency_key: &'a str,
    /// Opaque keyset cursor from a previous report's `next_cursor`.
    pub cursor: Option<&'a str>,
}

/// Structured escalation detail produced when consolidation cannot settle an item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidateEscalation {
    /// Explanation of the ambiguity, contradiction, or redline conflict.
    pub rationale: String,
    /// Admitted evidence ids cited by the escalation.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cited_ids: Vec<String>,
    /// The action that could not settle, when policy held it for review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_action: Option<String>,
    /// The held write proposal draft, when policy held a settlement for review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_draft: Option<Value>,
}

/// One item outcome in a [`ConsolidateReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ConsolidateItemOutcome {
    /// Memory records were distilled into a new live Knowledge entry.
    KnowledgeDistilled {
        /// The distilled entry id.
        entry_id: String,
        /// The Memory record ids cited by the distillation.
        cited_record_ids: Vec<String>,
    },
    /// A stale Knowledge entry was superseded by a distilled successor.
    KnowledgeSuperseded {
        /// The successor entry id.
        entry_id: String,
        /// The retired entry id.
        superseded_entry_id: String,
        /// The Memory record ids cited by the distillation.
        cited_record_ids: Vec<String>,
    },
    /// A cognition record was appended for the subject.
    CognitionAppended {
        /// The appended record id.
        record_id: String,
        /// The evidence ids cited by the record.
        cited_ids: Vec<String>,
    },
    /// The item was held as a structured escalation.
    Escalated {
        /// The escalation detail.
        escalation: ConsolidateEscalation,
    },
    /// The item proposed no durable change.
    NoChange,
}

/// Summary returned by an explicit consolidation call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsolidateReport {
    /// Item outcomes in reasoner order.
    pub items: Vec<ConsolidateItemOutcome>,
    /// Newly settled live Knowledge entry ids.
    pub settled_knowledge_ids: Vec<String>,
    /// Knowledge entry ids retired by supersession.
    pub superseded_knowledge_ids: Vec<String>,
    /// Newly appended cognition record ids.
    pub settled_cognition_ids: Vec<String>,
    /// Structured escalations, including items held by policy.
    pub escalations: Vec<ConsolidateEscalation>,
    /// Whether more live Memory records remain beyond `max_records`.
    pub has_more: bool,
    /// Whether this call replayed an earlier recorded outcome.
    pub replayed: bool,
    /// Opaque keyset cursor for the next page, when `has_more` is set.
    pub next_cursor: Option<String>,
}

/// One authorized consolidation read: live Memory records, live Knowledge entries,
/// derived cognition and the carrier revision the snapshot served.
#[derive(Debug, Clone)]
pub struct ConsolidateSnapshot {
    /// The bounded live subject Memory records, in adapter order.
    pub records: Vec<RetainedRecord>,
    /// Live non-spec non-carrier Knowledge entries visible to consolidation.
    pub knowledge: Vec<KnowledgeEntry>,
    /// The carrier's current-view cognition records, in carrier order.
    pub cognition: Vec<Value>,
    /// A derived MindState summary, when the binding serves one.
    pub mind_state: Option<Value>,
    /// The carrier revision the read served; a settlement CAS expects it.
    pub carrier_revision: u64,
    /// Whether additional live subject records remain beyond the page.
    pub has_more: bool,
    /// The authoritative carrier holder reference, when the binding serves one.
    pub carrier_holder: Option<Value>,
}

/// One validated consolidation proposal, before any storage write.
#[derive(Debug, Clone)]
pub enum ConsolidateProposal {
    /// Distill cited Memory records into one Knowledge entry, optionally superseding a stale entry.
    DistillKnowledge {
        /// The stamped Knowledge entry to settle.
        entry: Box<KnowledgeEntry>,
        /// The Memory record ids the entry cites.
        cited_record_ids: Vec<String>,
        /// The live Knowledge entry id this entry supersedes, when named.
        supersedes_entry_id: Option<String>,
        /// The target Knowledge revision the snapshot observed, when superseding.
        expected_superseded_revision: Option<u64>,
    },
    /// Append one reasoner-provided cognition record.
    AppendCognition {
        /// The validated cognition record to append.
        record: Box<CognitionRecord>,
        /// The evidence ids the record cites.
        cited_ids: Vec<String>,
    },
    /// Hold the item as a structured escalation without writing.
    Escalated {
        /// The escalation detail.
        escalation: ConsolidateEscalation,
    },
    /// Propose no durable change.
    NoChange,
}

/// The validated plan [`SpiMindWorkflows::consolidate`] returns without writes.
#[derive(Debug, Clone)]
pub struct ConsolidatePlan {
    /// Validated proposals in reasoner order.
    pub proposals: Vec<ConsolidateProposal>,
    /// Whether more live Memory records remain beyond `max_records`.
    pub has_more: bool,
    /// The carrier revision the snapshot served; cognition settlement CAS expects it.
    pub carrier_revision: u64,
    /// Live snapshot Memory `(record_id, revision)` pairs for write-leg revalidation.
    pub record_revisions: Vec<(String, u64)>,
    /// Opaque keyset cursor for the next live Memory page, when `has_more` is set.
    pub next_cursor: Option<String>,
}

/// One piece of supplied evidence, already admitted to the caller's scope.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Evidence<'a> {
    /// Stable evidence id the workflow validates against the verdict.
    pub id: &'a str,
    /// Evidence text.
    pub text: &'a str,
}

/// One deliberation request: derive a verdict for a cognition target.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone)]
pub struct DeliberateRequest<'a> {
    /// Memory space the deliberation runs in.
    pub space_id: &'a str,
    /// Subject the cognition belongs to, or `None` for the space-level
    /// deliberation of the in-process facade: with no subject there is no
    /// memory page to read, and the grant revalidation and the unsettled-intent
    /// check move from the subject to the whole space.
    pub subject_id: Option<&'a str>,
    /// Assessment context stamped onto the record. `None` derives it from
    /// [`Self::subject_id`] when one is present; a request naming neither is
    /// `InvalidInput`. A supplied id is only validated by the record
    /// schema and never widens admission or the storage route.
    pub assessment_context_id: Option<&'a str>,
    /// The holder this verdict is attributed to.
    pub holder: &'a CognitionReference,
    /// The cognition target being assessed.
    pub target: &'a CognitionTarget,
    /// Evidence admitted for this deliberation.
    pub evidence: &'a [Evidence<'a>],
    /// Elapsed-time budget for the whole call. It bounds the reasoner and
    /// policy executions, not only the boundaries between phases: one still
    /// running at expiry is dropped and overrun surfaces
    /// [`SpiError::DeadlineExceeded`] without starting a write.
    pub timeout: std::time::Duration,
}

/// The outcome of one `deliberate` call.
///
/// Every variant carries the [`Judgment`] the workflow built and validated for
/// this attempt (`spoke-judgment`): the portable projection of the same verdict,
/// its target and its revision-pinned citations.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DeliberateOutcome {
    /// The verdict settled and a `MindState` was derived.
    Settled {
        /// The validated structured verdict.
        verdict: Value,
        /// The settled cognition record.
        record: CognitionRecord,
        /// Version of the committed source the derived `MindState` descends
        /// from.
        mind_state_version: u64,
        /// The validated `spoke-judgment` projection of this attempt.
        judgment: Judgment,
    },
    /// Policy held the verdict for human review; nothing settled.
    NeedsReview {
        /// The validated structured verdict.
        verdict: Value,
        /// The unsettled cognition record draft.
        draft: CognitionRecord,
        /// The validated `spoke-judgment` projection of this attempt.
        judgment: Judgment,
    },
    /// The verdict recommended no record, so nothing was written.
    NoChange {
        /// The validated structured verdict.
        verdict: Value,
        /// The validated `spoke-judgment` projection of this attempt.
        judgment: Judgment,
    },
}

/// The MIND workflow surface, implemented by [`SpiMindWorkflows`] over a
/// [`WorkflowBinding`]. `principal` is caller-supplied trusted context, never
/// parsed from request JSON.
#[async_trait]
pub trait MindWorkflows: Send + Sync {
    /// Pack an authorized context pack under a token budget.
    async fn recall_context(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        max_tokens: std::num::NonZeroUsize,
        caps: &MindCapabilities<'_>,
    ) -> Result<ContextPack, SpiError>;

    /// Classify and settle captured candidates.
    async fn absorb(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<Vec<AbsorbCandidateOutcome>, SpiError>;

    /// Derive a validated verdict over supplied evidence.
    #[cfg(feature = "deliberation")]
    async fn deliberate(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<DeliberateOutcome, SpiError>;

    /// [`Self::deliberate`] filing its settled outcome under `receipt_key` and its
    /// request digest in the same transaction as the cognition append. A workflow
    /// without a keyed settlement leg refuses a supplied key.
    #[cfg(feature = "deliberation")]
    async fn deliberate_with_receipt(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
        receipt_key: Option<(mindcore_base::ir::ReceiptKey, String)>,
    ) -> Result<DeliberateOutcome, SpiError> {
        if receipt_key.is_some() {
            return Err(SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::CapabilityPortMissing,
                message: "keyed deliberation is unavailable on this workflow".to_owned(),
                details: None,
            }));
        }
        self.deliberate(principal, request, lens, caps).await
    }

    /// Assemble a routed pack: the frame's substrate plus one router call over
    /// the authorized soft candidates.
    ///
    /// Without a router this refuses with [`SpiError::RouterUnavailable`] and
    /// returns no pack. A failed, overdue, unparseable or refused route, or one
    /// whose envelope cannot be brought under the router's `max_input_tokens`,
    /// answers the un-routed authorized pack with [`RoutedPack::route_degrade`]
    /// naming exactly one cause.
    async fn route_recall(
        &self,
        principal: &Principal,
        request: &RouteRecallRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<RoutedPack, SpiError>;

    /// Assemble a frame. Phase 1A requires an authenticated frame session; `deps` is retained for
    /// source compatibility and is not read. A session-less call refuses rather than assembling from
    /// caller-supplied dependencies.
    async fn assemble_mind_frame(
        &self,
        principal: &Principal,
        request: &FrameRequest<'_>,
        deps: &FrameDeps<'_>,
        now: chrono::DateTime<chrono::Utc>,
        retrieval_mod: Option<&dyn RetrievalMod>,
    ) -> Result<MindFrame, SpiError>;
}
