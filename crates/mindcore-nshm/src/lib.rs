//! The `mindcore` Native Shell module: one authenticated client over one
//! authority root, and the independent Mind handles it opens.
//!
//! Every exported method is fallible and answers a typed value, so a consumer
//! awaits it directly and reads refusals through `MindcoreClient.parseRefusal`
//! instead of guessing at an untyped `catch`.

use nsh_core::element::{Registry, native_module};

#[cfg(feature = "deliberation")]
mod deliberate;
mod error;
mod production;
mod reads;
mod reasoner;
mod services;
mod types;
mod write;

#[cfg(feature = "deliberation")]
pub use deliberate::{
    DeliberateEvidenceInput, DeliberateInput, DeliberateOutcomeKind, DeliberateOutcomeView,
};
pub use error::{MindcoreRefusal, RefusalProbe, SpokeRejectCode};
pub use production::{
    AdmittedDocument, DocumentImportRequest, DocumentImportResult, DocumentProgress,
    DocumentProgressState, IngestAnswerInput, IngestRole, IngestRunSummary, IngestStatusView,
    IngestStep, IngestStepKind, PassageRequest, PassageView, ProductionKind, ProductionStateView,
    ProfileInput, ProfileView, RoleReply, RoleReplyKind, RoleRequest, RunContributions,
    SourceDocumentInput, SourceDocumentView, SourceIdentity, SourceIdentityQuery, SourcePin,
    StartIngestRequest,
};
pub use reads::{
    AssembleMindFrameInput, CandidateStatusKind, CandidatesListInput, ChannelReadinessKind,
    CognitionView, ContextPackView, EvidenceRef, FrameCompletenessFlagsView,
    FrameEmbeddingIdentity, FrameProcedureHandleView, FrameProcedureView, FrameRetrievalInput,
    FrameRuleView, FrameTokenMeterView, FrameVectorQuery, KnowledgeEntryPageView,
    KnowledgeEntryView, KnowledgeHistoryChainView, KnowledgeHistoryNodeView,
    KnowledgeListPageOptions, KnowledgeReadPlan, KnowledgeRetiredEntryView,
    KnowledgeRetiredPageView, MemoryCandidateView, MemoryCandidatesPageView, MemoryRecallPageView,
    MemoryRecordView, MemoryRecordsPageView, MindFrameView, RecallContextInput, RecallInput,
    RecordsListInput, ReindexVectorsReportView, RetrievalReadinessView, SearchHitView,
};
pub use reasoner::{
    AbsorbAnswerInput, AbsorbPendingStep, AbsorbStep, ConsolidateAnswerInput, ConsolidateStep,
    ReasonerStepKind, ReasonerStepRequest,
};
#[cfg(feature = "deliberation")]
pub use reasoner::{DeliberateAnswerInput, DeliberateStep};
pub use types::{
    AccessModeKind, AdoptionRouteOptions, CognitiveTaskKind, CreateMindOptions, MindHandle,
    MindInfo, MindStatusKind, MindcoreClient, OpenClientOptions, OpenModeKind,
    PromptExtensionInput, SettlementPolicyKind,
};
pub use write::{
    AbsorbCandidateView, AbsorbEscalationView, AbsorbPendingInput, AbsorbPendingItemView,
    AbsorbPendingReportView, AbsorbWriteRequest, AbsorbWriteResult, AdoptWriteRequest,
    AdoptWriteResult, CaptureWriteRequest, CaptureWriteResult, CognitionAppendInput,
    CognitionAppendResultView, ConsolidateEscalationView, ConsolidateInput,
    ConsolidateItemOutcomeView, ConsolidateReportView, ConsolidateTargetKind,
    DeleteRecordWriteRequest, DeleteRecordWriteResult, DocumentWriteRequest, EnsureSubjectInput,
    GrantIssueInput, GrantIssueResult, GrantRevokeInput, GrantRevokeResult, GrantView,
    GrantsListInput, GrantsListResult, KnowledgePutCarrierWriteRequest, KnowledgePutWriteRequest,
    KnowledgePutWriteResult, KnowledgeRetireWriteResult, KnowledgeRevokeWriteRequest,
    KnowledgeSupersedeWriteRequest, MindEscalationView, RecordWriteReceipt, ReviewWriteRequest,
    ReviewWriteResult, SubjectInfo, UpdateRecordWriteRequest, UpdateRecordWriteResult,
    WriteLintInput, WriteLintKind, WriteLintReportView, WriteLintViolationView, WriteOperationKind,
    WriteProvenance, WriteReceipt, WriteReceiptQuery, WriteReceiptState, WriteTargetOutcome,
};

/// `native` registers the module's classes: the single entry `"mindcore"`.
#[native_module("mindcore")]
fn native(registry: &mut Registry) {
    registry.class::<MindcoreClient>().class::<MindHandle>();
}
