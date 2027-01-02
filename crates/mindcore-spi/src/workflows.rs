//! The MIND workflow engine and its one DTO-only storage seam.
//!
//! [`WorkflowBinding`] keeps storage below this crate: it runs `memory.recall`,
//! the scoped knowledge read and the capture/review/update operations on the
//! caller's own transactions and returns DTOs. [`SpiMindWorkflows`] only
//! ranks, validates and budgets that snapshot, so embedder, reasoner and
//! policy calls never run inside a transaction.

use std::collections::{HashMap, HashSet};
use std::future::{poll_fn, Future};
use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};
#[cfg(feature = "deliberation")]
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
#[cfg(feature = "deliberation")]
use chrono::{SecondsFormat, Utc};
#[cfg(feature = "deliberation")]
use mindcore_base::ir::ReceiptKey;
use mindcore_base::ir::ReviewReceiptIr;
use mindcore_base::vectors::cosine;
use serde::Serialize;
use serde_json::{json, Map, Value};
use spoke_operations::{
    jcs_sha256_hex, validate_cognition_record, SpokeReject, SpokeRejectCode, SpokeResult,
};
#[cfg(feature = "deliberation")]
use spoke_schemas::data::cognition::CognitionReference;
use spoke_schemas::data::memory_candidate::{
    ConsumedCandidate, Outcome, PendingCandidate, PlacementScope,
};
use spoke_schemas::retained_record::PlacementScope as RetainedPlacementScope;
#[cfg(feature = "deliberation")]
use spoke_schemas::Judgment;
use spoke_schemas::{
    KnowledgeEntry, MemoryCandidate, MemoryCandidatesDismissRequest, MemoryCandidatesReviewRequest,
    MemoryCaptureRequest, MemoryRecallRequest, MemoryRecordsUpdateRequest, Principal,
    RetainedRecord,
};

use crate::judge::{
    compose_absorb_judge_criteria, compose_consolidate_judge_criteria, evaluate_absorb_judge,
    evaluate_consolidate_judge, validate_judge_response, AbsorbJudgeOutcome, ComposedJudgeCriteria,
    ConsolidateJudgeOutcome, Judge, JudgeProvenance, JudgeRequest, JudgeResponse, JudgeThresholds,
};
#[cfg(feature = "deliberation")]
use crate::judgment::deliberate_judgment;
use crate::prompts::compose_absorb_prompt;
#[cfg(feature = "deliberation")]
use crate::prompts::compose_deliberate_prompt;
use crate::prompts::{compose_consolidate_prompt, CONSOLIDATE_METHODOLOGY};
use crate::CognitionRecord;
use crate::{
    AbsorbCandidateOutcome, AbsorbEscalation, AbsorbPendingItem, AbsorbPendingReport,
    AbsorbPendingRequest, BoundedAutoPolicy, CognitiveTaskKind, ConsolidateEscalation,
    ConsolidatePlan, ConsolidateProposal, ConsolidateRequest, ConsolidateSnapshot,
    ConsolidateTarget, ContextPack, DomainLens, Embedder, EmbeddingIdentity, HostServices,
    LensOutput, MindCapabilities, MindWorkflows, PolicyDecision, PolicyHook, ProposalDraft,
    Reasoner, SettlementDraft, SpiError, StructuredReasonRequest,
};
#[cfg(feature = "deliberation")]
use crate::{DeliberateOutcome, DeliberateRequest, Evidence, Recommendation};

/// BM25 term-frequency saturation and length normalisation (the standard
/// defaults; the scoring runs in memory over the bounded recall page only).
const BM25_K1: f64 = 1.2;
const BM25_B: f64 = 0.75;

/// One authorized read snapshot: the single SPOKE recall page plus the pinned
/// state of the caller's admitted knowledge set, read on one transaction.
#[derive(Debug, Clone)]
pub struct RecallSnapshot {
    /// The bounded recall page in adapter order.
    pub records: Vec<RetainedRecord>,
    /// The knowledge set's pinned snapshot; no entry is retained here.
    pub knowledge: KnowledgePin,
}

/// What a recall pin fixed about the Knowledge set, without materializing it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnowledgePin {
    /// The BLAKE3 snapshot digest's first 16 bytes, encoded as 32 lowercase hex
    /// characters — exactly the value a `kp1.` cursor carries — or `None` when
    /// this caller holds no admitted knowledge collection.
    pub snapshot_digest: Option<String>,
    /// The admitted row a supplied `kp1.` cursor named: the release packs the
    /// sequence that follows it.
    pub after_entry_id: Option<String>,
}

/// The bounded Knowledge read a recall plans: rows per page step, the
/// opaque cursor a previous page issued, and an optional byte reserve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnowledgeReadPlan {
    /// Rows per page step, `1..=512`.
    pub page_size: NonZeroUsize,
    /// The `kp1.` cursor to continue; `None` starts the sequence.
    pub cursor: Option<String>,
    /// Optional byte reserve for Knowledge when both memory and Knowledge exist.
    /// `None` uses the default 50/50 bidirectional water-filling split.
    pub knowledge_reserve: Option<usize>,
}

impl Default for KnowledgeReadPlan {
    fn default() -> Self {
        Self {
            // The collection bound every read surface shares.
            page_size: NonZeroUsize::new(512).expect("the shared page bound"),
            cursor: None,
            knowledge_reserve: None,
        }
    }
}

/// The Knowledge a release packed inside its own transaction, in collection
/// order, and the bytes it charged.
#[derive(Debug, Clone, Default)]
pub struct KnowledgePack {
    pub entries: Vec<KnowledgeEntry>,
    pub tokens_used: usize,
}

/// One record of an authorized page: its id and the revision the page served.
///
/// Two reads served the same page only when every pair matches in page order.
pub type PageFact = (String, u64);

/// The facts a released recall must still serve: the page, and the pinned
/// Knowledge snapshot digest.
pub type SnapshotFact = (Vec<PageFact>, KnowledgePin);

/// One authorized page row and the vector stored for it under one identity.
///
/// One entry per page row, so an adapter cannot misalign a vector with a record.
#[derive(Debug, Clone)]
pub struct PageVector {
    /// The page record this read served.
    pub record: RetainedRecord,
    /// The stored vector for a live record still served at this revision under
    /// this identity; `None` is a miss — no row, another revision, another
    /// dimension, a retired identity or a tombstone.
    pub vector: Option<Vec<f32>>,
}

/// One authorized page read taken for the vector cache: one entry per page row.
pub type PageVectors = Vec<PageVector>;

/// One record vector a recall or warm computed, waiting for the binding's cache
/// write.
#[derive(Debug, Clone, PartialEq)]
pub struct RecordFill {
    /// The live record the provider embedded, at the revision it was read at.
    pub record: SettledRecord,
    /// The provider vector for that record's text under the serving identity.
    pub vector: Vec<f32>,
}

/// The DTO-only storage seam of the workflow engine.
///
/// One call is one transaction over the caller's scope: `memory.recall`
/// (ACL, withholding and the SPOKE budget applied by the adapter) and the
/// scoped knowledge read, or — for absorb — the existing capture, candidate
/// read, review and record-update operations. Nothing that leaves it is
/// storage-shaped, so the workflow can call a provider between two calls and
/// revalidate afterwards.
#[async_trait]
#[allow(clippy::too_many_arguments)]
pub trait WorkflowBinding: Send + Sync {
    /// Admit a frame request before any frame dependency can be read.
    async fn admit_frame(&self, _principal: &Principal, _mind_id: &str) -> Result<(), SpiError> {
        Err(SpiError::Settlement(SpokeReject {
            code: SpokeRejectCode::CapabilityPortMissing,
            message: "frame admission is unavailable on this workflow binding".to_owned(),
            details: None,
        }))
    }

    /// Read the current authorized snapshot for `request`.
    async fn recall_snapshot(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        plan: &KnowledgeReadPlan,
    ) -> Result<RecallSnapshot, SpiError>;

    /// Read the authorized page again and, for every record it still serves
    /// live at that revision, the vector stored under `identity`.
    ///
    /// This is the snapshot that selects vector rows after a query provider
    /// call: admission and withholding are rebuilt on the same transaction, so
    /// a page that lost its grant or became withheld is a refusal, never a
    /// cache hit. `expected` is the page the caller already holds: a read that
    /// would serve any other page is refused with `REVISION_CONFLICT` before a
    /// single row is probed, so a record that moved during provider work is
    /// never read at its new revision. An absent row, another revision,
    /// another dimension or a retired identity is `None`.
    async fn recall_vectors(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: &EmbeddingIdentity,
        expected: &[PageFact],
    ) -> Result<PageVectors, SpiError>;

    /// Run the existing capture path — admission, idempotency probe and the
    /// deterministic classifier — and return the candidates it holds.
    ///
    /// `body` is the exact rendered `memory.capture` request the caller sent:
    /// the receipt key is digested over it, so the probe replays only a body a
    /// previous call committed and never one that merely decodes to the same
    /// typed request. A caller that cannot supply the original body renders
    /// `request` itself.
    ///
    /// A replay returns the ids its recorded receipt holds and reports itself,
    /// so nothing it names was captured by this call.
    async fn capture(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
    ) -> Result<CaptureOutcome, SpiError>;

    /// Persist the durable decision marker for one absorb run that left
    /// `pending_candidate_ids` pending, then return.
    ///
    /// The marker is keyed by the validated committed capture receipt of
    /// `request`: its space, subject, requester and idempotency key, with no
    /// targets and the pending ids in capture receipt order. An equal marker
    /// already present is a no-op; a mismatched or malformed one is a storage
    /// error. It records a decision, never a settlement, and a capture replay
    /// reads it to report the original `Pending` outcome instead of the
    /// candidate's later state. Only the run that made the decision writes it:
    /// a replay never calls it, so a run that failed before this write leaves
    /// its decision unrecorded and later replays project current state.
    /// Never call it for an empty set or a failed decision.
    ///
    /// `body` is the same rendered capture request `capture` probed with: the
    /// receipt looked up must be the one that call committed.
    async fn record_absorb_pending(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
    ) -> Result<(), SpiError>;

    /// Persist the durable decision marker for one absorb run that left
    /// `pending_candidate_ids` pending, optionally attaching structured
    /// [`AbsorbEscalation`] records for candidates the reasoner escalated.
    ///
    /// Default implementation delegates to [`Self::record_absorb_pending`].
    async fn record_absorb_pending_with_escalations(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        body: &Value,
        pending_candidate_ids: &[&str],
        _escalations: &[AbsorbEscalation],
    ) -> Result<(), SpiError> {
        self.record_absorb_pending(principal, request, body, pending_candidate_ids)
            .await
    }

    /// Read `candidate_id` and one bounded authorized recall page over the
    /// same subject and placement, on one transaction. The page is empty for
    /// an already-consumed candidate.
    async fn absorb_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError>;

    /// Read `candidate_id` and one bounded hybrid (vector + lexical)
    /// authorized recall page over the same subject and placement.
    ///
    /// Called outside any transaction only after the embedder produced a
    /// validated `query_vector`. Default implementation delegates to
    /// [`Self::absorb_snapshot`].
    async fn absorb_hybrid_snapshot(
        &self,
        principal: &Principal,
        space_id: &str,
        candidate_id: &str,
        _identity: &EmbeddingIdentity,
        _query_vector: &[f32],
        max_items: u64,
    ) -> Result<AbsorbSnapshot, SpiError> {
        self.absorb_snapshot(principal, space_id, candidate_id, max_items)
            .await
    }

    /// List up to `limit` pending candidate ids for `subject_id`, returning
    /// `(candidate_ids, has_more, next_cursor)`.
    ///
    /// `cursor` is the opaque keyset cursor from a previous report's `next_cursor`;
    /// `skip_escalated` skips candidates that already hold a durable escalation marker.
    ///
    /// Default implementation returns a `CapabilityPortMissing` refusal.
    #[allow(clippy::too_many_arguments)]
    async fn list_pending_candidates(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _context: Option<&str>,
        _limit: usize,
        _cursor: Option<&str>,
        _skip_escalated: bool,
    ) -> Result<(Vec<String>, bool, Option<String>), SpiError> {
        Err(SpiError::Settlement(SpokeReject {
            code: SpokeRejectCode::CapabilityPortMissing,
            message: "listing pending candidates is unavailable on this workflow binding"
                .to_owned(),
            details: None,
        }))
    }

    /// Persist a structured escalation produced during
    /// [`SpiMindWorkflows::absorb_pending`].
    ///
    /// Default implementation is a no-op returning `Ok(())`.
    async fn record_candidate_escalation(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _idempotency_key: &str,
        _escalation: &AbsorbEscalation,
    ) -> Result<(), SpiError> {
        Ok(())
    }

    /// Read a previously recorded durable escalation for
    /// `(space_id, subject_id, idempotency_key, candidate_id)`.
    ///
    /// Default implementation returns `Ok(None)`.
    async fn recorded_candidate_escalation(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _idempotency_key: &str,
        _candidate_id: &str,
    ) -> Result<Option<AbsorbEscalation>, SpiError> {
        Ok(None)
    }

    /// Persist zero-migration judge provenance metadata inside `memory_journal`.
    ///
    /// Default implementation is a no-op returning `Ok(())`.
    #[allow(clippy::too_many_arguments)]
    async fn record_judge_provenance(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _idempotency_key: &str,
        _target_id: &str,
        _provenance: &JudgeProvenance,
    ) -> Result<(), SpiError> {
        Ok(())
    }

    /// Submit one review decision over `cited`, publish its targets and settle
    /// its receipt; returns the records the review created, each with the
    /// revision the settlement committed.
    ///
    /// Every cited record is revalidated in the same staging transaction: one
    /// that changed, disappeared, became withheld or lost its admission
    /// refuses the decision before anything is staged.
    async fn review_candidate(
        &self,
        principal: &Principal,
        request: &MemoryCandidatesReviewRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError>;

    /// Stage `memory.records.update` and `memory.candidates.dismiss` in one
    /// transaction, publish both intents' targets and settle both receipts;
    /// returns the updated record with the revision the settlement committed.
    ///
    /// `cited` is revalidated in that same staging transaction first.
    async fn update_candidate(
        &self,
        principal: &Principal,
        space_id: &str,
        update: &MemoryRecordsUpdateRequest,
        dismiss: &MemoryCandidatesDismissRequest,
        cited: &[CitedRecord],
    ) -> Result<Vec<SettledRevision>, SpiError>;

    /// The record id this caller's update leg already settled under
    /// `idempotency_key`.
    ///
    /// The dismissal that consumes an updated candidate carries no record id,
    /// so a replay reads the update leg's own receipt instead.
    async fn recorded_update(
        &self,
        principal: &Principal,
        space_id: &str,
        idempotency_key: &str,
    ) -> Result<Option<String>, SpiError>;

    /// Read the live projection of one record a settlement just committed.
    ///
    /// `None` when the record is now a tombstone: there is nothing to warm. A
    /// record this caller may no longer read, or whose subject became withheld,
    /// surfaces as a refusal — the warm treats it as a miss too.
    async fn settled_record(
        &self,
        principal: &Principal,
        space_id: &str,
        record_id: &str,
    ) -> Result<Option<SettledRecord>, SpiError>;

    /// Reauthorize the released recall, store its remaining vectors and pack
    /// the Knowledge slot, all in one transaction.
    ///
    /// The read rebuilds admission and withholding and compares the page and
    /// the pinned knowledge digest to `expected`: a refusal or a moved set
    /// (`REVISION_CONFLICT`) aborts before anything is written or returned.
    /// The Knowledge sequence is streamed in bounded pages of `plan.page_size`
    /// from `expected`'s pinned row into `knowledge_budget` bytes, so a
    /// collection of any size is packed without materializing it. When there
    /// is a fill to write, the transaction takes the write reservation at
    /// begin (`BEGIN IMMEDIATE`), so no other connection can commit between
    /// that reauthorization and the write: a caller that sees `Ok` therefore
    /// releases a page whose cache write observed the same live
    /// reauthorization. A fill that no page row still serves live at its
    /// revision is skipped, and with the reservation held a cache-only storage
    /// failure is a miss rather than a refused release.
    async fn settle_recall(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        identity: Option<&EmbeddingIdentity>,
        expected: &SnapshotFact,
        fills: &[RecordFill],
        plan: &KnowledgeReadPlan,
        knowledge_budget: usize,
    ) -> Result<KnowledgePack, SpiError>;

    /// Store every warmed vector for `space_id` under `identity` on one
    /// transaction, rechecking each record's live revision and withholding.
    ///
    /// A tombstone, a moved revision or a withheld subject writes nothing, and
    /// an unreadable record refuses the leg. The commit binds every element
    /// together; the caller treats a refusal as a cache miss.
    async fn fill_record_vectors(
        &self,
        principal: &Principal,
        space_id: &str,
        identity: &EmbeddingIdentity,
        fills: &[RecordFill],
    ) -> Result<(), SpiError>;

    /// Read one consolidation snapshot: bounded live subject Memory records,
    /// live non-spec non-carrier Knowledge entries, derived cognition and the
    /// carrier revision, on one transaction.
    ///
    /// Declared without the deliberation feature gate so the CLI default
    /// feature set compiles the consolidation contract; a binding that does
    /// not serve the leg answers a `CapabilityPortMissing` refusal.
    #[allow(clippy::too_many_arguments)]
    async fn consolidate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _context: Option<&str>,
        _max_records: usize,
        _cursor: Option<&str>,
    ) -> Result<(ConsolidateSnapshot, Option<String>), SpiError> {
        Err(SpiError::Settlement(SpokeReject {
            code: SpokeRejectCode::CapabilityPortMissing,
            message: "consolidation snapshot is unavailable on this workflow binding".to_owned(),
            details: None,
        }))
    }

    /// Read the stored record vectors for the consolidation page under
    /// `identity`, one entry per `expected` page row.
    ///
    /// Declared with a refusing default for the same additive-feature reason
    /// as [`Self::consolidate_snapshot`].
    #[allow(clippy::too_many_arguments)]
    async fn consolidate_vectors(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: &str,
        _context: Option<&str>,
        _max_records: usize,
        _cursor: Option<&str>,
        _identity: &EmbeddingIdentity,
        _expected: &[PageFact],
    ) -> Result<PageVectors, SpiError> {
        Err(SpiError::Settlement(SpokeReject {
            code: SpokeRejectCode::CapabilityPortMissing,
            message: "consolidation vectors are unavailable on this workflow binding".to_owned(),
            details: None,
        }))
    }

    /// The `superseded_by` successor of a retired entry in `space_id`'s knowledge collection,
    /// or `None` when the row is missing or still live. Consolidation uses it to accept a
    /// same-key retry whose Reasoner output still names a target this key's committed leg
    /// already retired. A binding that does not serve the leg answers `Ok(None)`.
    async fn retired_knowledge_superseded_by(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _entry_id: &str,
    ) -> Result<Option<String>, SpiError> {
        Ok(None)
    }

    /// Read one deliberation snapshot: the subject's authorized memory page
    /// and the caller's admitted holder carrier, on one transaction.
    ///
    /// The holder must name the existing carrier entry of the caller's bound
    /// knowledge collection. A memory grant is not an admission to the
    /// carrier; only the binding's knowledge admission is. With no subject
    /// there is no page to read: the snapshot serves an empty memory page, and
    /// the space-level revalidation and unsettled-intent checks run in place of
    /// the subject-level pair.
    ///
    /// Declared here in every deliberation build, with a refusing default: Cargo's features are
    /// additive across dependents, so one crate's enabled feature must never leave another
    /// crate's impl incomplete, and no host has to migrate to a second trait. A binding built
    /// without the leg answers the same capability refusal as [`Self::admit_frame`].
    #[cfg(feature = "deliberation")]
    async fn deliberate_snapshot(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _max_items: u64,
    ) -> Result<DeliberateSnapshot, SpiError> {
        Err(deliberation_unavailable())
    }

    /// Append `record` to the holder carrier and persist the replacement under
    /// one caller-managed write transaction.
    ///
    /// Rechecks the caller's admission to *write* the carrier (a read grant is
    /// not one), the recall admission and the unsettled-intent withhold — over
    /// the subject when one is named, over the whole space when none is — and
    /// every cited record revision against `cited`, and refuses a carrier that
    /// no longer holds `expected_carrier_revision`. Returns the carrier
    /// revision of the derived `MindState` after a confirmed commit.
    ///
    /// An implementation must observe `deadline` itself, because the caller
    /// cannot bound the wait for its storage: while acquiring whatever the
    /// implementation writes through, and again before beginning its write
    /// transaction, an expiry answers [`SpiError::DeadlineExceeded`] and starts
    /// no write. Once that transaction has begun the deadline no longer ends
    /// it: the write's actual or uncertain outcome is preserved even when it
    /// lands after `deadline`. The wait for SQLite's own write lock inside the
    /// begin is outside the bound.
    ///
    /// Declared with a refusing default for the same additive-feature reason as
    /// [`Self::deliberate_snapshot`].
    #[cfg(feature = "deliberation")]
    async fn commit_cognition(
        &self,
        _principal: &Principal,
        _space_id: &str,
        _subject_id: Option<&str>,
        _holder: &CognitionReference,
        _expected_carrier_revision: u64,
        _record: Value,
        _cited: &[CitedRecord],
        _deadline: std::time::Instant,
    ) -> Result<u64, SpiError> {
        Err(deliberation_unavailable())
    }

    /// Append `record` and, when `receipt` is given, file the keyed receipt in the
    /// same write transaction. A receipt already committed under `receipt.key` answers
    /// its stored outcome without appending a second record.
    ///
    /// Declared with a refusing default for the same additive-feature reason as
    /// [`Self::deliberate_snapshot`].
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
        if receipt.is_some() {
            return Err(deliberation_unavailable());
        }
        self.commit_cognition(
            principal,
            space_id,
            subject_id,
            holder,
            expected_carrier_revision,
            record,
            cited,
            deadline,
        )
        .await
        .map(|mind_state_version| CognitionCommit::Committed { mind_state_version })
    }
}

/// The refusal a binding that does not serve the reasoner-driven settlement leg answers with.
#[cfg(feature = "deliberation")]
fn deliberation_unavailable() -> SpiError {
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::CapabilityPortMissing,
        message: "deliberation is unavailable on this workflow binding".to_owned(),
        details: None,
    })
}

/// The keyed receipt one settled cognition append records in its transaction.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone)]
pub struct CognitionReceipt {
    /// The receipt key the deliberation request is filed under.
    pub key: ReceiptKey,
    /// The digest of the request the receipt binds.
    pub payload_digest: String,
    /// The validated verdict of the settled attempt.
    pub verdict: Value,
    /// The settled cognition record.
    pub record: CognitionRecord,
    /// The validated judgment of the settled attempt.
    pub judgment: Judgment,
}

/// What one keyed cognition commit did.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone)]
pub enum CognitionCommit {
    /// The append committed and left the `MindState` at this version.
    Committed {
        /// Version of the committed source the derived `MindState` descends from.
        mind_state_version: u64,
    },
    /// A prior settlement under the same key already committed this outcome; nothing appended.
    Replayed(Box<DeliberateOutcome>),
}

/// One deliberation read: the subject's authorized memory page and the holder
/// carrier's current-view cognition records, read on one transaction.
#[cfg(feature = "deliberation")]
#[derive(Debug, Clone)]
pub struct DeliberateSnapshot {
    /// The bounded, ACL- and withholding-checked subject page, in adapter
    /// order.
    pub records: Vec<RetainedRecord>,
    /// The carrier's current-view cognition records, in carrier order.
    pub cognition: Vec<Value>,
    /// The carrier revision the read served; a settlement CAS expects it.
    pub carrier_revision: u64,
    /// A derived MindState summary, when the binding serves one.
    pub mind_state: Option<Value>,
}

/// One absorb read: the candidate and the bounded evidence page it was decided
/// against, from one transaction over the same subject and placement.
#[derive(Debug, Clone)]
pub struct AbsorbSnapshot {
    /// The candidate as the authorized read served it.
    pub candidate: MemoryCandidate,
    /// The bounded recall page, in adapter order.
    pub records: Vec<RetainedRecord>,
}

/// One capture call: the candidates it addresses and whether it replayed an
/// earlier capture receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureOutcome {
    /// The candidates the capture receipt holds, in receipt order.
    pub candidates: Vec<CapturedCandidate>,
    /// The capture key already held a receipt, so no candidate here is fresh.
    pub replayed: bool,
    /// The receipt the capture transaction committed, read before it committed: the answer a
    /// caller reports needs no lookup after the write is durable.
    pub receipt: ReviewReceiptIr,
}

/// One candidate a capture receipt holds, with the state a replay reports
/// instead of deciding it again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CapturedCandidate {
    /// The candidate id the capture receipt holds.
    pub candidate_id: String,
    /// A fresh capture's candidate is always pending; a replay reports the
    /// state its recorded run left.
    pub lifecycle: CandidateLifecycle,
}

/// What one candidate a capture receipt holds has become.
///
/// A replay reports `Consumed` only as the pointer to the authorized lifecycle
/// read: the projection of a consumed candidate needs the review and recall
/// grants that consumed it, so this state alone discloses nothing about it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateLifecycle {
    /// Nothing has consumed it: the receipt's own candidate, still undecided.
    Pending,
    /// The capture's own absorb run recorded `Pending` for it: a replay reports
    /// that decision, whatever state the candidate has reached since, and
    /// settles nothing.
    PendingDecision,
    /// Something consumed it; read its recorded outcome under its own grants.
    Consumed,
}

/// One record a settlement just committed: the revision and the exact live
/// text the recall path scores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledRecord {
    /// The record id the settlement named.
    pub record_id: String,
    /// The revision the settlement committed.
    pub revision: u64,
    /// The live `record_text` a warmed vector must embed.
    pub text: String,
}

/// One record a settlement just committed: the id it named and the revision it
/// left behind.
///
/// A settlement reports this pair, not only the id, so the warm can tell work
/// that is still the settled revision from work a later writer already made
/// obsolete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledRevision {
    /// The record id the settlement named.
    pub record_id: String,
    /// The revision the settlement committed for that record.
    pub revision: u64,
}

/// One record an absorb decision cited, with the revision the prompted page
/// served it at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CitedRecord {
    /// The cited record id.
    pub record_id: String,
    /// The revision the prompt page served.
    pub revision: u64,
}

/// The workflow engine over one [`WorkflowBinding`].
pub struct SpiMindWorkflows {
    binding: Box<dyn WorkflowBinding>,
    frame_session: Option<Arc<dyn crate::frame::FrameSession>>,
    /// The one recent validated query vector: replaced, never grown. A recall
    /// installs it only after it reauthorized the page, and [`Self::retire_identity`]
    /// clears it.
    query_slot: Mutex<Option<QuerySlot>>,
    /// Test-only: every query-slot lookup, so a refused read can prove it
    /// never reached the in-memory cache. In-crate tests only; production
    /// builds compile neither the counter nor its increment.
    #[cfg(test)]
    query_slot_probes: std::sync::atomic::AtomicUsize,
}

/// One validated query vector and the exact scope allowed to reuse it: another
/// principal, space, subject, query text or embedding identity is a miss.
struct QuerySlot {
    /// `(principal, space, subject, exact trimmed query)` as authorized.
    scope: (String, String, String, String),
    identity: EmbeddingIdentity,
    vector: Vec<f32>,
}

impl SpiMindWorkflows {
    /// Build the engine over `binding`.
    ///
    /// The engine owns no execution seams: every call is bounded by the
    /// [`MindCapabilities::services`] it is handed, so one call never mixes two
    /// hosts' execution ownership.
    pub fn new(binding: impl WorkflowBinding + 'static) -> Self {
        Self {
            binding: Box::new(binding),
            frame_session: None,
            query_slot: Mutex::new(None),
            #[cfg(test)]
            query_slot_probes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    /// Bind frame assembly to an authenticated session.
    pub fn with_frame_session(mut self, session: Arc<dyn crate::frame::FrameSession>) -> Self {
        self.frame_session = Some(session);
        self
    }

    /// How many recalls have looked the in-memory query slot up.
    #[cfg(test)]
    fn query_slot_probes(&self) -> usize {
        self.query_slot_probes
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The slot's query vector, only for the exact scope it was validated in.
    fn cached_query(
        &self,
        scope: &(String, String, String, String),
        identity: &EmbeddingIdentity,
    ) -> Option<Vec<f32>> {
        #[cfg(test)]
        self.query_slot_probes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let slot = self.query_slot.lock().ok()?;
        let slot = slot.as_ref()?;
        (slot.scope == *scope && slot.identity == *identity).then(|| slot.vector.clone())
    }

    /// Keep `vector` for `scope`: the caller installs it only after the recall
    /// reauthorized the page this vector was validated against.
    fn install_query(&self, slot: QuerySlot) {
        if let Ok(mut current) = self.query_slot.lock() {
            *current = Some(slot);
        }
    }

    /// Retire one serving identity's query vector.
    ///
    /// The host calls this when it rotates identity, together with deleting
    /// that identity's stored partition: no slot may outlive the rows it was
    /// validated against, so a later recall re-embeds its query instead of
    /// reusing a vector the retired identity produced. Another identity's slot
    /// stays warm.
    pub fn retire_identity(&self, identity: &EmbeddingIdentity) {
        if let Ok(mut slot) = self.query_slot.lock() {
            if slot.as_ref().is_some_and(|slot| slot.identity == *identity) {
                *slot = None;
            }
        }
    }

    /// The authenticated frame session a frame-bearing call runs against.
    ///
    /// A session-less call still runs the binding's own frame admission first,
    /// so a principal without a frame is refused by admission rather than by the
    /// missing session; the request must then name the frame's Mind and the
    /// caller must be the session's principal.
    async fn authenticated_session<'a>(
        &'a self,
        principal: &Principal,
        request: &crate::FrameRequest<'_>,
    ) -> Result<&'a dyn crate::frame::FrameSession, SpiError> {
        if self.frame_session.is_none() {
            self.binding.admit_frame(principal, request.mind_id).await?;
        }
        if request.memory.space_id.as_str() != request.mind_id {
            return Err(SpiError::InvalidInput(
                "frame memory request must name the frame Mind".to_owned(),
            ));
        }
        let session = self.frame_session.as_ref().ok_or_else(|| {
            SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::CapabilityPortMissing,
                message: "an authenticated frame session is required".to_owned(),
                details: None,
            })
        })?;
        if serde_json::to_value(principal)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?
            != serde_json::to_value(session.principal())
                .map_err(|error| SpiError::InvalidInput(error.to_string()))?
        {
            return Err(SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                message: "frame principal does not match the authenticated session".to_owned(),
                details: None,
            }));
        }
        Ok(&**session)
    }

    /// Assemble a routed pack: the frame's substrate and one router call over
    /// the authorized soft candidates.
    ///
    /// Without a router the deep path refuses with
    /// [`SpiError::RouterUnavailable`]; the fast path is never served silently.
    pub async fn route_recall(
        &self,
        principal: &Principal,
        request: &crate::routing::RouteRecallRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<crate::routing::RoutedPack, SpiError> {
        let router = crate::routing::required_router(caps)?;
        let session = self
            .authenticated_session(principal, &request.frame)
            .await?;
        crate::routing::route_session(session, request, lens, router, caps.services).await
    }

    /// Pack an authorized context pack under `max_tokens`.
    ///
    /// One recall page is read, reranked by the injected capabilities, then
    /// reauthorized and filled through one binding call before anything is
    /// released: a refused reread propagates and a changed page or knowledge
    /// set returns `REVISION_CONFLICT`, so no record revision or grant that
    /// moved during provider work reaches the pack. The page's missing vectors
    /// and the Knowledge slot are packed inside that same call, so no awaited
    /// cache work can observe a later refusal after the release was
    /// authorized. The query slot is installed only once that call succeeded,
    /// so a refused recall leaves no cache entry behind.
    ///
    /// This entry point takes the shared default plan: the whole collection
    /// page by page, from the first row.
    pub async fn recall_context(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        max_tokens: NonZeroUsize,
        caps: &MindCapabilities<'_>,
    ) -> Result<ContextPack, SpiError> {
        self.recall_context_with_plan(
            principal,
            request,
            max_tokens,
            &KnowledgeReadPlan::default(),
            caps,
        )
        .await
    }

    /// [`Self::recall_context`] under an explicit bounded Knowledge plan.
    ///
    /// The pin reads the page and folds the admitted Knowledge sequence's
    /// digest without retaining an entry; ranking and record packing run with
    /// no transaction open; the release revalidates both and streams the
    /// Knowledge sequence into its water-filled budget. When either side is
    /// absent the other receives `max_tokens`; when both exist they share a
    /// bidirectional 50/50 split (or `plan.knowledge_reserve`, clamped to
    /// `max_tokens`), and any bytes left unused by Knowledge flow back to the
    /// ranked records in memory with no extra storage read. Retained memory is
    /// therefore `O(page_size + max_tokens)`, whatever the collection holds.
    pub async fn recall_context_with_plan(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        max_tokens: NonZeroUsize,
        plan: &KnowledgeReadPlan,
        caps: &MindCapabilities<'_>,
    ) -> Result<ContextPack, SpiError> {
        let RecallSnapshot { records, knowledge } = self
            .binding
            .recall_snapshot(principal, request, plan)
            .await?;
        let has_knowledge = knowledge.snapshot_digest.is_some();
        let expected = snapshot_fact(&records, knowledge);
        let RankedRecall {
            records: ranked,
            fills,
            query,
        } = self.rank(principal, request, records, caps).await?;
        let total = max_tokens.get();
        let sizes = record_sizes(&ranked)?;
        let (initial_memory_budget, mut selected, mut record_tokens, knowledge_budget) =
            if !has_knowledge {
                let (selected, used) = select_records(&sizes, total);
                (total, selected, used, 0)
            } else if ranked.is_empty() {
                (0, Vec::new(), 0, total)
            } else {
                let target_knowledge_reserve =
                    plan.knowledge_reserve.map_or(total / 2, |r| r.min(total));
                let initial_memory_budget = total.saturating_sub(target_knowledge_reserve);
                let (selected, used) = select_records(&sizes, initial_memory_budget);
                (
                    initial_memory_budget,
                    selected,
                    used,
                    total.saturating_sub(used),
                )
            };
        let identity = caps.embedder.and_then(|embedder| embedder.identity());
        let knowledge = self
            .binding
            .settle_recall(
                principal,
                request,
                identity,
                &expected,
                &fills,
                plan,
                knowledge_budget,
            )
            .await?;
        if knowledge.tokens_used > knowledge_budget {
            return Err(SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::InternalError,
                message: format!(
                    "the recall settlement used {} knowledge tokens, above its {} token budget",
                    knowledge.tokens_used, knowledge_budget
                ),
                details: None,
            }));
        }
        if has_knowledge && !ranked.is_empty() {
            let remaining_for_memory = total.saturating_sub(knowledge.tokens_used);
            if remaining_for_memory > initial_memory_budget {
                (selected, record_tokens) = select_records(&sizes, remaining_for_memory);
            }
        }
        let tokens_used = record_tokens
            .checked_add(knowledge.tokens_used)
            .ok_or_else(|| {
                SpiError::Settlement(SpokeReject {
                    code: SpokeRejectCode::InternalError,
                    message: "the recall token total overflowed".to_string(),
                    details: None,
                })
            })?;
        let packed_records = collect_selected(ranked, selected);
        if let Some(slot) = query {
            self.install_query(slot);
        }
        Ok(ContextPack {
            records: packed_records,
            knowledge: knowledge.entries,
            tokens_used,
        })
    }

    /// Decide what each captured candidate becomes.
    ///
    /// The capture runs the existing admission, idempotency probe and
    /// deterministic classifier. Without a reasoner every fresh candidate
    /// stays pending and no review is written, reported straight from the
    /// capture receipt: reading it back needs review and recall grants the
    /// capture admission never required. A candidate an earlier run already
    /// consumed reports that run's recorded outcome, with or without a
    /// reasoner. A replay — the capture key already held a receipt — reports
    /// `Pending` for a candidate that is still pending without reading it back:
    /// the recorded run did not settle it, the caller holds the receipt that
    /// names it, and a replay must never settle what it held. Only a consumed
    /// candidate a replay names is read, under the grants that consumed it.
    ///
    /// With a reasoner, each fresh candidate is read with one bounded
    /// authorized evidence page, the reasoner runs outside any transaction,
    /// its reply is validated against that exact page, and the policy hook
    /// decides whether the validated settlement is submitted. Only the run
    /// that decided writes: before a run that leaves fresh candidates pending
    /// returns, the binding records one durable decision marker for them, and a
    /// replay reads that marker and reports the original `Pending` outcome even
    /// after the candidate was resolved elsewhere. A replay never writes a
    /// marker — without one it projects each candidate's current state and
    /// records nothing, because a snapshot of the receipt cannot tell a run
    /// that failed before settling from another run still in flight. A
    /// decision that was never recorded stays unrecorded.
    pub async fn absorb(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<Vec<AbsorbCandidateOutcome>, SpiError> {
        let body = serde_json::to_value(request)
            .map_err(|error| SpiError::InvalidInput(format!("capture request: {error}")))?;
        self.absorb_with_body(principal, &body, request, lens, caps)
            .await
    }

    /// Decide what each captured candidate becomes, keyed by `body`: the capture receipt the
    /// probe reads and the pending marker it records are both looked up over this exact rendered
    /// `memory.capture` request, so a caller that already holds the body keeps the receipt
    /// identity `capture` committed. A typed caller goes through [`Self::absorb`], which renders
    /// the request once for it.
    pub async fn absorb_with_body(
        &self,
        principal: &Principal,
        body: &Value,
        request: &MemoryCaptureRequest,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<Vec<AbsorbCandidateOutcome>, SpiError> {
        self.absorb_with_body_and_receipt(principal, body, request, lens, caps)
            .await
            .map(|(outcomes, _, _)| outcomes)
    }

    /// [`Self::absorb_with_body`] answering the capture receipt the same run holds, with the
    /// replay flag the capture transaction itself observed. A fresh capture, a replay and a
    /// capture that classified nothing all answer the committed row, so no caller needs a lookup
    /// after the write is durable.
    pub async fn absorb_with_body_and_receipt(
        &self,
        principal: &Principal,
        body: &Value,
        request: &MemoryCaptureRequest,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<(Vec<AbsorbCandidateOutcome>, ReviewReceiptIr, bool), SpiError> {
        let composed_prompt = if caps.reasoner.is_some() {
            Some(compose_absorb_prompt(lens, caps.prompt_extensions)?.rendered)
        } else {
            None
        };
        let judge_criteria = if caps.judge.is_some() {
            Some(compose_absorb_judge_criteria(lens, &[])?)
        } else {
            None
        };
        let CaptureOutcome {
            candidates,
            replayed,
            receipt,
        } = self.binding.capture(principal, request, body).await?;
        let space = request.space_id.to_string();
        let capture_key = request.idempotency_key.to_string();
        let mut outcomes = Vec::with_capacity(candidates.len());
        let mut held: Vec<String> = Vec::new();
        let mut escalations: Vec<AbsorbEscalation> = Vec::new();
        for CapturedCandidate {
            candidate_id,
            lifecycle,
        } in candidates
        {
            if replayed {
                let pending = matches!(
                    lifecycle,
                    CandidateLifecycle::Pending | CandidateLifecycle::PendingDecision
                );
                outcomes.push(if pending {
                    AbsorbCandidateOutcome::Pending { candidate_id }
                } else {
                    self.replay_candidate(principal, request, candidate_id)
                        .await?
                });
                continue;
            }
            if caps.reasoner.is_none() && caps.judge.is_none() {
                held.push(candidate_id.clone());
                outcomes.push(AbsorbCandidateOutcome::Pending { candidate_id });
                continue;
            }
            let (outcome, escalation) = self
                .decide_and_settle_candidate(
                    principal,
                    &space,
                    &capture_key,
                    candidate_id.clone(),
                    caps.reasoner,
                    composed_prompt.as_deref(),
                    caps.judge,
                    judge_criteria.as_ref(),
                    lens,
                    caps,
                )
                .await?;
            if let Some(escalation) = escalation {
                escalations.push(escalation);
            }
            if matches!(&outcome, AbsorbCandidateOutcome::Pending { .. }) {
                held.push(candidate_id);
            }
            outcomes.push(outcome);
        }
        if !held.is_empty() {
            let pending: Vec<&str> = held.iter().map(String::as_str).collect();
            self.binding
                .record_absorb_pending_with_escalations(
                    principal,
                    request,
                    body,
                    &pending,
                    &escalations,
                )
                .await?;
        }
        Ok((outcomes, receipt, replayed))
    }

    /// Sweep and evaluate already-pending candidates for one subject.
    ///
    /// Requires a reasoner and valid Layer 3 extensions before listing or
    /// settling any candidate. Candidates are evaluated sequentially using the
    /// same outside-transaction hybrid snapshot, lens, and policy path as
    /// [`Self::absorb`].
    pub async fn absorb_pending(
        &self,
        principal: &Principal,
        space_id: &str,
        request: &AbsorbPendingRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<AbsorbPendingReport, SpiError> {
        if caps.reasoner.is_none() && caps.judge.is_none() {
            return Err(SpiError::ReasonerUnavailable);
        }
        if request.subject_id.trim().is_empty() {
            return Err(SpiError::InvalidInput(
                "absorb_pending subject_id must not be empty".to_string(),
            ));
        }
        if request.idempotency_key.trim().is_empty() {
            return Err(SpiError::InvalidInput(
                "absorb_pending idempotency_key must not be empty".to_string(),
            ));
        }
        if !(1..=256).contains(&request.max_candidates) {
            return Err(SpiError::InvalidInput(
                "absorb_pending max_candidates must be between 1 and 256".to_string(),
            ));
        }
        let composed = if caps.reasoner.is_some() {
            Some(compose_absorb_prompt(lens, caps.prompt_extensions)?.rendered)
        } else {
            None
        };
        let judge_criteria = if caps.judge.is_some() {
            Some(compose_absorb_judge_criteria(lens, &[])?)
        } else {
            None
        };
        let (candidate_ids, has_more, next_cursor) = self
            .binding
            .list_pending_candidates(
                principal,
                space_id,
                request.subject_id,
                request.context,
                request.max_candidates,
                request.cursor,
                request.skip_escalated,
            )
            .await?;
        let mut items = Vec::with_capacity(candidate_ids.len());
        for candidate_id in candidate_ids {
            if let Some(escalation) = self
                .binding
                .recorded_candidate_escalation(
                    principal,
                    space_id,
                    request.subject_id,
                    request.idempotency_key,
                    &candidate_id,
                )
                .await?
            {
                items.push(AbsorbPendingItem {
                    candidate_id: candidate_id.clone(),
                    outcome: AbsorbCandidateOutcome::Pending { candidate_id },
                    escalation: Some(escalation),
                });
                continue;
            }
            let (outcome, escalation) = self
                .decide_and_settle_candidate(
                    principal,
                    space_id,
                    request.idempotency_key,
                    candidate_id.clone(),
                    caps.reasoner,
                    composed.as_deref(),
                    caps.judge,
                    judge_criteria.as_ref(),
                    lens,
                    caps,
                )
                .await?;
            if let Some(ref escalation) = escalation {
                self.binding
                    .record_candidate_escalation(
                        principal,
                        space_id,
                        request.subject_id,
                        request.idempotency_key,
                        escalation,
                    )
                    .await?;
            }
            items.push(AbsorbPendingItem {
                candidate_id,
                outcome,
                escalation,
            });
        }
        Ok(AbsorbPendingReport {
            items,
            has_more,
            next_cursor: if has_more { next_cursor } else { None },
        })
    }

    /// Decide and settle one pending candidate over its authorized (optionally
    /// hybrid) evidence page.
    #[allow(clippy::too_many_arguments)]
    async fn decide_and_settle_candidate(
        &self,
        principal: &Principal,
        space: &str,
        capture_key: &str,
        candidate_id: String,
        reasoner: Option<&dyn Reasoner>,
        composed_prompt: Option<&str>,
        judge: Option<&dyn Judge>,
        judge_criteria: Option<&ComposedJudgeCriteria>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<(AbsorbCandidateOutcome, Option<AbsorbEscalation>), SpiError> {
        let AbsorbSnapshot {
            mut candidate,
            mut records,
        } = self
            .binding
            .absorb_snapshot(principal, space, &candidate_id, ABSORB_PAGE_ITEMS)
            .await?;
        let query_text = match &candidate {
            MemoryCandidate::PendingCandidate(pending) => {
                let text = pending.proposed.content.text.as_str();
                (!text.trim().is_empty()).then(|| text.to_owned())
            }
            MemoryCandidate::ConsumedCandidate(consumed) => {
                let outcome = self
                    .recorded_outcome(principal, space, capture_key, consumed)
                    .await?;
                return Ok((outcome, None));
            }
        };
        if let (Some(text), Some(embedder)) = (query_text, caps.embedder) {
            if let Some(identity) = embedder.identity() {
                match embedder.embed_batch(&[text]).await {
                    Ok(vectors) => {
                        let query_vector = checked_vectors(vectors, 1, identity)?
                            .pop()
                            .expect("one text yields one vector");
                        let hybrid = self
                            .binding
                            .absorb_hybrid_snapshot(
                                principal,
                                space,
                                &candidate_id,
                                identity,
                                &query_vector,
                                ABSORB_PAGE_ITEMS,
                            )
                            .await?;
                        candidate = hybrid.candidate;
                        records = hybrid.records;
                    }
                    Err(SpiError::EmbeddingsUnavailable) => {}
                    Err(error) => return Err(error),
                }
            }
        }
        let pending = match &candidate {
            MemoryCandidate::PendingCandidate(pending) => pending,
            MemoryCandidate::ConsumedCandidate(consumed) => {
                let outcome = self
                    .recorded_outcome(principal, space, capture_key, consumed)
                    .await?;
                return Ok((outcome, None));
            }
        };
        let mut pending_judge_prov: Option<(
            &ComposedJudgeCriteria,
            JudgeResponse,
            &'static str,
            bool,
            Option<String>,
        )> = None;
        let action = if let Some(judge) = judge {
            let criteria = match judge_criteria {
                Some(criteria) => criteria,
                None => {
                    return Err(SpiError::InvalidInput(
                        "missing judge criteria for absorb".to_string(),
                    ));
                }
            };
            let recalled: Vec<Value> = records
                .iter()
                .map(
                    |record| json!({ "record_id": record_id(record), "text": record_text(record) }),
                )
                .collect();
            let judge_request = JudgeRequest {
                model: None,
                state: json!({
                    "candidate": {
                        "candidate_id": pending.candidate_id.to_string(),
                        "kind": pending.proposed.kind,
                        "text": pending.proposed.content.text,
                    },
                    "recalled_records": recalled,
                }),
                questions: criteria.questions.clone(),
                assets: None,
            };
            let judge_response = judge.evaluate(&judge_request).await?;
            validate_judge_response(&judge_request, &judge_response)?;
            let thresholds = JudgeThresholds::default();
            match evaluate_absorb_judge(
                criteria,
                &judge_response,
                !records.is_empty(),
                &thresholds,
            )? {
                AbsorbJudgeOutcome::Promote => {
                    pending_judge_prov = Some((
                        criteria,
                        judge_response,
                        "judge_direct_promote",
                        false,
                        None,
                    ));
                    AbsorbAction::Promote { cited: Vec::new() }
                }
                AbsorbJudgeOutcome::Drop { rationale } => {
                    pending_judge_prov =
                        Some((criteria, judge_response, "judge_direct_drop", false, None));
                    AbsorbAction::Dismiss {
                        wire_action: "drop",
                        rationale,
                        cited: Vec::new(),
                    }
                }
                AbsorbJudgeOutcome::RedlineEscalate { reason } => {
                    let provenance = JudgeProvenance::from_response(
                        criteria,
                        &judge_response,
                        "judge_redline_escalate",
                        true,
                        Some(reason.clone()),
                    );
                    self.binding
                        .record_judge_provenance(
                            principal,
                            space,
                            pending.subject_id.as_str(),
                            capture_key,
                            &candidate_id,
                            &provenance,
                        )
                        .await?;
                    return Ok((
                        AbsorbCandidateOutcome::Pending {
                            candidate_id: candidate_id.clone(),
                        },
                        Some(AbsorbEscalation {
                            candidate_id,
                            rationale: reason,
                            cited_record_ids: Vec::new(),
                        }),
                    ));
                }
                AbsorbJudgeOutcome::EscalateToReasoner { reason } => {
                    if let (Some(reasoner), Some(prompt)) = (reasoner, composed_prompt) {
                        pending_judge_prov = Some((
                            criteria,
                            judge_response,
                            "judge_escalated_to_reasoner",
                            true,
                            Some(reason),
                        ));
                        decide(reasoner, pending, &records, prompt).await?
                    } else {
                        let provenance = JudgeProvenance::from_response(
                            criteria,
                            &judge_response,
                            "judge_only_pending",
                            true,
                            Some(reason.clone()),
                        );
                        self.binding
                            .record_judge_provenance(
                                principal,
                                space,
                                pending.subject_id.as_str(),
                                capture_key,
                                &candidate_id,
                                &provenance,
                            )
                            .await?;
                        return Ok((
                            AbsorbCandidateOutcome::Pending {
                                candidate_id: candidate_id.clone(),
                            },
                            Some(AbsorbEscalation {
                                candidate_id,
                                rationale: reason,
                                cited_record_ids: Vec::new(),
                            }),
                        ));
                    }
                }
            }
        } else {
            let reasoner = reasoner.ok_or(SpiError::ReasonerUnavailable)?;
            let prompt = composed_prompt.ok_or(SpiError::ReasonerUnavailable)?;
            decide(reasoner, pending, &records, prompt).await?
        };
        if let AbsorbAction::Update {
            record_id, cited, ..
        } = &action
        {
            let mismatch = records
                .iter()
                .find_map(|record| match record {
                    RetainedRecord::LiveRecord(live)
                        if live.record_id.as_str() == record_id.as_str() =>
                    {
                        Some(
                            live.subject_id.as_str() != pending.subject_id.as_str()
                                || !placement_scope_matches(&pending.capture_scope, &live.scope),
                        )
                    }
                    _ => None,
                })
                .unwrap_or(true);
            if mismatch {
                let cited_record_ids = cited
                    .iter()
                    .map(|record| record.record_id.clone())
                    .collect();
                let escalation = AbsorbEscalation {
                    candidate_id: candidate_id.clone(),
                    rationale: format!(
                        "update candidate {candidate_id} does not match the subject and placement of record {record_id}"
                    ),
                    cited_record_ids,
                };
                if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take() {
                    let provenance = JudgeProvenance::from_response(
                        criteria,
                        &judge_response,
                        "judge_escalated_to_reasoner",
                        true,
                        Some(escalation.rationale.clone()),
                    );
                    self.binding
                        .record_judge_provenance(
                            principal,
                            space,
                            pending.subject_id.as_str(),
                            capture_key,
                            &candidate_id,
                            &provenance,
                        )
                        .await?;
                }
                return Ok((
                    AbsorbCandidateOutcome::Pending { candidate_id },
                    Some(escalation),
                ));
            }
        }
        if let Some(lens) = lens {
            let admitted: Vec<&str> = records.iter().map(record_id).collect();
            let cited: Vec<&str> = action
                .cited()
                .iter()
                .map(|record| record.record_id.as_str())
                .collect();
            lens.validate_proposal(
                &ProposalDraft::Absorb {
                    action: action.kind(),
                    target_record_id: action.target(),
                    rationale: action.rationale(),
                    cited_ids: &cited,
                },
                &admitted,
            )
            .map_err(SpiError::PolicyRejected)?;
        }
        let expected_revision = pending.revision.get();
        let review_key = absorb_key(capture_key, &candidate_id, "review")?;
        let fallback = BoundedAutoPolicy;
        let policy: &dyn PolicyHook = caps.policy_hook.unwrap_or(&fallback);
        match action {
            AbsorbAction::Promote { cited } => {
                let review = review_request(
                    space,
                    &candidate_id,
                    expected_revision,
                    &review_key,
                    json!({ "action": "promote" }),
                )?;
                let verdict = policy
                    .evaluate_settlement(SettlementDraft::CandidateReview {
                        candidate: &candidate,
                        proposed: &review.decision,
                    })
                    .await?;
                match verdict {
                    PolicyDecision::AutoSettle => {
                        if let Some((criteria, judge_response, route, escalated, reason)) =
                            pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                route,
                                escalated,
                                reason,
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        let settled = self
                            .binding
                            .review_candidate(principal, &review, &cited)
                            .await?;
                        self.warm_settled(principal, space, &settled, caps).await;
                        Ok((
                            AbsorbCandidateOutcome::Settled {
                                candidate_id,
                                record_ids: settled
                                    .into_iter()
                                    .map(|record| record.record_id)
                                    .collect(),
                            },
                            None,
                        ))
                    }
                    PolicyDecision::RequireHumanReview { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_human_review",
                                true,
                                Some(reason),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((AbsorbCandidateOutcome::Pending { candidate_id }, None))
                    }
                    PolicyDecision::Reject { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_rejected",
                                true,
                                Some(reason.clone()),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((
                            drop_candidate(
                                self.binding.as_ref(),
                                principal,
                                space,
                                &candidate_id,
                                expected_revision,
                                &review_key,
                                reason,
                                &cited,
                            )
                            .await?,
                            None,
                        ))
                    }
                }
            }
            AbsorbAction::Fragment { fragments, cited } => {
                let fragment_items: Vec<Value> = fragments
                    .into_iter()
                    .map(|fragment| {
                        json!({
                            "kind": fragment.kind,
                            "content": { "text": fragment.text },
                        })
                    })
                    .collect();
                let review = review_request(
                    space,
                    &candidate_id,
                    expected_revision,
                    &review_key,
                    json!({ "action": "fragment", "fragments": fragment_items }),
                )?;
                let verdict = policy
                    .evaluate_settlement(SettlementDraft::CandidateReview {
                        candidate: &candidate,
                        proposed: &review.decision,
                    })
                    .await?;
                match verdict {
                    PolicyDecision::AutoSettle => {
                        if let Some((criteria, judge_response, route, escalated, reason)) =
                            pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                route,
                                escalated,
                                reason,
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        let settled = self
                            .binding
                            .review_candidate(principal, &review, &cited)
                            .await?;
                        self.warm_settled(principal, space, &settled, caps).await;
                        Ok((
                            AbsorbCandidateOutcome::Settled {
                                candidate_id,
                                record_ids: settled
                                    .into_iter()
                                    .map(|record| record.record_id)
                                    .collect(),
                            },
                            None,
                        ))
                    }
                    PolicyDecision::RequireHumanReview { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_human_review",
                                true,
                                Some(reason),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((AbsorbCandidateOutcome::Pending { candidate_id }, None))
                    }
                    PolicyDecision::Reject { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_rejected",
                                true,
                                Some(reason.clone()),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((
                            drop_candidate(
                                self.binding.as_ref(),
                                principal,
                                space,
                                &candidate_id,
                                expected_revision,
                                &review_key,
                                reason,
                                &cited,
                            )
                            .await?,
                            None,
                        ))
                    }
                }
            }
            AbsorbAction::Dismiss {
                rationale, cited, ..
            } => {
                let review = review_request(
                    space,
                    &candidate_id,
                    expected_revision,
                    &review_key,
                    json!({ "action": "drop", "rationale": rationale }),
                )?;
                let verdict = policy
                    .evaluate_settlement(SettlementDraft::CandidateReview {
                        candidate: &candidate,
                        proposed: &review.decision,
                    })
                    .await?;
                match verdict {
                    PolicyDecision::AutoSettle => {
                        if let Some((criteria, judge_response, route, escalated, reason)) =
                            pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                route,
                                escalated,
                                reason,
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        self.binding
                            .review_candidate(principal, &review, &cited)
                            .await?;
                        Ok((AbsorbCandidateOutcome::Dropped { candidate_id }, None))
                    }
                    PolicyDecision::RequireHumanReview { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_human_review",
                                true,
                                Some(reason),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((AbsorbCandidateOutcome::Pending { candidate_id }, None))
                    }
                    PolicyDecision::Reject { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_rejected",
                                true,
                                Some(reason.clone()),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((
                            drop_candidate(
                                self.binding.as_ref(),
                                principal,
                                space,
                                &candidate_id,
                                expected_revision,
                                &review_key,
                                reason,
                                &cited,
                            )
                            .await?,
                            None,
                        ))
                    }
                }
            }
            AbsorbAction::Update {
                record_id,
                revision: target_revision,
                cited,
            } => {
                let content = serde_json::to_value(&pending.proposed.content)
                    .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
                let update = update_request(
                    space,
                    &record_id,
                    target_revision,
                    &absorb_key(capture_key, &candidate_id, "update")?,
                    content,
                )?;
                let dismiss = dismiss_request(
                    space,
                    &candidate_id,
                    expected_revision,
                    &absorb_key(capture_key, &candidate_id, "dismiss")?,
                )?;
                let verdict = policy
                    .evaluate_settlement(SettlementDraft::CandidateUpdate {
                        candidate: &candidate,
                        proposed: &update,
                    })
                    .await?;
                match verdict {
                    PolicyDecision::AutoSettle => {
                        if let Some((criteria, judge_response, route, escalated, reason)) =
                            pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                route,
                                escalated,
                                reason,
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        let settled = self
                            .binding
                            .update_candidate(principal, space, &update, &dismiss, &cited)
                            .await?;
                        self.warm_settled(principal, space, &settled, caps).await;
                        Ok((
                            AbsorbCandidateOutcome::Settled {
                                candidate_id,
                                record_ids: settled
                                    .into_iter()
                                    .map(|record| record.record_id)
                                    .collect(),
                            },
                            None,
                        ))
                    }
                    PolicyDecision::RequireHumanReview { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_human_review",
                                true,
                                Some(reason),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((AbsorbCandidateOutcome::Pending { candidate_id }, None))
                    }
                    PolicyDecision::Reject { reason } => {
                        if let Some((criteria, judge_response, _, _, _)) = pending_judge_prov.take()
                        {
                            let provenance = JudgeProvenance::from_response(
                                criteria,
                                &judge_response,
                                "judge_policy_rejected",
                                true,
                                Some(reason.clone()),
                            );
                            self.binding
                                .record_judge_provenance(
                                    principal,
                                    space,
                                    pending.subject_id.as_str(),
                                    capture_key,
                                    &candidate_id,
                                    &provenance,
                                )
                                .await?;
                        }
                        Ok((
                            drop_candidate(
                                self.binding.as_ref(),
                                principal,
                                space,
                                &candidate_id,
                                expected_revision,
                                &review_key,
                                reason,
                                &cited,
                            )
                            .await?,
                            None,
                        ))
                    }
                }
            }
            AbsorbAction::Escalate { rationale, cited } => {
                if let Some((criteria, judge_response, route, escalated, reason)) =
                    pending_judge_prov.take()
                {
                    let provenance = JudgeProvenance::from_response(
                        criteria,
                        &judge_response,
                        route,
                        escalated,
                        reason,
                    );
                    self.binding
                        .record_judge_provenance(
                            principal,
                            space,
                            pending.subject_id.as_str(),
                            capture_key,
                            &candidate_id,
                            &provenance,
                        )
                        .await?;
                }
                let cited_record_ids = cited.into_iter().map(|record| record.record_id).collect();
                let escalation = AbsorbEscalation {
                    candidate_id: candidate_id.clone(),
                    rationale,
                    cited_record_ids,
                };
                Ok((
                    AbsorbCandidateOutcome::Pending { candidate_id },
                    Some(escalation),
                ))
            }
        }
    }

    /// Warm the vector cache for records a settlement just committed.
    ///
    /// Runs after that settlement transaction closed and before the outcome is
    /// reported, so the live read and the provider call hold no transaction.
    /// Every failure is a cache miss: a post-commit warm never undoes, replays
    /// or misreports the durable Memory effect it serves.
    async fn warm_settled(
        &self,
        principal: &Principal,
        space: &str,
        settled: &[SettledRevision],
        caps: &MindCapabilities<'_>,
    ) {
        let Some(embedder) = caps.embedder else {
            return;
        };
        let Some(identity) = embedder.identity() else {
            return;
        };
        for settled in settled {
            let _ = self
                .warm_record(principal, space, settled, embedder, identity)
                .await;
        }
    }

    /// Warm one settled record: the live read, one provider call outside every
    /// transaction, then a fill that rechecks the revision and withholding.
    ///
    /// The live read must still serve the revision the settlement committed. A
    /// record that moved since makes the settled work obsolete: its text was
    /// never this revision's, so nothing is embedded and no row is written.
    async fn warm_record(
        &self,
        principal: &Principal,
        space: &str,
        settled: &SettledRevision,
        embedder: &dyn Embedder,
        identity: &EmbeddingIdentity,
    ) -> Result<(), SpiError> {
        let Some(record) = self
            .binding
            .settled_record(principal, space, &settled.record_id)
            .await?
        else {
            return Ok(());
        };
        if record.revision != settled.revision {
            return Ok(());
        }
        let mut vectors = checked_vectors(
            embedder
                .embed_batch(std::slice::from_ref(&record.text))
                .await?,
            1,
            identity,
        )?;
        let vector = vectors.pop().expect("one text yields one vector");
        self.binding
            .fill_record_vectors(principal, space, identity, &[RecordFill { record, vector }])
            .await
    }

    /// What an earlier run of this exact capture recorded for one candidate
    /// that run consumed: a replay never decides again.
    ///
    /// Only a consumed candidate is read here. The receipt already reported
    /// whether a candidate is still pending, so this authorized read runs for
    /// the one projection that needs the review and recall grants that
    /// consumed it.
    async fn replay_candidate(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        candidate_id: String,
    ) -> Result<AbsorbCandidateOutcome, SpiError> {
        let space = request.space_id.to_string();
        let AbsorbSnapshot { candidate, .. } = self
            .binding
            .absorb_snapshot(principal, &space, &candidate_id, ABSORB_PAGE_ITEMS)
            .await?;
        match &candidate {
            MemoryCandidate::ConsumedCandidate(consumed) => {
                let capture_key = request.idempotency_key.to_string();
                self.recorded_outcome(principal, &space, &capture_key, consumed)
                    .await
            }
            MemoryCandidate::PendingCandidate(_) => {
                Ok(AbsorbCandidateOutcome::Pending { candidate_id })
            }
        }
    }

    /// What an earlier run of this exact capture recorded for a consumed
    /// candidate.
    ///
    /// The dismissal that consumes an updated candidate carries no record id,
    /// so that case reads the update leg's own receipt under the key this
    /// capture derives; any other consumption reports its recorded outcome.
    async fn recorded_outcome(
        &self,
        principal: &Principal,
        space: &str,
        capture_key: &str,
        consumed: &ConsumedCandidate,
    ) -> Result<AbsorbCandidateOutcome, SpiError> {
        let candidate_id = consumed.candidate_id.to_string();
        let consumption = &consumed.consumed_by;
        match consumption.outcome {
            Outcome::Dismissed => {
                let key = absorb_key(capture_key, &candidate_id, "update")?;
                match self.binding.recorded_update(principal, space, &key).await? {
                    Some(record_id) => Ok(AbsorbCandidateOutcome::Settled {
                        candidate_id,
                        record_ids: vec![record_id],
                    }),
                    None => Ok(AbsorbCandidateOutcome::Dropped { candidate_id }),
                }
            }
            Outcome::Promoted | Outcome::Fragmented => Ok(AbsorbCandidateOutcome::Settled {
                candidate_id,
                record_ids: consumption.record_ids.clone(),
            }),
            Outcome::Dropped => Ok(AbsorbCandidateOutcome::Dropped { candidate_id }),
        }
    }

    /// Consolidate a subject's live Memory records into validated Knowledge
    /// and Cognition proposals without writing storage.
    ///
    /// Requires a reasoner and valid Layer 3 extensions, reads one bounded
    /// snapshot, clusters records semantically when a serving embedder is
    /// available (lexical/recency otherwise), asks the reasoner once under the
    /// closed output schema, and validates every proposal against the
    /// snapshot, the domain lens and the policy hook.
    pub async fn consolidate(
        &self,
        principal: &Principal,
        space_id: &str,
        request: &ConsolidateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<ConsolidatePlan, SpiError> {
        if caps.reasoner.is_none() && caps.judge.is_none() {
            return Err(SpiError::ReasonerUnavailable);
        }
        if request.subject_id.trim().is_empty() {
            return Err(SpiError::InvalidInput(
                "consolidate subject_id must not be empty".to_string(),
            ));
        }
        if request.idempotency_key.trim().is_empty() {
            return Err(SpiError::InvalidInput(
                "consolidate idempotency_key must not be empty".to_string(),
            ));
        }
        if !(1..=256).contains(&request.max_records) {
            return Err(SpiError::InvalidInput(
                "consolidate max_records must be between 1 and 256".to_string(),
            ));
        }
        let composed = if caps.reasoner.is_some() {
            Some(compose_consolidate_prompt(lens, caps.prompt_extensions)?)
        } else {
            None
        };
        let judge_criteria = if caps.judge.is_some() {
            Some(compose_consolidate_judge_criteria(lens, &[])?)
        } else {
            None
        };
        let (snapshot, next_cursor) = self
            .binding
            .consolidate_snapshot(
                principal,
                space_id,
                request.subject_id,
                request.context,
                request.max_records,
                request.cursor,
            )
            .await?;
        let live_records: Vec<&RetainedRecord> = snapshot
            .records
            .iter()
            .filter(|record| matches!(record, RetainedRecord::LiveRecord(_)))
            .collect();
        let vectors = consolidate_record_vectors(
            self.binding.as_ref(),
            principal,
            space_id,
            request,
            &snapshot,
            &live_records,
            caps,
        )
        .await?;
        let clusters = consolidate_clusters(&live_records, vectors.as_deref());
        let cluster_values: Vec<Value> = clusters
            .iter()
            .enumerate()
            .map(|(index, members)| {
                let record_ids: Vec<&str> = members
                    .iter()
                    .map(|member| record_id(live_records[*member]))
                    .collect();
                let records: Vec<Value> = members
                    .iter()
                    .map(|member| {
                        let record = live_records[*member];
                        json!({
                            "record_id": record_id(record),
                            "text": record_text(record),
                            "revision": record_revision(record),
                        })
                    })
                    .collect();
                json!({
                    "cluster_id": format!("cluster_{}", index + 1),
                    "record_ids": record_ids,
                    "records": records,
                })
            })
            .collect();
        let knowledge_entries: Vec<Value> = snapshot
            .knowledge
            .iter()
            .map(|entry| {
                json!({
                    "entry_id": entry.entry_id,
                    "entry_type": entry.entry_type,
                    "canonical_name": entry.canonical_name.as_str(),
                    "summary": entry.body.summary.as_deref(),
                    "revision": entry.revision,
                })
            })
            .collect();
        let record_revisions_snapshot = || -> Vec<(String, u64)> {
            snapshot
                .records
                .iter()
                .filter_map(|record| match record {
                    RetainedRecord::LiveRecord(live) => {
                        Some((live.record_id.as_str().to_string(), live.revision.get()))
                    }
                    RetainedRecord::TombstonedRecord(_) => None,
                })
                .collect()
        };
        if let (Some(judge), Some(criteria)) = (caps.judge, judge_criteria.as_ref()) {
            let judge_request = JudgeRequest {
                model: None,
                state: json!({
                    "subject_id": request.subject_id,
                    "target": request.target,
                    "clusters": &cluster_values,
                    "knowledge_entries": &knowledge_entries,
                    "cognition_count": snapshot.cognition.len(),
                }),
                questions: criteria.questions.clone(),
                assets: None,
            };
            let judge_response = judge.evaluate(&judge_request).await?;
            validate_judge_response(&judge_request, &judge_response)?;
            let thresholds = JudgeThresholds::default();
            match evaluate_consolidate_judge(criteria, &judge_response, &thresholds)? {
                ConsolidateJudgeOutcome::NoChange => {
                    let admitted = admitted_consolidate_ids(&live_records, &snapshot.knowledge);
                    let admitted_slice: Vec<&str> = admitted.iter().map(String::as_str).collect();
                    if let Some(lens) = lens {
                        lens.validate_proposal(
                            &ProposalDraft::Consolidate {
                                action: "no_change",
                                rationale: None,
                                supersedes_entry_id: None,
                                cited_ids: &[],
                                entry: None,
                                record: None,
                            },
                            &admitted_slice,
                        )
                        .map_err(SpiError::PolicyRejected)?;
                    }
                    let provenance = JudgeProvenance::from_response(
                        criteria,
                        &judge_response,
                        "judge_consolidate_no_change",
                        false,
                        None,
                    );
                    self.binding
                        .record_judge_provenance(
                            principal,
                            space_id,
                            request.subject_id,
                            request.idempotency_key,
                            "consolidate",
                            &provenance,
                        )
                        .await?;
                    return Ok(ConsolidatePlan {
                        proposals: vec![ConsolidateProposal::NoChange],
                        has_more: snapshot.has_more,
                        carrier_revision: snapshot.carrier_revision,
                        record_revisions: record_revisions_snapshot(),
                        next_cursor,
                    });
                }
                ConsolidateJudgeOutcome::RedlineEscalate { reason } => {
                    let admitted = admitted_consolidate_ids(&live_records, &snapshot.knowledge);
                    let admitted_slice: Vec<&str> = admitted.iter().map(String::as_str).collect();
                    if let Some(lens) = lens {
                        lens.validate_proposal(
                            &ProposalDraft::Consolidate {
                                action: "escalate",
                                rationale: Some(&reason),
                                supersedes_entry_id: None,
                                cited_ids: &[],
                                entry: None,
                                record: None,
                            },
                            &admitted_slice,
                        )
                        .map_err(SpiError::PolicyRejected)?;
                    }
                    let provenance = JudgeProvenance::from_response(
                        criteria,
                        &judge_response,
                        "judge_consolidate_redline_escalate",
                        true,
                        Some(reason.clone()),
                    );
                    self.binding
                        .record_judge_provenance(
                            principal,
                            space_id,
                            request.subject_id,
                            request.idempotency_key,
                            "consolidate",
                            &provenance,
                        )
                        .await?;
                    return Ok(ConsolidatePlan {
                        proposals: vec![ConsolidateProposal::Escalated {
                            escalation: ConsolidateEscalation {
                                rationale: reason,
                                cited_ids: Vec::new(),
                                proposed_action: None,
                                proposed_draft: None,
                            },
                        }],
                        has_more: snapshot.has_more,
                        carrier_revision: snapshot.carrier_revision,
                        record_revisions: record_revisions_snapshot(),
                        next_cursor,
                    });
                }
                ConsolidateJudgeOutcome::EscalateToReasoner { reason } => {
                    let provenance = JudgeProvenance::from_response(
                        criteria,
                        &judge_response,
                        if caps.reasoner.is_some() {
                            "judge_escalated_to_reasoner"
                        } else {
                            "judge_only_reasoner_unavailable"
                        },
                        true,
                        Some(reason),
                    );
                    self.binding
                        .record_judge_provenance(
                            principal,
                            space_id,
                            request.subject_id,
                            request.idempotency_key,
                            "consolidate",
                            &provenance,
                        )
                        .await?;
                }
            }
        }
        let Some(reasoner) = caps.reasoner else {
            return Err(SpiError::ReasonerUnavailable);
        };
        let composed = composed.as_ref().ok_or(SpiError::ReasonerUnavailable)?;
        let payload = json!({
            "subject_id": request.subject_id,
            "context": request.context,
            "target": request.target,
            "max_records": request.max_records,
            "clusters": cluster_values,
            "knowledge_entries": knowledge_entries,
            "cognition": bounded_cognition(&snapshot.cognition),
            "mind_state": snapshot.mind_state,
            "carrier_holder": &snapshot.carrier_holder,
        })
        .to_string();
        let schema = consolidate_schema();
        let reply = reasoner
            .reason_structured(StructuredReasonRequest {
                task_kind: CognitiveTaskKind::Consolidate,
                system_prompt: &composed.rendered,
                user_payload: &payload,
                output_schema: &schema,
            })
            .await?;
        let items = consolidate_items(
            &reply,
            request,
            space_id,
            &snapshot,
            self.binding.as_ref(),
            principal,
        )
        .await?;
        let mut admitted = admitted_consolidate_ids(&live_records, &snapshot.knowledge);
        for item in &items {
            if let ConsolidateItem::Distill {
                supersedes_entry_id: Some(id),
                ..
            } = item
            {
                if !admitted.iter().any(|known| known == id) {
                    admitted.push(id.clone());
                }
            }
        }
        let admitted_slice: Vec<&str> = admitted.iter().map(String::as_str).collect();
        let fallback = BoundedAutoPolicy;
        let policy: &dyn PolicyHook = caps.policy_hook.unwrap_or(&fallback);
        let mut proposals = Vec::with_capacity(items.len());
        for item in items {
            match item {
                ConsolidateItem::Distill {
                    entry,
                    cited_record_ids,
                    supersedes_entry_id,
                    expected_superseded_revision,
                } => {
                    let cited_refs: Vec<&str> =
                        cited_record_ids.iter().map(String::as_str).collect();
                    if let Some(lens) = lens {
                        lens.validate_proposal(
                            &ProposalDraft::Consolidate {
                                action: "distill_knowledge",
                                rationale: None,
                                supersedes_entry_id: supersedes_entry_id.as_deref(),
                                cited_ids: &cited_refs,
                                entry: Some(entry.as_ref()),
                                record: None,
                            },
                            &admitted_slice,
                        )
                        .map_err(SpiError::PolicyRejected)?;
                    }
                    match policy
                        .evaluate_settlement(SettlementDraft::ConsolidateKnowledge {
                            proposed: entry.as_ref(),
                        })
                        .await?
                    {
                        PolicyDecision::AutoSettle => {
                            proposals.push(ConsolidateProposal::DistillKnowledge {
                                entry,
                                cited_record_ids,
                                supersedes_entry_id,
                                expected_superseded_revision,
                            });
                        }
                        PolicyDecision::RequireHumanReview { reason } => {
                            let proposed_draft = serde_json::to_value(entry.as_ref()).ok();
                            proposals.push(ConsolidateProposal::Escalated {
                                escalation: ConsolidateEscalation {
                                    rationale: reason,
                                    cited_ids: cited_record_ids,
                                    proposed_action: Some("distill_knowledge".to_string()),
                                    proposed_draft,
                                },
                            });
                        }
                        PolicyDecision::Reject { reason } => {
                            return Err(SpiError::PolicyRejected(reason));
                        }
                    }
                }
                ConsolidateItem::Append { record, cited_ids } => {
                    let cited_refs: Vec<&str> = cited_ids.iter().map(String::as_str).collect();
                    if let Some(lens) = lens {
                        lens.validate_proposal(
                            &ProposalDraft::Consolidate {
                                action: "append_cognition",
                                rationale: None,
                                supersedes_entry_id: None,
                                cited_ids: &cited_refs,
                                entry: None,
                                record: Some(record.as_ref()),
                            },
                            &admitted_slice,
                        )
                        .map_err(SpiError::PolicyRejected)?;
                    }
                    match policy
                        .evaluate_settlement(SettlementDraft::ConsolidateCognition {
                            proposed: record.as_ref(),
                        })
                        .await?
                    {
                        PolicyDecision::AutoSettle => {
                            proposals
                                .push(ConsolidateProposal::AppendCognition { record, cited_ids });
                        }
                        PolicyDecision::RequireHumanReview { reason } => {
                            let proposed_draft = serde_json::to_value(record.as_ref()).ok();
                            proposals.push(ConsolidateProposal::Escalated {
                                escalation: ConsolidateEscalation {
                                    rationale: reason,
                                    cited_ids,
                                    proposed_action: Some("append_cognition".to_string()),
                                    proposed_draft,
                                },
                            });
                        }
                        PolicyDecision::Reject { reason } => {
                            return Err(SpiError::PolicyRejected(reason));
                        }
                    }
                }
                ConsolidateItem::Escalate { escalation } => {
                    let cited_refs: Vec<&str> =
                        escalation.cited_ids.iter().map(String::as_str).collect();
                    if let Some(lens) = lens {
                        lens.validate_proposal(
                            &ProposalDraft::Consolidate {
                                action: "escalate",
                                rationale: Some(&escalation.rationale),
                                supersedes_entry_id: None,
                                cited_ids: &cited_refs,
                                entry: None,
                                record: None,
                            },
                            &admitted_slice,
                        )
                        .map_err(SpiError::PolicyRejected)?;
                    }
                    proposals.push(ConsolidateProposal::Escalated { escalation });
                }
                ConsolidateItem::NoChange => {
                    if let Some(lens) = lens {
                        lens.validate_proposal(
                            &ProposalDraft::Consolidate {
                                action: "no_change",
                                rationale: None,
                                supersedes_entry_id: None,
                                cited_ids: &[],
                                entry: None,
                                record: None,
                            },
                            &admitted_slice,
                        )
                        .map_err(SpiError::PolicyRejected)?;
                    }
                    proposals.push(ConsolidateProposal::NoChange);
                }
            }
        }
        let record_revisions = snapshot
            .records
            .iter()
            .filter_map(|record| match record {
                RetainedRecord::LiveRecord(live) => {
                    Some((live.record_id.as_str().to_string(), live.revision.get()))
                }
                RetainedRecord::TombstonedRecord(_) => None,
            })
            .collect();
        Ok(ConsolidatePlan {
            proposals,
            has_more: snapshot.has_more,
            carrier_revision: snapshot.carrier_revision,
            record_revisions,
            next_cursor,
        })
    }

    /// Derive a validated verdict over the supplied evidence and settle the
    /// record it promotes onto the holder's cognition carrier.
    ///
    /// One authorized snapshot is read, the reasoner runs outside every
    /// transaction, its verdict is validated against that exact snapshot, the
    /// lens and policy decide, and the carrier is appended and CAS-persisted in
    /// one write transaction. The one deadline bounds the reasoner and policy
    /// calls themselves, not just the boundaries between phases: a call still
    /// running at expiry is dropped and reported as a deadline refusal, so no
    /// pre-commit phase can outrun it. Once the write begins its actual or
    /// uncertain outcome is preserved. Only a definite
    /// stale-revision conflict starts another attempt — at most twice, and
    /// never after the request deadline.
    #[cfg(feature = "deliberation")]
    pub async fn deliberate(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<DeliberateOutcome, SpiError> {
        self.run_deliberate(principal, request, lens, caps, None)
            .await
    }

    #[cfg(feature = "deliberation")]
    async fn run_deliberate(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
        receipt_key: Option<&(ReceiptKey, String)>,
    ) -> Result<DeliberateOutcome, SpiError> {
        if request.assessment_context_id.is_none() && request.subject_id.is_none() {
            return Err(SpiError::InvalidInput(
                "the request names neither an assessment context nor a subject to derive it from"
                    .to_string(),
            ));
        }
        let Some(reasoner) = caps.reasoner else {
            return Err(SpiError::ReasonerUnavailable);
        };
        let run = DeliberateRun {
            deadline: deadline_after(request.timeout),
            receipt_key,
        };
        let mut retries = 0usize;
        loop {
            ensure_time_left(run.deadline)?;
            match self
                .deliberate_attempt(principal, &request, reasoner, lens, caps, &run)
                .await
            {
                Err(error) if stale_revision(&error) => {
                    if retries == DELIBERATE_RETRIES {
                        return Err(error);
                    }
                    retries += 1;
                }
                outcome => return outcome,
            }
        }
    }

    #[cfg(feature = "deliberation")]
    async fn deliberate_attempt(
        &self,
        principal: &Principal,
        request: &DeliberateRequest<'_>,
        reasoner: &dyn Reasoner,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
        run: &DeliberateRun<'_>,
    ) -> Result<DeliberateOutcome, SpiError> {
        let deadline = run.deadline;
        let snapshot = self
            .binding
            .deliberate_snapshot(
                principal,
                request.space_id,
                request.subject_id,
                request.holder,
                DELIBERATE_PAGE_ITEMS,
            )
            .await?;
        ensure_time_left(deadline)?;
        let admitted = admitted_references(request.evidence, &snapshot);
        let payload = deliberate_payload(request, &snapshot);
        let schema = deliberate_schema();
        let prompt = compose_deliberate_prompt(lens, caps.prompt_extensions)?.rendered;
        let verdict = before_deadline(
            caps.services,
            deadline,
            reasoner.reason_structured(StructuredReasonRequest {
                task_kind: CognitiveTaskKind::Deliberate,
                system_prompt: &prompt,
                user_payload: &payload,
                output_schema: &schema,
            }),
        )
        .await?;
        ensure_time_left(deadline)?;
        let DeliberateProposal {
            recommendation,
            record,
            cited,
            cited_ids,
        } = deliberate_proposal(&verdict, request, principal, &snapshot)?;
        if let Some(lens) = lens {
            let admitted: Vec<&str> = admitted.iter().map(String::as_str).collect();
            let cited_ids: Vec<&str> = cited_ids.iter().map(String::as_str).collect();
            lens.validate_proposal(
                &ProposalDraft::Cognition {
                    recommendation: &recommendation,
                    record: record.as_ref(),
                    cited_ids: &cited_ids,
                },
                &admitted,
            )
            .map_err(SpiError::PolicyRejected)?;
        }
        ensure_time_left(deadline)?;
        let Some(record) = record else {
            let judgment = deliberate_judgment(principal, request, "no_change", &verdict, &cited)?;
            ensure_time_left(deadline)?;
            return Ok(DeliberateOutcome::NoChange { verdict, judgment });
        };
        let fallback = BoundedAutoPolicy;
        let policy: &dyn PolicyHook = caps.policy_hook.unwrap_or(&fallback);
        let decision = before_deadline(
            caps.services,
            deadline,
            policy.evaluate_settlement(SettlementDraft::Cognition { proposed: &record }),
        )
        .await?;
        match decision {
            PolicyDecision::AutoSettle => {}
            PolicyDecision::RequireHumanReview { .. } => {
                let judgment =
                    deliberate_judgment(principal, request, "needs_review", &verdict, &cited)?;
                ensure_time_left(deadline)?;
                return Ok(DeliberateOutcome::NeedsReview {
                    verdict,
                    draft: record,
                    judgment,
                });
            }
            PolicyDecision::Reject { reason } => return Err(SpiError::PolicyRejected(reason)),
        }
        let judgment = deliberate_judgment(principal, request, "settled", &verdict, &cited)?;
        let stored = serde_json::to_value(&record)
            .map_err(|error| SpiError::InvalidInput(error.to_string()))?;
        ensure_time_left(deadline)?;
        let receipt = run.receipt_key.map(|(key, digest)| CognitionReceipt {
            key: key.clone(),
            payload_digest: digest.clone(),
            verdict: verdict.clone(),
            record: record.clone(),
            judgment: judgment.clone(),
        });
        let receipt = receipt.as_ref();
        match self
            .binding
            .cognition_outcome_with_receipt(
                principal,
                request.space_id,
                request.subject_id,
                request.holder,
                snapshot.carrier_revision,
                stored,
                &cited,
                deadline,
                receipt,
            )
            .await?
        {
            CognitionCommit::Committed { mind_state_version } => Ok(DeliberateOutcome::Settled {
                verdict,
                record,
                mind_state_version,
                judgment,
            }),
            CognitionCommit::Replayed(outcome) => Ok(*outcome),
        }
    }
}

#[async_trait]
impl MindWorkflows for SpiMindWorkflows {
    async fn recall_context(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        max_tokens: NonZeroUsize,
        caps: &MindCapabilities<'_>,
    ) -> Result<ContextPack, SpiError> {
        SpiMindWorkflows::recall_context(self, principal, request, max_tokens, caps).await
    }

    async fn absorb(
        &self,
        principal: &Principal,
        request: &MemoryCaptureRequest,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<Vec<AbsorbCandidateOutcome>, SpiError> {
        SpiMindWorkflows::absorb(self, principal, request, lens, caps).await
    }

    #[cfg(feature = "deliberation")]
    async fn deliberate(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<DeliberateOutcome, SpiError> {
        SpiMindWorkflows::deliberate(self, principal, request, lens, caps).await
    }

    #[cfg(feature = "deliberation")]
    async fn deliberate_with_receipt(
        &self,
        principal: &Principal,
        request: DeliberateRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
        receipt_key: Option<(ReceiptKey, String)>,
    ) -> Result<DeliberateOutcome, SpiError> {
        self.run_deliberate(principal, request, lens, caps, receipt_key.as_ref())
            .await
    }

    async fn route_recall(
        &self,
        principal: &Principal,
        request: &crate::routing::RouteRecallRequest<'_>,
        lens: Option<&dyn DomainLens>,
        caps: &MindCapabilities<'_>,
    ) -> Result<crate::routing::RoutedPack, SpiError> {
        SpiMindWorkflows::route_recall(self, principal, request, lens, caps).await
    }

    async fn assemble_mind_frame(
        &self,
        principal: &Principal,
        request: &crate::FrameRequest<'_>,
        _deps: &crate::FrameDeps<'_>,
        now: chrono::DateTime<chrono::Utc>,
        retrieval_mod: Option<&dyn crate::RetrievalMod>,
    ) -> Result<crate::MindFrame, SpiError> {
        let session = self.authenticated_session(principal, request).await?;
        crate::frame::assemble_session(session, request, now, retrieval_mod).await
    }
}

/// Bounded evidence page one absorb decision may cite: one recall page per
/// candidate, never a second page.
const ABSORB_PAGE_ITEMS: u64 = 32;

/// Bounded subject page one deliberation reads: one recall page, never a
/// second page.
#[cfg(feature = "deliberation")]
const DELIBERATE_PAGE_ITEMS: u64 = 32;

/// One deliberation attempt's deadline plus the keyed receipt its settled append files.
#[cfg(feature = "deliberation")]
struct DeliberateRun<'a> {
    deadline: Instant,
    receipt_key: Option<&'a (ReceiptKey, String)>,
}

/// Retries after the first attempt, so a stale carrier or citation never
/// loops past three snapshots.
#[cfg(feature = "deliberation")]
const DELIBERATE_RETRIES: usize = 2;

/// The identity every visible memory record's reference carries: the record
/// kind and the Mindcore realm namespace. A basis entry naming any other pair
/// claims an identity this snapshot never admitted.
#[cfg(feature = "deliberation")]
pub(crate) const MEMORY_RECORD_IDENTITY: (&str, &str) = ("memory_record", "mindcore");

/// The longest request deadline the engine honours. A timeout is clamped here
/// before the instant is computed, so no absurd value can overflow the instant
/// and silently leave the call with no deadline at all.
const MAX_TIMEOUT: Duration = Duration::from_secs(100 * 365 * 24 * 60 * 60);

/// The request's single deadline: `timeout` clamped to [`MAX_TIMEOUT`].
///
/// The clamp keeps the deadline a real instant for any caller-supplied
/// duration; a residual instant overflow fails closed at "now" (every phase
/// refuses) rather than dropping the bound.
pub(crate) fn deadline_after(timeout: Duration) -> Instant {
    let now = Instant::now();
    now.checked_add(timeout.min(MAX_TIMEOUT))
        .or_else(|| now.checked_add(MAX_TIMEOUT))
        .unwrap_or(now)
}

/// The request's single deadline: no phase starts once it elapsed, so a
/// reasoner, lens or policy that returns late never starts the carrier write.
/// An outcome already in flight is never reported as a deadline refusal.
#[cfg(feature = "deliberation")]
fn ensure_time_left(deadline: Instant) -> Result<(), SpiError> {
    if Instant::now() >= deadline {
        return Err(SpiError::DeadlineExceeded);
    }
    Ok(())
}

/// Await one provider call under the request's deadline and drop it at expiry,
/// so a hung or late reasoner or policy surfaces as a deadline refusal instead
/// of blocking the caller forever. A provider result that is already ready is
/// kept; only a write that already began is never cancelled.
///
/// The waiting clock is the host's: `services` decides when the deadline ends,
/// and the provider future is dropped the moment it does.
pub(crate) async fn before_deadline<T>(
    services: &HostServices,
    deadline: Instant,
    work: impl Future<Output = Result<T, SpiError>>,
) -> Result<T, SpiError> {
    let mut work = Box::pin(work);
    let mut delay = services
        .timer()
        .sleep(deadline.saturating_duration_since(Instant::now()));
    poll_fn(move |cx| {
        if let Poll::Ready(outcome) = work.as_mut().poll(cx) {
            return Poll::Ready(outcome);
        }
        if delay.poll(cx).is_ready() {
            return Poll::Ready(Err(SpiError::DeadlineExceeded));
        }
        Poll::Pending
    })
    .await
}

/// Output schema handed to the reasoner. The workflow validates the reply and
/// every cited id itself; the schema only describes the closed shape.
fn absorb_schema() -> Value {
    let evidence = json!({ "type": "array", "items": { "type": "string" } });
    json!({
        "type": "object",
        "oneOf": [
            {
                "type": "object",
                "properties": {
                    "action": { "const": "promote" },
                    "evidence_ids": evidence.clone(),
                },
                "required": ["action", "evidence_ids"],
                "additionalProperties": false,
            },
            {
                "type": "object",
                "properties": {
                    "action": { "const": "update" },
                    "record_id": { "type": "string" },
                    "evidence_ids": evidence.clone(),
                },
                "required": ["action", "record_id", "evidence_ids"],
                "additionalProperties": false,
            },
            {
                "type": "object",
                "properties": {
                    "action": { "const": "fragment" },
                    "fragments": {
                        "type": "array",
                        "minItems": 2,
                        "items": {
                            "type": "object",
                            "properties": {
                                "kind": { "type": "string" },
                                "text": { "type": "string" },
                            },
                            "required": ["kind", "text"],
                            "additionalProperties": false,
                        },
                    },
                    "evidence_ids": evidence.clone(),
                },
                "required": ["action", "fragments", "evidence_ids"],
                "additionalProperties": false,
            },
            {
                "type": "object",
                "properties": {
                    "action": { "const": "drop" },
                    "rationale": { "type": "string" },
                    "evidence_ids": evidence.clone(),
                },
                "required": ["action", "rationale", "evidence_ids"],
                "additionalProperties": false,
            },
            {
                "type": "object",
                "properties": {
                    "action": { "const": "escalate" },
                    "rationale": { "type": "string" },
                    "evidence_ids": evidence,
                },
                "required": ["action", "rationale", "evidence_ids"],
                "additionalProperties": false,
            },
        ],
    })
}

/// The fixed skeleton plus a lens's named domain-guidance block, inserted
/// after the instructions for a workflow's task kind.
pub(crate) fn task_prompt(
    skeleton: &str,
    task_kind: CognitiveTaskKind,
    lens: Option<&dyn DomainLens>,
) -> String {
    let Some(lens) = lens else {
        return skeleton.to_string();
    };
    let LensOutput {
        persona_and_stance,
        salience_criteria,
        evidence_bar,
        redlines,
    } = lens.describe(task_kind);
    let mut prompt = format!(
        "{skeleton}\n\n## Domain guidance\nPersona and stance: {persona_and_stance}\n\
         Salience criteria: {salience_criteria}\nEvidence bar: {evidence_bar}\nRedlines:\n"
    );
    for redline in redlines {
        prompt.push_str(&format!("- {redline}\n"));
    }
    prompt
}

/// Closed output schema for consolidation: one object with an `items` array
/// of 1..=32 closed items.
fn consolidate_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    let required_strings = json!({
        "type": "array",
        "minItems": 1,
        "items": { "type": "string" },
    });
    json!({
        "type": "object",
        "properties": {
            "items": {
                "type": "array",
                "minItems": 1,
                "maxItems": CONSOLIDATE_MAX_ITEMS,
                "items": {
                    "oneOf": [
                        {
                            "type": "object",
                            "properties": {
                                "action": { "const": "distill_knowledge" },
                                "canonical_name": { "type": "string" },
                                "summary": { "type": "string" },
                                "entry_type": { "const": "fact" },
                                "cited_record_ids": required_strings.clone(),
                                "supersedes_entry_id": { "type": "string" },
                            },
                            "required": [
                                "action",
                                "canonical_name",
                                "summary",
                                "entry_type",
                                "cited_record_ids",
                            ],
                            "additionalProperties": false,
                        },
                        {
                            "type": "object",
                            "properties": {
                                "action": { "const": "append_cognition" },
                                "record": { "type": "object" },
                                "cited_ids": required_strings.clone(),
                            },
                            "required": ["action", "record", "cited_ids"],
                            "additionalProperties": false,
                        },
                        {
                            "type": "object",
                            "properties": {
                                "action": { "const": "escalate" },
                                "rationale": { "type": "string" },
                                "cited_ids": strings,
                            },
                            "required": ["action", "rationale", "cited_ids"],
                            "additionalProperties": false,
                        },
                        {
                            "type": "object",
                            "properties": {
                                "action": { "const": "no_change" },
                            },
                            "required": ["action"],
                            "additionalProperties": false,
                        },
                    ],
                },
            },
        },
        "required": ["items"],
        "additionalProperties": false,
    })
}

/// One validated consolidation item before policy and lens evaluation.
enum ConsolidateItem {
    Distill {
        entry: Box<KnowledgeEntry>,
        cited_record_ids: Vec<String>,
        supersedes_entry_id: Option<String>,
        expected_superseded_revision: Option<u64>,
    },
    Append {
        record: Box<CognitionRecord>,
        cited_ids: Vec<String>,
    },
    Escalate {
        escalation: ConsolidateEscalation,
    },
    NoChange,
}

const CONSOLIDATE_MAX_ITEMS: usize = 32;
const CONSOLIDATE_SIMILARITY_THRESHOLD: f64 = 0.75;
const CONSOLIDATE_LEXICAL_THRESHOLD: f64 = 0.25;

/// Largest slice of carrier cognition history serialized into a reasoner payload.
/// SQLite keeps the full append log; prompts carry only the most recent window.
pub const CONSOLIDATE_COGNITION_HISTORY_LIMIT: usize = 64;

/// The newest `CONSOLIDATE_COGNITION_HISTORY_LIMIT` carrier records, oldest first.
fn bounded_cognition(cognition: &[Value]) -> &[Value] {
    let start = cognition
        .len()
        .saturating_sub(CONSOLIDATE_COGNITION_HISTORY_LIMIT);
    &cognition[start..]
}

/// Embed the live consolidation page outside any transaction and prefer the
/// stored vectors the binding serves; `None` degrades to lexical clustering.
async fn consolidate_record_vectors(
    binding: &dyn WorkflowBinding,
    principal: &Principal,
    space_id: &str,
    request: &ConsolidateRequest<'_>,
    snapshot: &ConsolidateSnapshot,
    live_records: &[&RetainedRecord],
    caps: &MindCapabilities<'_>,
) -> Result<Option<Vec<Option<Vec<f32>>>>, SpiError> {
    let Some(embedder) = caps.embedder else {
        return Ok(None);
    };
    if live_records.is_empty() {
        return Ok(None);
    }
    let Some(identity) = embedder.identity() else {
        return Ok(None);
    };
    let texts: Vec<String> = live_records
        .iter()
        .map(|record| record_text(record).to_string())
        .collect();
    let fresh = match embedder.embed_batch(&texts).await {
        Ok(vectors) => Some(checked_vectors(vectors, texts.len(), identity)?),
        Err(SpiError::EmbeddingsUnavailable) => None,
        Err(error) => return Err(error),
    };
    let Some(fresh) = fresh else {
        return Ok(None);
    };
    let expected = page_fact(&snapshot.records);
    let stored = match binding
        .consolidate_vectors(
            principal,
            space_id,
            request.subject_id,
            request.context,
            request.max_records,
            request.cursor,
            identity,
            &expected,
        )
        .await
    {
        Ok(page) => {
            let aligned = page
                .iter()
                .map(|row| {
                    (
                        record_id(&row.record).to_string(),
                        record_revision(&row.record),
                    )
                })
                .eq(expected.iter().cloned());
            if !aligned {
                return Err(revision_conflict());
            }
            Some(page)
        }
        Err(SpiError::EmbeddingsUnavailable) => None,
        Err(SpiError::Settlement(reject))
            if reject.code == SpokeRejectCode::CapabilityPortMissing =>
        {
            None
        }
        Err(error) => return Err(error),
    };
    let stored_by_id: HashMap<String, Option<Vec<f32>>> = stored
        .unwrap_or_default()
        .into_iter()
        .map(|row| (record_id(&row.record).to_string(), row.vector))
        .collect();
    let mut vectors = Vec::with_capacity(live_records.len());
    for (index, record) in live_records.iter().enumerate() {
        let vector = stored_by_id
            .get(record_id(record))
            .cloned()
            .flatten()
            .or_else(|| fresh.get(index).cloned());
        vectors.push(vector);
    }
    Ok(Some(vectors))
}

/// Deterministic greedy topic clustering: cosine similarity when vectors are
/// available, token overlap otherwise. Every record lands in exactly one cluster.
fn consolidate_clusters(
    records: &[&RetainedRecord],
    vectors: Option<&[Option<Vec<f32>>]>,
) -> Vec<Vec<usize>> {
    let token_sets: Vec<HashSet<String>> = records
        .iter()
        .map(|record| terms_of(record_text(record)).into_iter().collect())
        .collect();
    let mut clusters: Vec<Vec<usize>> = Vec::new();
    let mut representatives: Vec<usize> = Vec::new();
    for index in 0..records.len() {
        let mut matched = None;
        for (cluster_index, representative) in representatives.iter().enumerate() {
            let similar = match vectors.and_then(|vectors| {
                match (
                    vectors.get(index).and_then(Option::as_deref),
                    vectors.get(*representative).and_then(Option::as_deref),
                ) {
                    (Some(left), Some(right)) => Some(cosine(left, right)),
                    _ => None,
                }
            }) {
                Some(similarity) => similarity >= CONSOLIDATE_SIMILARITY_THRESHOLD,
                None => {
                    lexical_similarity(&token_sets[index], &token_sets[*representative])
                        >= CONSOLIDATE_LEXICAL_THRESHOLD
                }
            };
            if similar {
                matched = Some(cluster_index);
                break;
            }
        }
        match matched {
            Some(cluster_index) => clusters[cluster_index].push(index),
            None => {
                representatives.push(index);
                clusters.push(vec![index]);
            }
        }
    }
    clusters
}

fn lexical_similarity(left: &HashSet<String>, right: &HashSet<String>) -> f64 {
    if left.is_empty() || right.is_empty() {
        return 0.0;
    }
    let intersection = left.intersection(right).count() as f64;
    let union = (left.len() + right.len()) as f64 - intersection;
    if union == 0.0 {
        0.0
    } else {
        intersection / union
    }
}

/// The union of admitted live Memory record ids and admitted Knowledge entry ids.
fn admitted_consolidate_ids(
    live_records: &[&RetainedRecord],
    knowledge: &[KnowledgeEntry],
) -> Vec<String> {
    let mut ids = Vec::new();
    for record in live_records {
        let id = record_id(record);
        if !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    }
    for entry in knowledge {
        if !ids.iter().any(|known| known == &entry.entry_id) {
            ids.push(entry.entry_id.clone());
        }
    }
    ids
}

fn placement_scope_matches(left: &PlacementScope, right: &RetainedPlacementScope) -> bool {
    match (left, right) {
        (PlacementScope::Shared, RetainedPlacementScope::Shared) => true,
        (PlacementScope::Context(left), RetainedPlacementScope::Context(right)) => {
            left.as_str() == right.as_str()
        }
        _ => false,
    }
}

fn knowledge_entry_extension(entry: &KnowledgeEntry, key: &str) -> Option<String> {
    let value = serde_json::to_value(entry).ok()?;
    value
        .pointer(&format!("/extensions/mindcore/{key}"))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// Validate the closed consolidation reply and stamp every accepted item.
/// Any malformed item fails the whole reply closed with zero proposals.
async fn consolidate_items(
    reply: &Value,
    request: &ConsolidateRequest<'_>,
    space_id: &str,
    snapshot: &ConsolidateSnapshot,
    binding: &dyn WorkflowBinding,
    principal: &Principal,
) -> Result<Vec<ConsolidateItem>, SpiError> {
    let live_ids: HashSet<String> = snapshot
        .records
        .iter()
        .filter(|record| matches!(record, RetainedRecord::LiveRecord(_)))
        .map(|record| record_id(record).to_string())
        .collect();
    let live_shared: HashMap<String, bool> = snapshot
        .records
        .iter()
        .filter_map(|record| match record {
            RetainedRecord::LiveRecord(live) => Some((
                live.record_id.as_str().to_string(),
                matches!(live.scope, RetainedPlacementScope::Shared),
            )),
            RetainedRecord::TombstonedRecord(_) => None,
        })
        .collect();
    let knowledge_ids: HashSet<&str> = snapshot
        .knowledge
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect();
    let admitted_evidence: HashSet<String> = live_ids
        .iter()
        .cloned()
        .chain(knowledge_ids.iter().map(|id| (*id).to_string()))
        .collect();
    let object = reply
        .as_object()
        .ok_or_else(|| invalid_verdict("the consolidation reply is not an object"))?;
    if let Some(unexpected) = object.keys().find(|member| member.as_str() != "items") {
        return Err(invalid_verdict(format!(
            "the consolidation reply carries {unexpected}"
        )));
    }
    let items = object
        .get("items")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_verdict("the consolidation reply names no items array"))?;
    if items.is_empty() {
        return Err(invalid_verdict("the consolidation reply carries no items"));
    }
    if items.len() > CONSOLIDATE_MAX_ITEMS {
        return Err(invalid_verdict(format!(
            "the consolidation reply carries {} items; the limit is {CONSOLIDATE_MAX_ITEMS}",
            items.len()
        )));
    }
    let mut accepted = Vec::with_capacity(items.len());
    for item in items {
        let object = item
            .as_object()
            .ok_or_else(|| invalid_verdict("a consolidation item is not an object"))?;
        let action = object
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid_verdict("a consolidation item names no action"))?;
        let allowed: &[&str] = match action {
            "distill_knowledge" => &[
                "action",
                "canonical_name",
                "summary",
                "entry_type",
                "cited_record_ids",
                "supersedes_entry_id",
            ],
            "append_cognition" => &["action", "record", "cited_ids"],
            "escalate" => &["action", "rationale", "cited_ids"],
            "no_change" => &["action"],
            other => {
                return Err(invalid_verdict(format!(
                    "{other} is not a consolidation action"
                )))
            }
        };
        if let Some(unexpected) = object
            .keys()
            .find(|member| !allowed.contains(&member.as_str()))
        {
            return Err(invalid_verdict(format!(
                "a {action} item carries {unexpected}"
            )));
        }
        match action {
            "distill_knowledge" => {
                if matches!(request.target, ConsolidateTarget::Cognition) {
                    return Err(invalid_verdict(
                        "distill_knowledge is not allowed for target cognition",
                    ));
                }
                let canonical_name = required_text(object, "canonical_name")?;
                let summary = required_text(object, "summary")?;
                let entry_type = object
                    .get("entry_type")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        invalid_verdict("a distill_knowledge item names no entry_type")
                    })?;
                if entry_type != "fact" {
                    return Err(invalid_verdict(format!(
                        "distill_knowledge entry_type must be fact, not {entry_type}"
                    )));
                }
                let cited_record_ids = citations(object, "cited_record_ids", &live_ids)?;
                if cited_record_ids.is_empty() {
                    return Err(invalid_verdict(
                        "distill_knowledge must cite at least one record",
                    ));
                }
                if cited_record_ids
                    .iter()
                    .any(|id| live_shared.get(id).is_some_and(|shared| !*shared))
                {
                    accepted.push(ConsolidateItem::Escalate {
                        escalation: ConsolidateEscalation {
                            rationale: "restricted Memory content cannot be widened into \
                                        Mind-wide Knowledge"
                                .to_string(),
                            cited_ids: cited_record_ids,
                            proposed_action: Some("distill_knowledge".to_string()),
                            proposed_draft: None,
                        },
                    });
                    continue;
                }
                // Identical evidence converges on one entry id across cycles and keys.
                let mut canonical_cited = cited_record_ids.clone();
                canonical_cited.sort();
                let digest = blake3::hash(
                    format!(
                        "{space_id}|{}|{}",
                        request.subject_id,
                        canonical_cited.join(",")
                    )
                    .as_bytes(),
                );
                let hex = digest.to_hex().to_string();
                let entry_id = format!("ke_consolidate_{}", &hex[..16]);
                let mut expected_superseded_revision = None;
                let supersedes_entry_id = match object.get("supersedes_entry_id") {
                    None => None,
                    Some(value) => {
                        let id = value
                            .as_str()
                            .filter(|id| !id.trim().is_empty())
                            .ok_or_else(|| {
                                invalid_verdict("supersedes_entry_id must be a nonempty string")
                            })?;
                        if id.starts_with("spec.") {
                            return Err(invalid_verdict(format!(
                                "supersedes_entry_id {id} is not a live admitted knowledge entry"
                            )));
                        }
                        if knowledge_ids.contains(id) {
                            if let Some(target) =
                                snapshot.knowledge.iter().find(|entry| entry.entry_id == id)
                            {
                                let subject_matches =
                                    knowledge_entry_extension(target, "consolidated_subject_id")
                                        .is_none_or(|subject| subject == request.subject_id);
                                let visibility_matches =
                                    knowledge_entry_extension(target, "consolidated_visibility")
                                        .is_none_or(|visibility| visibility == "shared");
                                if !subject_matches || !visibility_matches {
                                    accepted.push(ConsolidateItem::Escalate {
                                        escalation: ConsolidateEscalation {
                                            rationale: format!(
                                                "Knowledge entry {id} belongs to another \
                                                 consolidation scope and cannot be superseded"
                                            ),
                                            cited_ids: cited_record_ids.clone(),
                                            proposed_action: Some("distill_knowledge".to_string()),
                                            proposed_draft: None,
                                        },
                                    });
                                    continue;
                                }
                                expected_superseded_revision = target.revision;
                            }
                        } else {
                            let retired_to = binding
                                .retired_knowledge_superseded_by(principal, space_id, id)
                                .await?;
                            if retired_to.as_deref() != Some(entry_id.as_str()) {
                                return Err(invalid_verdict(format!(
                                    "supersedes_entry_id {id} is not a live admitted knowledge \
                                     entry"
                                )));
                            }
                        }
                        Some(id.to_string())
                    }
                };
                let entry_value = json!({
                    "schema_version": 1,
                    "entry_id": entry_id,
                    "entry_type": "fact",
                    "canonical_name": canonical_name,
                    "status": "confirmed",
                    "body": { "summary": summary },
                    "source_anchor": {
                        "schema_version": 1,
                        "source_id": format!("memory:{}", cited_record_ids[0]),
                        "extensions": {
                            "mindcore": {
                                "consolidated_from_record_ids": &cited_record_ids,
                            },
                        },
                    },
                    "extensions": {
                        "mindcore": {
                            "consolidated_from_record_ids": &cited_record_ids,
                            "consolidation_methodology": CONSOLIDATE_METHODOLOGY,
                            "consolidation_key": request.idempotency_key,
                            "consolidated_subject_id": request.subject_id,
                            "consolidated_visibility": "shared",
                        },
                    },
                });
                let entry: KnowledgeEntry =
                    serde_json::from_value(entry_value).map_err(|error| {
                        invalid_verdict(format!(
                            "the distilled knowledge entry does not decode: {error}"
                        ))
                    })?;
                accepted.push(ConsolidateItem::Distill {
                    entry: Box::new(entry),
                    cited_record_ids,
                    supersedes_entry_id,
                    expected_superseded_revision,
                });
            }
            "append_cognition" => {
                if matches!(request.target, ConsolidateTarget::Knowledge) {
                    return Err(invalid_verdict(
                        "append_cognition is not allowed for target knowledge",
                    ));
                }
                let cited_ids = citations(object, "cited_ids", &admitted_evidence)?;
                if cited_ids.is_empty() {
                    return Err(invalid_verdict(
                        "append_cognition must cite at least one id",
                    ));
                }
                if cited_ids
                    .iter()
                    .any(|id| live_shared.get(id).is_some_and(|shared| !*shared))
                {
                    accepted.push(ConsolidateItem::Escalate {
                        escalation: ConsolidateEscalation {
                            rationale: "restricted Memory content cannot be widened into \
                                        Mind-wide cognition"
                                .to_string(),
                            cited_ids,
                            proposed_action: Some("append_cognition".to_string()),
                            proposed_draft: None,
                        },
                    });
                    continue;
                }
                let record_value = object
                    .get("record")
                    .ok_or_else(|| invalid_verdict("an append_cognition item carries no record"))?;
                let record_object = record_value.as_object().ok_or_else(|| {
                    invalid_verdict("the append_cognition record is not an object")
                })?;
                record_object
                    .get("record_id")
                    .and_then(Value::as_str)
                    .filter(|id| !id.trim().is_empty())
                    .ok_or_else(|| {
                        invalid_verdict("the append_cognition record names no record_id")
                    })?;
                let evidence = record_object
                    .get("basis")
                    .and_then(|basis| basis.get("evidence"))
                    .and_then(Value::as_array)
                    .ok_or_else(|| {
                        invalid_verdict(
                            "the append_cognition record carries no basis.evidence array",
                        )
                    })?;
                let mut evidence_ids = HashSet::with_capacity(evidence.len());
                for reference in evidence {
                    let id = reference
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|id| !id.trim().is_empty())
                        .ok_or_else(|| invalid_verdict("a basis.evidence entry names no id"))?;
                    if !evidence_ids.insert(id.to_string()) {
                        return Err(invalid_verdict(format!(
                            "basis.evidence id {id} appears twice"
                        )));
                    }
                }
                let cited_set: HashSet<String> = cited_ids.iter().cloned().collect();
                if evidence_ids != cited_set {
                    return Err(invalid_verdict("basis.evidence ids do not match cited_ids"));
                }
                if let Some(carrier_id) = snapshot
                    .carrier_holder
                    .as_ref()
                    .and_then(|holder| holder.get("id"))
                    .and_then(Value::as_str)
                {
                    if let Some(violation) =
                        mindcore_base::cognition::carrier_record_violation(record_value, carrier_id)
                    {
                        return Err(invalid_verdict(format!(
                            "the proposed cognition record violates the carrier holder: {violation}"
                        )));
                    }
                }
                match validate_cognition_record(record_value) {
                    SpokeResult::Ok(()) => {}
                    SpokeResult::Reject(reject) => {
                        return Err(invalid_verdict(format!(
                            "the proposed cognition record was rejected ({}): {}",
                            reject.code, reject.message
                        )))
                    }
                }
                let record: CognitionRecord = serde_json::from_value(record_value.clone())
                    .map_err(|error| {
                        invalid_verdict(format!(
                            "the proposed cognition record does not decode: {error}"
                        ))
                    })?;
                accepted.push(ConsolidateItem::Append {
                    record: Box::new(record),
                    cited_ids,
                });
            }
            "escalate" => {
                let rationale = required_text(object, "rationale")?;
                let cited_ids = citations(object, "cited_ids", &admitted_evidence)?;
                accepted.push(ConsolidateItem::Escalate {
                    escalation: ConsolidateEscalation {
                        rationale: rationale.to_string(),
                        cited_ids,
                        proposed_action: None,
                        proposed_draft: None,
                    },
                });
            }
            "no_change" => accepted.push(ConsolidateItem::NoChange),
            _ => unreachable!("matched above"),
        }
    }
    Ok(accepted)
}

fn required_text<'a>(object: &'a Map<String, Value>, field: &str) -> Result<&'a str, SpiError> {
    object
        .get(field)
        .and_then(Value::as_str)
        .filter(|text| !text.trim().is_empty())
        .ok_or_else(|| invalid_verdict(format!("a consolidation item carries no valid {field}")))
}

fn citations(
    object: &Map<String, Value>,
    field: &str,
    admitted: &HashSet<String>,
) -> Result<Vec<String>, SpiError> {
    let values = object
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_verdict(format!("a consolidation item names no {field} array")))?;
    let mut ids: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        let id = value
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid_verdict(format!("a {field} entry is not a nonempty string")))?;
        if !admitted.contains(id) {
            return Err(invalid_verdict(format!(
                "{field} id {id} is not admitted to this consolidation"
            )));
        }
        if ids.iter().any(|known| known == id) {
            return Err(invalid_verdict(format!("{field} id {id} appears twice")));
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

/// Output schema handed to the deliberate reasoner. The workflow validates
/// the reply and every cited id itself; the inner record is validated by the
/// pinned cognition schema after the workflow stamps its own fields.
#[cfg(feature = "deliberation")]
fn deliberate_schema() -> Value {
    let strings = json!({ "type": "array", "items": { "type": "string" } });
    json!({
        "type": "object",
        "properties": {
            "recommendation": {
                "oneOf": [
                    {
                        "type": "object",
                        "properties": { "kind": { "const": "none" } },
                        "required": ["kind"],
                        "additionalProperties": false,
                    },
                    {
                        "type": "object",
                        "properties": {
                            "kind": { "const": "promote" },
                            "target_kind": { "type": "string" },
                        },
                        "required": ["kind", "target_kind"],
                        "additionalProperties": false,
                    },
                ],
            },
            "rationale": { "type": "string" },
            "evidence_ids": strings.clone(),
            "record_ids": strings,
            "record": { "type": "object" },
        },
        "required": ["recommendation", "rationale", "evidence_ids", "record_ids"],
        "additionalProperties": false,
    })
}

/// One validated deliberation verdict, with everything the workflow will
/// settle or revalidate.
#[cfg(feature = "deliberation")]
struct DeliberateProposal {
    recommendation: Recommendation,
    record: Option<CognitionRecord>,
    cited: Vec<CitedRecord>,
    cited_ids: Vec<String>,
}

/// Every reference a verdict may cite: the supplied evidence ids plus the
/// memory and cognition records this snapshot made visible.
#[cfg(feature = "deliberation")]
fn admitted_references(evidence: &[Evidence<'_>], snapshot: &DeliberateSnapshot) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    let mut admit = |id: &str| {
        if !ids.iter().any(|known| known == id) {
            ids.push(id.to_string());
        }
    };
    for item in evidence {
        admit(item.id);
    }
    for record in &snapshot.records {
        admit(record_id(record));
    }
    for record in &snapshot.cognition {
        if let Some(id) = record.get("record_id").and_then(Value::as_str) {
            admit(id);
        }
    }
    ids
}

/// The reasoner payload: the admitted evidence as data, beside the visible
/// memory page, the visible cognition records and the target.
#[cfg(feature = "deliberation")]
fn deliberate_payload(request: &DeliberateRequest<'_>, snapshot: &DeliberateSnapshot) -> String {
    let evidence: Vec<Value> = request
        .evidence
        .iter()
        .map(|item| json!({ "evidence_id": item.id, "text": item.text }))
        .collect();
    let records: Vec<Value> = snapshot
        .records
        .iter()
        .map(|record| json!({ "record_id": record_id(record), "text": record_text(record) }))
        .collect();
    json!({
        "target": request.target,
        "holder": request.holder,
        "evidence": evidence,
        "records": records,
        "cognition": bounded_cognition(&snapshot.cognition),
        "mind_state": snapshot.mind_state,
    })
    .to_string()
}

/// Validate the closed verdict shape, every cited reference and the proposed
/// record, stamping the workflow-owned fields from trusted inputs.
#[cfg(feature = "deliberation")]
fn deliberate_proposal(
    verdict: &Value,
    request: &DeliberateRequest<'_>,
    principal: &Principal,
    snapshot: &DeliberateSnapshot,
) -> Result<DeliberateProposal, SpiError> {
    let object = verdict
        .as_object()
        .ok_or_else(|| invalid_verdict("the verdict is not an object"))?;
    let allowed = [
        "recommendation",
        "rationale",
        "evidence_ids",
        "record_ids",
        "record",
    ];
    if let Some(unexpected) = object
        .keys()
        .find(|member| !allowed.contains(&member.as_str()))
    {
        return Err(invalid_verdict(format!("the verdict carries {unexpected}")));
    }
    if !object
        .get("rationale")
        .and_then(Value::as_str)
        .is_some_and(|rationale| !rationale.trim().is_empty())
    {
        return Err(invalid_verdict("the verdict carries no rationale"));
    }
    let recommendation = deliberate_recommendation(object)?;
    let (cited, cited_ids) = deliberate_citations(object, request, snapshot)?;
    validate_citation_anchors(&cited, snapshot)?;
    let record = match recommendation {
        Recommendation::None => None,
        Recommendation::Promote { .. } => {
            let draft = object
                .get("record")
                .ok_or_else(|| invalid_verdict("a promotion carries no record"))?;
            validate_basis(draft, snapshot, &cited)?;
            Some(stamp_cognition_record(draft, request, principal)?)
        }
    };
    Ok(DeliberateProposal {
        recommendation,
        record,
        cited,
        cited_ids,
    })
}

/// Every memory citation a judgment carries must be anchored. A `none` verdict still
/// builds a judgment whose evidence names its cited records, so the check is unconditional.
#[cfg(feature = "deliberation")]
fn validate_citation_anchors(
    cited: &[CitedRecord],
    snapshot: &DeliberateSnapshot,
) -> Result<(), SpiError> {
    for citation in cited {
        if let Some(record) = snapshot
            .records
            .iter()
            .find(|record| record_id(record) == citation.record_id.as_str())
        {
            if !record_carries_anchor(record) {
                return Err(invalid_verdict(format!(
                    "record id {} carries no source anchor",
                    citation.record_id
                )));
            }
        }
    }
    Ok(())
}

/// Every persisted basis reference must name the exact visible memory record it
/// claims — kind, namespace and id — and be one of the verdict's own record
/// citations, whose revisions the commit revalidates. An id with a fabricated
/// kind/namespace, or one the verdict never cited, names no source the write
/// transaction can recheck.
#[cfg(feature = "deliberation")]
fn validate_basis(
    draft: &Value,
    snapshot: &DeliberateSnapshot,
    cited: &[CitedRecord],
) -> Result<(), SpiError> {
    for reference in draft
        .get("basis")
        .and_then(|basis| basis.get("evidence"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
    {
        let field = |name: &str| {
            reference
                .get(name)
                .and_then(Value::as_str)
                .unwrap_or_default()
        };
        let (id, kind, namespace) = (field("id"), field("kind"), field("namespace"));
        if (kind, namespace) != MEMORY_RECORD_IDENTITY {
            return Err(invalid_verdict(format!(
                "basis evidence {kind}:{namespace}:{id} is not a {}:{} reference",
                MEMORY_RECORD_IDENTITY.0, MEMORY_RECORD_IDENTITY.1
            )));
        }
        if !snapshot
            .records
            .iter()
            .any(|record| record_id(record) == id)
        {
            return Err(invalid_verdict(format!(
                "basis evidence id {id} is not visible to this deliberation"
            )));
        }
        if !cited.iter().any(|record| record.record_id == id) {
            return Err(invalid_verdict(format!(
                "basis evidence id {id} is not cited in record_ids"
            )));
        }
    }
    Ok(())
}

/// The structured recommendation of one verdict.
#[cfg(feature = "deliberation")]
fn deliberate_recommendation(object: &Map<String, Value>) -> Result<Recommendation, SpiError> {
    let recommendation = object
        .get("recommendation")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid_verdict("the verdict names no recommendation"))?;
    match recommendation.get("kind").and_then(Value::as_str) {
        Some("none") => {
            if recommendation.len() != 1 || object.contains_key("record") {
                return Err(invalid_verdict("a none recommendation carries no record"));
            }
            Ok(Recommendation::None)
        }
        Some("promote") => {
            if recommendation.len() != 2 {
                return Err(invalid_verdict(
                    "a promote recommendation carries kind and target_kind",
                ));
            }
            let target_kind = recommendation
                .get("target_kind")
                .and_then(Value::as_str)
                .filter(|kind| !kind.trim().is_empty())
                .ok_or_else(|| invalid_verdict("a promotion names no target_kind"))?;
            Ok(Recommendation::Promote {
                target_kind: target_kind.to_string(),
            })
        }
        Some(other) => Err(invalid_verdict(format!("{other} is not a recommendation"))),
        None => Err(invalid_verdict("the recommendation names no kind")),
    }
}

/// The exact references the verdict cites, each checked against the allowlist
/// the snapshot authorized; a memory record is citable only when it carries the
/// capture anchor its `Judgment.evidence` entry will claim.
#[cfg(feature = "deliberation")]
fn deliberate_citations(
    object: &Map<String, Value>,
    request: &DeliberateRequest<'_>,
    snapshot: &DeliberateSnapshot,
) -> Result<(Vec<CitedRecord>, Vec<String>), SpiError> {
    let mut cited = Vec::new();
    let mut cited_ids = Vec::new();
    for id in string_ids(object, "evidence_ids")? {
        if !request.evidence.iter().any(|item| item.id == id) {
            return Err(invalid_verdict(format!(
                "evidence id {id} was not supplied to this deliberation"
            )));
        }
        cited_ids.push(id);
    }
    for id in string_ids(object, "record_ids")? {
        match snapshot
            .records
            .iter()
            .find(|record| record_id(record) == id)
        {
            Some(record) => cited.push(CitedRecord {
                record_id: id.clone(),
                revision: record_revision(record),
            }),
            None if snapshot.cognition.iter().any(|record| {
                record.get("record_id").and_then(Value::as_str) == Some(id.as_str())
            }) => {}
            None => {
                return Err(invalid_verdict(format!(
                    "record id {id} is not visible to this deliberation"
                )))
            }
        }
        cited_ids.push(id);
    }
    Ok((cited, cited_ids))
}

/// `field`: unique nonempty ids, never repeated.
#[cfg(feature = "deliberation")]
fn string_ids(object: &Map<String, Value>, field: &str) -> Result<Vec<String>, SpiError> {
    let values = object
        .get(field)
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_verdict(format!("the verdict names no {field} array")))?;
    let mut ids: Vec<String> = Vec::with_capacity(values.len());
    for value in values {
        let id = value
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid_verdict(format!("a {field} entry is not a nonempty string")))?;
        if ids.iter().any(|known| known == id) {
            return Err(invalid_verdict(format!("{field} entry {id} appears twice")));
        }
        ids.push(id.to_string());
    }
    Ok(ids)
}

/// Stamp the workflow-owned fields onto the proposed record, then validate it
/// against the pinned cognition schema. The model supplies only content; the
/// identity, holder, target, context, timestamps and view are trusted inputs.
#[cfg(feature = "deliberation")]
fn stamp_cognition_record(
    draft: &Value,
    request: &DeliberateRequest<'_>,
    principal: &Principal,
) -> Result<CognitionRecord, SpiError> {
    let mut record = draft
        .as_object()
        .cloned()
        .ok_or_else(|| invalid_verdict("the proposed record is not an object"))?;
    let Some(context_id) = request.assessment_context_id.or(request.subject_id) else {
        return Err(SpiError::InvalidInput(
            "the request names neither an assessment context nor a subject to derive it from"
                .to_string(),
        ));
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let stamped = [
        ("record_id", Value::String(new_record_id(request)?)),
        ("holder", render_value(request.holder)?),
        ("target", render_value(request.target)?),
        (
            "assessor",
            json!({
                "kind": "principal",
                "namespace": "mindcore",
                "id": principal.principal_id.as_str(),
            }),
        ),
        (
            "assessment_context",
            json!({
                "context_id": context_id,
            }),
        ),
        ("assessed_at", Value::String(now.clone())),
        ("effective_at", Value::String(now)),
        ("view", Value::String("current".to_string())),
        ("extensions", Value::Object(Map::new())),
    ];
    for (field, value) in stamped {
        record.insert(field.to_string(), value);
    }
    let record = Value::Object(record);
    if let SpokeResult::Reject(reject) = validate_cognition_record(&record) {
        if request.assessment_context_id.is_some()
            && validates_with_derived_context(&record, request)
        {
            return Err(SpiError::InvalidInput(format!(
                "assessment_context_id is not a valid context: {}",
                reject.message
            )));
        }
        return Err(invalid_verdict(format!(
            "the proposed record was rejected ({}): {}",
            reject.code, reject.message
        )));
    }
    serde_json::from_value(record)
        .map_err(|error| invalid_verdict(format!("the proposed record does not decode: {error}")))
}

/// Whether the record validates with the assessment context derived from the
/// subject, as a request that supplied none would have stamped it. A subjectless
/// request derives nothing, so its supplied context never gets this fallback.
#[cfg(feature = "deliberation")]
fn validates_with_derived_context(record: &Value, request: &DeliberateRequest<'_>) -> bool {
    let Some(subject_id) = request.subject_id else {
        return false;
    };
    let mut derived = record.clone();
    let Some(context) = derived
        .get_mut("assessment_context")
        .and_then(Value::as_object_mut)
    else {
        return false;
    };
    context.insert(
        "context_id".to_string(),
        Value::String(subject_id.to_string()),
    );
    !matches!(validate_cognition_record(&derived), SpokeResult::Reject(_))
}

/// A fresh record id: the workflow clock plus a digest of the trusted target
/// identity, unique within this carrier without a stored counter.
#[cfg(feature = "deliberation")]
fn new_record_id(request: &DeliberateRequest<'_>) -> Result<String, SpiError> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let digest = match jcs_sha256_hex(&json!({
        "space_id": request.space_id,
        "subject_id": request.subject_id,
        "holder": request.holder,
        "target": request.target,
    })) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return Err(SpiError::InvalidInput(reject.message)),
    };
    Ok(format!("cog_{nanos:x}_{}", &digest[..16]))
}

#[cfg(feature = "deliberation")]
fn render_value<T: Serialize>(value: &T) -> Result<Value, SpiError> {
    serde_json::to_value(value).map_err(|error| SpiError::InvalidInput(error.to_string()))
}

/// A definite stale-revision conflict: no effect committed, so a fresh attempt
/// over a fresh snapshot can succeed.
#[cfg(feature = "deliberation")]
fn stale_revision(error: &SpiError) -> bool {
    matches!(
        error,
        SpiError::Settlement(reject)
            if matches!(
                reject.code,
                SpokeRejectCode::RevisionConflict | SpokeRejectCode::StoredRevisionStale
            )
    )
}

/// One atomic fragment emitted by an `absorb` `fragment` decision.
struct AbsorbFragment {
    kind: String,
    text: String,
}

/// One validated settle-or-not decision over the prompted page, with the page
/// records it rests on.
enum AbsorbAction {
    Promote {
        cited: Vec<CitedRecord>,
    },
    Update {
        record_id: String,
        revision: u64,
        cited: Vec<CitedRecord>,
    },
    Fragment {
        fragments: Vec<AbsorbFragment>,
        cited: Vec<CitedRecord>,
    },
    Dismiss {
        wire_action: &'static str,
        rationale: String,
        cited: Vec<CitedRecord>,
    },
    Escalate {
        rationale: String,
        cited: Vec<CitedRecord>,
    },
}

impl AbsorbAction {
    /// The wire action the decision maps to.
    fn kind(&self) -> &'static str {
        match self {
            Self::Promote { .. } => "promote",
            Self::Update { .. } => "update",
            Self::Fragment { .. } => "fragment",
            Self::Dismiss { wire_action, .. } => wire_action,
            Self::Escalate { .. } => "escalate",
        }
    }

    /// The record an update replaces.
    fn target(&self) -> Option<&str> {
        match self {
            Self::Update { record_id, .. } => Some(record_id),
            _ => None,
        }
    }

    /// The validated reason a dismissal or escalation gives.
    fn rationale(&self) -> Option<&str> {
        match self {
            Self::Dismiss { rationale, .. } | Self::Escalate { rationale, .. } => Some(rationale),
            _ => None,
        }
    }

    /// The prompted-page records the decision cites.
    fn cited(&self) -> &[CitedRecord] {
        match self {
            Self::Promote { cited }
            | Self::Update { cited, .. }
            | Self::Fragment { cited, .. }
            | Self::Dismiss { cited, .. }
            | Self::Escalate { cited, .. } => cited,
        }
    }
}

/// Ask the reasoner once and validate its reply against `records`.
async fn decide(
    reasoner: &dyn Reasoner,
    pending: &PendingCandidate,
    records: &[RetainedRecord],
    composed_prompt: &str,
) -> Result<AbsorbAction, SpiError> {
    let admitted: Vec<Value> = records
        .iter()
        .map(|record| json!({ "record_id": record_id(record), "text": record_text(record) }))
        .collect();
    let payload = json!({
        "candidate": {
            "candidate_id": pending.candidate_id.to_string(),
            "kind": pending.proposed.kind,
            "text": pending.proposed.content.text,
        },
        "records": admitted,
    })
    .to_string();
    let schema = absorb_schema();
    let verdict = reasoner
        .reason_structured(StructuredReasonRequest {
            task_kind: CognitiveTaskKind::Absorb,
            system_prompt: composed_prompt,
            user_payload: &payload,
            output_schema: &schema,
        })
        .await?;
    absorb_action(&verdict, records)
}

/// Validate the closed decision shape and every cited id against the exact
/// page the prompt carried.
fn absorb_action(verdict: &Value, records: &[RetainedRecord]) -> Result<AbsorbAction, SpiError> {
    let object = verdict
        .as_object()
        .ok_or_else(|| invalid_verdict("the decision is not an object"))?;
    let action = object
        .get("action")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_verdict("the decision names no action"))?;
    let allowed: &[&str] = match action {
        "promote" => &["action", "evidence_ids"],
        "update" => &["action", "record_id", "evidence_ids"],
        "fragment" => &["action", "fragments", "evidence_ids"],
        "drop" | "dismiss" => &["action", "rationale", "evidence_ids"],
        "escalate" => &["action", "rationale", "evidence_ids"],
        other => return Err(invalid_verdict(format!("{other} is not an absorb action"))),
    };
    if let Some(unexpected) = object
        .keys()
        .find(|member| !allowed.contains(&member.as_str()))
    {
        return Err(invalid_verdict(format!(
            "the decision carries {unexpected}"
        )));
    }
    let cited = cited_records(object, records)?;
    match action {
        "promote" => Ok(AbsorbAction::Promote { cited }),
        "update" => {
            let record_id = object
                .get("record_id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| invalid_verdict("an update names no record"))?;
            let Some(revision) = records.iter().find_map(|record| match record {
                RetainedRecord::LiveRecord(record) if record.record_id.as_str() == record_id => {
                    Some(record.revision.get())
                }
                _ => None,
            }) else {
                return Err(invalid_verdict(format!(
                    "record {record_id} is not a live record of the prompted page"
                )));
            };
            if !cited.iter().any(|record| record.record_id == record_id) {
                return Err(invalid_verdict(
                    "an update does not cite the record it targets",
                ));
            }
            Ok(AbsorbAction::Update {
                record_id: record_id.to_string(),
                revision,
                cited,
            })
        }
        "fragment" => {
            let items = object
                .get("fragments")
                .and_then(Value::as_array)
                .ok_or_else(|| invalid_verdict("a fragment decision names no fragments array"))?;
            if items.len() < 2 {
                return Err(invalid_verdict(
                    "a fragment decision requires at least two fragments",
                ));
            }
            let mut fragments = Vec::with_capacity(items.len());
            let mut spoke_fragments = Vec::with_capacity(items.len());
            for item in items {
                let item = item
                    .as_object()
                    .ok_or_else(|| invalid_verdict("a fragment item is not an object"))?;
                if let Some(unexpected) = item
                    .keys()
                    .find(|member| !matches!(member.as_str(), "kind" | "text"))
                {
                    return Err(invalid_verdict(format!(
                        "a fragment item carries {unexpected}"
                    )));
                }
                let kind = item
                    .get("kind")
                    .and_then(Value::as_str)
                    .filter(|kind| !kind.trim().is_empty())
                    .ok_or_else(|| invalid_verdict("a fragment item names no valid kind"))?;
                let text = item
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|text| !text.trim().is_empty())
                    .ok_or_else(|| invalid_verdict("a fragment item carries empty text"))?;
                spoke_fragments.push(json!({
                    "kind": kind,
                    "content": { "text": text },
                }));
                fragments.push(AbsorbFragment {
                    kind: kind.to_string(),
                    text: text.to_string(),
                });
            }
            serde_json::from_value::<spoke_schemas::ops::memory_candidates_review_request::Decision>(
                json!({
                    "action": "fragment",
                    "fragments": spoke_fragments,
                }),
            )
            .map_err(|error| {
                invalid_verdict(format!("fragment decision violates SPOKE schema: {error}"))
            })?;
            Ok(AbsorbAction::Fragment { fragments, cited })
        }
        "drop" | "dismiss" => {
            let rationale = object
                .get("rationale")
                .and_then(Value::as_str)
                .filter(|rationale| !rationale.trim().is_empty())
                .ok_or_else(|| invalid_verdict("a dismissal carries no rationale"))?;
            let wire_action = if action == "drop" { "drop" } else { "dismiss" };
            Ok(AbsorbAction::Dismiss {
                wire_action,
                rationale: rationale.to_string(),
                cited,
            })
        }
        "escalate" => {
            let rationale = object
                .get("rationale")
                .and_then(Value::as_str)
                .filter(|rationale| !rationale.trim().is_empty())
                .ok_or_else(|| invalid_verdict("an escalation carries no rationale"))?;
            Ok(AbsorbAction::Escalate {
                rationale: rationale.to_string(),
                cited,
            })
        }
        _ => unreachable!("matched above"),
    }
}

/// `evidence_ids`: unique nonempty ids, every one on the prompted page, each
/// carried with the revision that page served it at.
fn cited_records(
    object: &Map<String, Value>,
    records: &[RetainedRecord],
) -> Result<Vec<CitedRecord>, SpiError> {
    let ids = object
        .get("evidence_ids")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid_verdict("the decision names no evidence_ids array"))?;
    let mut cited: Vec<CitedRecord> = Vec::with_capacity(ids.len());
    for id in ids {
        let id = id
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| invalid_verdict("an evidence id is not a nonempty string"))?;
        let Some(record) = records.iter().find(|record| record_id(record) == id) else {
            return Err(invalid_verdict(format!(
                "evidence id {id} is not in the prompted page"
            )));
        };
        if cited.iter().any(|cited| cited.record_id == id) {
            return Err(invalid_verdict(format!("evidence id {id} appears twice")));
        }
        cited.push(CitedRecord {
            record_id: id.to_string(),
            revision: record_revision(record),
        });
    }
    Ok(cited)
}

fn invalid_verdict(message: impl Into<String>) -> SpiError {
    SpiError::InvalidReasonerOutput(message.into())
}

/// The policy rejected the proposal: the candidate is dropped through the same
/// review operation, with the policy's reason as its rationale.
///
/// The refusal is the policy's, not the cited page's — evidence that moved
/// cannot keep a refused candidate alive. The citations are still revalidated,
/// because the drop consumes the candidate: a consumption write never rests on
/// evidence that changed or lost its grant after the page was served.
#[allow(clippy::too_many_arguments)]
async fn drop_candidate(
    binding: &dyn WorkflowBinding,
    principal: &Principal,
    space: &str,
    candidate_id: &str,
    expected_revision: u64,
    review_key: &str,
    reason: String,
    cited: &[CitedRecord],
) -> Result<AbsorbCandidateOutcome, SpiError> {
    let review = review_request(
        space,
        candidate_id,
        expected_revision,
        review_key,
        json!({ "action": "drop", "rationale": reason }),
    )?;
    binding.review_candidate(principal, &review, cited).await?;
    Ok(AbsorbCandidateOutcome::Dropped {
        candidate_id: candidate_id.to_string(),
    })
}

/// A stable operation key for one absorb leg, bounded to the wire's
/// 128-character idempotency limit whatever the capture key's own length.
fn absorb_key(capture_key: &str, candidate_id: &str, leg: &str) -> Result<String, SpiError> {
    match jcs_sha256_hex(&json!({
        "capture_key": capture_key,
        "candidate_id": candidate_id,
        "leg": leg,
    })) {
        SpokeResult::Ok(digest) => Ok(format!("absorb-{digest}")),
        SpokeResult::Reject(reject) => Err(SpiError::InvalidInput(reject.message)),
    }
}

fn review_request(
    space: &str,
    candidate_id: &str,
    expected_revision: u64,
    idempotency_key: &str,
    decision: Value,
) -> Result<MemoryCandidatesReviewRequest, SpiError> {
    serde_json::from_value(json!({
        "space_id": space,
        "candidate_id": candidate_id,
        "expected_revision": expected_revision,
        "idempotency_key": idempotency_key,
        "decision": decision,
    }))
    .map_err(|error| SpiError::InvalidInput(format!("absorb review request: {error}")))
}

fn update_request(
    space: &str,
    record_id: &str,
    expected_revision: u64,
    idempotency_key: &str,
    content: Value,
) -> Result<MemoryRecordsUpdateRequest, SpiError> {
    serde_json::from_value(json!({
        "space_id": space,
        "record_id": record_id,
        "expected_revision": expected_revision,
        "idempotency_key": idempotency_key,
        "content": content,
    }))
    .map_err(|error| SpiError::InvalidInput(format!("absorb update request: {error}")))
}

fn dismiss_request(
    space: &str,
    candidate_id: &str,
    expected_revision: u64,
    idempotency_key: &str,
) -> Result<MemoryCandidatesDismissRequest, SpiError> {
    serde_json::from_value(json!({
        "space_id": space,
        "candidate_id": candidate_id,
        "expected_revision": expected_revision,
        "idempotency_key": idempotency_key,
        "reason": "the candidate updated an existing record",
    }))
    .map_err(|error| SpiError::InvalidInput(format!("absorb dismiss request: {error}")))
}

/// The page facts of `records`, in page order: two reads that agree on them
/// served the same page.
pub fn page_fact(records: &[RetainedRecord]) -> Vec<PageFact> {
    records
        .iter()
        .map(|record| (record_id(record).to_string(), record_revision(record)))
        .collect()
}

/// The facts of one authorized recall read: the page and the pinned Knowledge snapshot.
pub fn snapshot_fact(records: &[RetainedRecord], knowledge: KnowledgePin) -> SnapshotFact {
    (page_fact(records), knowledge)
}

fn revision_conflict() -> SpiError {
    let mut details = Map::new();
    details.insert("retry_class".to_string(), Value::String("retryable".into()));
    SpiError::Settlement(SpokeReject {
        code: SpokeRejectCode::RevisionConflict,
        message: "the authorized snapshot changed while provider work ran; retry the recall"
            .to_string(),
        details: Some(details),
    })
}

/// One ranked page and what the caller may keep once it reauthorized the page.
struct RankedRecall {
    /// The page in release order.
    records: Vec<RetainedRecord>,
    /// Record vectors the release boundary writes in its own transaction.
    fills: Vec<RecordFill>,
    /// The query vector this recall embedded, validated against the vector
    /// snapshot, for the caller to install only after final reauthorization.
    query: Option<QuerySlot>,
}

impl RankedRecall {
    /// The adapter's lexical order, with nothing to cache or fill.
    fn lexical(records: Vec<RetainedRecord>) -> Self {
        Self {
            records,
            fills: Vec::new(),
            query: None,
        }
    }
}

impl SpiMindWorkflows {
    /// Hybrid rerank of the page, or the adapter order when it cannot run.
    ///
    /// The page is never widened: an empty query, an embedder without a serving
    /// identity or `EmbeddingsUnavailable` all preserve the lexical order the
    /// adapter returned, and every other provider failure propagates.
    ///
    /// The query vector is resolved first — from the one process-local slot or
    /// the provider — before any persisted record is probed. The stored vectors
    /// then come from one snapshot that rebuilds admission and withholding and
    /// refuses a page that moved before probing a row, only missing or stale
    /// revisions are embedded, and the freshly embedded ones come back as fills
    /// the caller writes after it reauthorized the page. A freshly embedded
    /// query vector comes back for the caller to install the same way.
    async fn rank(
        &self,
        principal: &Principal,
        request: &MemoryRecallRequest,
        records: Vec<RetainedRecord>,
        caps: &MindCapabilities<'_>,
    ) -> Result<RankedRecall, SpiError> {
        let Some(query) = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|query| !query.is_empty())
        else {
            return Ok(RankedRecall::lexical(records));
        };
        let Some(embedder) = caps.embedder else {
            return Ok(RankedRecall::lexical(records));
        };
        let Some(identity) = embedder.identity() else {
            return Ok(RankedRecall::lexical(records));
        };
        if records.is_empty() {
            return Ok(RankedRecall::lexical(records));
        }

        let scope = (
            principal.principal_id.as_str().to_string(),
            request.space_id.as_str().to_string(),
            request.subject_id.as_str().to_string(),
            query.to_string(),
        );
        let (query_vector, fresh_query) = match self.cached_query(&scope, identity) {
            Some(vector) => (vector, None),
            None => {
                let batch = [query.to_string()];
                let vectors = match embedder.embed_batch(&batch).await {
                    Ok(vectors) => vectors,
                    Err(SpiError::EmbeddingsUnavailable) => {
                        return Ok(RankedRecall::lexical(records))
                    }
                    Err(error) => return Err(error),
                };
                let vector = checked_vectors(vectors, 1, identity)?
                    .pop()
                    .expect("one text yields one vector");
                let slot = QuerySlot {
                    scope,
                    identity: identity.clone(),
                    vector: vector.clone(),
                };
                (vector, Some(slot))
            }
        };

        let expected = page_fact(&records);
        let page = self
            .binding
            .recall_vectors(principal, request, identity, &expected)
            .await?;
        if page
            .iter()
            .map(|row| {
                (
                    record_id(&row.record).to_string(),
                    record_revision(&row.record),
                )
            })
            .ne(expected.iter().cloned())
        {
            return Err(revision_conflict());
        }

        let mut records = Vec::with_capacity(page.len());
        let mut stored = Vec::with_capacity(page.len());
        for row in page {
            records.push(row.record);
            stored.push(row.vector);
        }
        let texts: Vec<&str> = records.iter().map(record_text).collect();
        let misses: Vec<usize> = stored
            .iter()
            .enumerate()
            .filter_map(|(index, vector)| {
                (vector.is_none() && matches!(records[index], RetainedRecord::LiveRecord(_)))
                    .then_some(index)
            })
            .collect();
        let mut fresh = Vec::new();
        if !misses.is_empty() {
            let batch: Vec<String> = misses
                .iter()
                .map(|index| texts[*index].to_string())
                .collect();
            let vectors = match embedder.embed_batch(&batch).await {
                Ok(vectors) => vectors,
                Err(SpiError::EmbeddingsUnavailable) => return Ok(RankedRecall::lexical(records)),
                Err(error) => return Err(error),
            };
            fresh = checked_vectors(vectors, misses.len(), identity)?;
        }

        let mut vectors: Vec<Option<Vec<f32>>> = Vec::with_capacity(texts.len());
        let mut fills = Vec::with_capacity(misses.len());
        let mut fresh = fresh.into_iter();
        for (index, stored) in stored.into_iter().enumerate() {
            let vector = match stored {
                Some(vector) => Some(vector),
                None => match &records[index] {
                    RetainedRecord::LiveRecord(live) => {
                        let vector = fresh.next().expect("one vector per live miss");
                        fills.push(RecordFill {
                            record: SettledRecord {
                                record_id: live.record_id.as_str().to_string(),
                                revision: live.revision.get(),
                                text: live.content.text.clone(),
                            },
                            vector: vector.clone(),
                        });
                        Some(vector)
                    }
                    RetainedRecord::TombstonedRecord(_) => None,
                },
            };
            vectors.push(vector);
        }

        let order = score(&texts, query, &query_vector, &vectors);
        let records = reorder(records, &order);
        Ok(RankedRecall {
            records,
            fills,
            query: fresh_query,
        })
    }
}

fn checked_vectors(
    vectors: Vec<Vec<f32>>,
    expected: usize,
    identity: &EmbeddingIdentity,
) -> Result<Vec<Vec<f32>>, SpiError> {
    if vectors.len() != expected {
        return Err(SpiError::EmbeddingFailed(format!(
            "provider returned {} vectors for {expected} texts",
            vectors.len()
        )));
    }
    for vector in &vectors {
        if vector.len() != identity.dim {
            return Err(SpiError::EmbeddingFailed(format!(
                "provider returned dimension {} for a {}-dimension identity",
                vector.len(),
                identity.dim
            )));
        }
        if vector.iter().any(|value| !value.is_finite()) {
            return Err(SpiError::EmbeddingFailed(
                "provider returned a non-finite component".to_string(),
            ));
        }
        if vector.iter().all(|value| *value == 0.0) {
            return Err(SpiError::EmbeddingFailed(
                "provider returned a zero vector".to_string(),
            ));
        }
    }
    Ok(vectors)
}

/// Rank the supplied texts and vectors by descending hybrid score, preserving ties.
pub(crate) fn score(
    texts: &[&str],
    query: &str,
    query_vector: &[f32],
    vectors: &[Option<Vec<f32>>],
) -> Vec<usize> {
    let scores = hybrid_scores(texts, query, query_vector, vectors);
    let mut order: Vec<usize> = (0..texts.len()).collect();
    order.sort_by(|&left, &right| scores[right].total_cmp(&scores[left]));
    order
}

/// `0.5 × normalised_BM25 + 0.5 × (1 + cosine)/2` over the page only.
///
/// This is the page ranking scorer, not a reproduction of a pack's order: the
/// engine sorts by it descending and keeps the adapter's order on ties, but a
/// configured reasoner may then reorder the page.
///
/// One score per text. `None` is a text with no serving vector — a tombstone —
/// and scores with `0` similarity, whose term still contributes `0.25`;
/// mismatched slices never panic, so pass one entry per text for the documented
/// formula.
pub(crate) fn hybrid_scores(
    texts: &[&str],
    query: &str,
    query_vector: &[f32],
    vectors: &[Option<Vec<f32>>],
) -> Vec<f64> {
    let lexical = bm25_scores(texts, query);
    let maximum = lexical.iter().copied().fold(0.0f64, f64::max);
    texts
        .iter()
        .enumerate()
        .map(|(index, _)| {
            let normalised = if maximum > 0.0 {
                lexical[index] / maximum
            } else {
                0.0
            };
            let similarity = vectors
                .get(index)
                .and_then(Option::as_deref)
                .map_or(0.0, |vector| cosine(query_vector, vector));
            0.5 * normalised + 0.5 * (1.0 + similarity) / 2.0
        })
        .collect()
}

fn bm25_scores(texts: &[&str], query: &str) -> Vec<f64> {
    let terms = query_terms(query);
    let documents: Vec<Vec<String>> = texts.iter().map(|text| terms_of(text)).collect();
    let count = documents.len() as f64;
    let average = documents.iter().map(|doc| doc.len() as f64).sum::<f64>() / count;
    let mut scores = vec![0.0f64; documents.len()];
    if average == 0.0 {
        return scores;
    }
    for term in &terms {
        let matching = documents.iter().filter(|doc| doc.contains(term)).count() as f64;
        let idf = (1.0 + (count - matching + 0.5) / (matching + 0.5)).ln();
        for (index, document) in documents.iter().enumerate() {
            let frequency = document.iter().filter(|token| *token == term).count() as f64;
            if frequency == 0.0 {
                continue;
            }
            let length = document.len() as f64;
            let denominator = frequency + BM25_K1 * (1.0 - BM25_B + BM25_B * length / average);
            scores[index] += idf * frequency * (BM25_K1 + 1.0) / denominator;
        }
    }
    scores
}

fn query_terms(query: &str) -> Vec<String> {
    let mut terms = mindcore_base::tokenize::query_terms(query);
    terms.truncate(mindcore_base::tokenize::MAX_QUERY_TERMS);
    terms
}

fn terms_of(text: &str) -> Vec<String> {
    mindcore_base::tokenize::tokenize(text)
}

fn reorder(records: Vec<RetainedRecord>, order: &[usize]) -> Vec<RetainedRecord> {
    let mut slots: Vec<Option<RetainedRecord>> = records.into_iter().map(Some).collect();
    order
        .iter()
        .map(|&index| slots[index].take().expect("a permutation of the same page"))
        .collect()
}

/// Serialized byte length of each record, computed once for initial packing
/// and optional in-memory backfill.
fn record_sizes(records: &[RetainedRecord]) -> Result<Vec<usize>, SpiError> {
    records.iter().map(serialized_len).collect()
}

/// Whole records only, in rank order; one token is charged per UTF-8 byte of the
/// serialized item and an item that does not fit is skipped rather than cut.
fn select_records(sizes: &[usize], budget: usize) -> (Vec<usize>, usize) {
    let mut tokens_used = 0usize;
    let mut selected = Vec::new();
    for (index, &size) in sizes.iter().enumerate() {
        if size > budget.saturating_sub(tokens_used) {
            continue;
        }
        tokens_used += size;
        selected.push(index);
    }
    (selected, tokens_used)
}

/// Retain only the strictly ascending `selected` indices from `records`,
/// preserving rank order without cloning.
fn collect_selected(records: Vec<RetainedRecord>, selected: Vec<usize>) -> Vec<RetainedRecord> {
    let mut selected = selected.into_iter().peekable();
    records
        .into_iter()
        .enumerate()
        .filter_map(|(index, record)| {
            if selected.peek() == Some(&index) {
                selected.next();
                Some(record)
            } else {
                None
            }
        })
        .collect()
}

/// Whole knowledge entries only, in the sequence's own order, under `budget`:
/// the rule a release applies while it streams the collection.
pub fn pack_knowledge(
    entries: impl IntoIterator<Item = KnowledgeEntry>,
    budget: usize,
) -> Result<(Vec<KnowledgeEntry>, usize), SpiError> {
    let mut tokens_used = 0usize;
    let mut packed = Vec::new();
    for entry in entries {
        let size = serialized_len(&entry)?;
        if size > budget.saturating_sub(tokens_used) {
            continue;
        }
        tokens_used += size;
        packed.push(entry);
    }
    Ok((packed, tokens_used))
}

fn serialized_len<T: Serialize>(item: &T) -> Result<usize, SpiError> {
    serde_json::to_string(item)
        .map(|serialized| serialized.len())
        .map_err(|error| SpiError::InvalidInput(error.to_string()))
}

pub(crate) fn record_id(record: &RetainedRecord) -> &str {
    match record {
        RetainedRecord::LiveRecord(record) => record.record_id.as_str(),
        RetainedRecord::TombstonedRecord(record) => record.record_id.as_str(),
    }
}

pub(crate) fn record_revision(record: &RetainedRecord) -> u64 {
    match record {
        RetainedRecord::LiveRecord(record) => record.revision.get(),
        RetainedRecord::TombstonedRecord(record) => record.revision.get(),
    }
}

fn record_text(record: &RetainedRecord) -> &str {
    match record {
        RetainedRecord::LiveRecord(record) => record.content.text.as_str(),
        RetainedRecord::TombstonedRecord(record) => record.content.text.as_str(),
    }
}

/// Whether the record carries the capture anchor contract: a non-empty `source_id` and a
/// `mindcore` extension namespace that classifies as one of the typed provenance kinds
/// (`document_span`, `conversation_ref` or `manual_note`). A record captured without a valid
/// anchor never has one, so a judgment resting on it is refused by proposal validation.
#[cfg(feature = "deliberation")]
fn record_carries_anchor(record: &RetainedRecord) -> bool {
    let provenance = match record {
        RetainedRecord::LiveRecord(record) => &record.provenance,
        RetainedRecord::TombstonedRecord(record) => &record.provenance,
    };
    provenance.anchors.iter().any(|anchor| {
        !anchor.source_id.is_empty()
            && anchor.extensions.0.iter().any(|(namespace, member)| {
                namespace.as_str() == "mindcore"
                    && crate::frame::memory_provenance_kind(member, anchor.span.is_some()).is_some()
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The explicit runtime-free services a fixture composes: inline work, no thread.
    fn bare_services() -> &'static HostServices {
        static SERVICES: std::sync::LazyLock<HostServices> =
            std::sync::LazyLock::new(HostServices::single_threaded);
        &SERVICES
    }

    fn bare_caps() -> MindCapabilities<'static> {
        MindCapabilities {
            embedder: None,
            reasoner: None,
            judge: None,
            router: None,
            policy_hook: None,
            prompt_extensions: &[],
            services: bare_services(),
        }
    }

    /// An absurd timeout is clamped, never dropped: the deadline stays a real
    /// future instant, so every phase keeps its bound.
    #[test]
    fn an_absurd_timeout_still_yields_a_deadline() {
        let deadline = deadline_after(Duration::MAX);
        let now = Instant::now();
        assert!(deadline > now, "an absurd timeout must keep a deadline");
        assert!(
            deadline.saturating_duration_since(now) <= MAX_TIMEOUT,
            "the deadline must be clamped, not unbounded"
        );
    }

    /// The page read refuses before any provider work; every later leg would
    /// be a bug if it ran.
    struct RefusingBinding;

    #[async_trait]
    impl WorkflowBinding for RefusingBinding {
        async fn recall_snapshot(
            &self,
            _principal: &Principal,
            _request: &MemoryRecallRequest,
            _plan: &KnowledgeReadPlan,
        ) -> Result<RecallSnapshot, SpiError> {
            Err(SpiError::Settlement(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                message: "subject is withheld".to_string(),
                details: None,
            }))
        }

        async fn recall_vectors(
            &self,
            _principal: &Principal,
            _request: &MemoryRecallRequest,
            _identity: &EmbeddingIdentity,
            _expected: &[PageFact],
        ) -> Result<PageVectors, SpiError> {
            unreachable!("a refused page never reaches the vector snapshot")
        }

        async fn settle_recall(
            &self,
            _principal: &Principal,
            _request: &MemoryRecallRequest,
            _identity: Option<&EmbeddingIdentity>,
            _expected: &SnapshotFact,
            _fills: &[RecordFill],
            _plan: &KnowledgeReadPlan,
            _knowledge_budget: usize,
        ) -> Result<KnowledgePack, SpiError> {
            unreachable!("a refused page never reaches the release boundary")
        }

        async fn capture(
            &self,
            _principal: &Principal,
            _request: &MemoryCaptureRequest,
            _body: &Value,
        ) -> Result<CaptureOutcome, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn record_absorb_pending(
            &self,
            _principal: &Principal,
            _request: &MemoryCaptureRequest,
            _body: &Value,
            _pending_candidate_ids: &[&str],
        ) -> Result<(), SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn absorb_snapshot(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _candidate_id: &str,
            _max_items: u64,
        ) -> Result<AbsorbSnapshot, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn review_candidate(
            &self,
            _principal: &Principal,
            _request: &MemoryCandidatesReviewRequest,
            _cited: &[CitedRecord],
        ) -> Result<Vec<SettledRevision>, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn update_candidate(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _update: &MemoryRecordsUpdateRequest,
            _dismiss: &MemoryCandidatesDismissRequest,
            _cited: &[CitedRecord],
        ) -> Result<Vec<SettledRevision>, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn settled_record(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _record_id: &str,
        ) -> Result<Option<SettledRecord>, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn fill_record_vectors(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _identity: &EmbeddingIdentity,
            _fills: &[RecordFill],
        ) -> Result<(), SpiError> {
            unreachable!("a refused page never reaches the warm")
        }

        async fn recorded_update(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _idempotency_key: &str,
        ) -> Result<Option<String>, SpiError> {
            unreachable!("this double serves recall only")
        }

        #[cfg(feature = "deliberation")]
        async fn deliberate_snapshot(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _subject_id: Option<&str>,
            _holder: &CognitionReference,
            _max_items: u64,
        ) -> Result<DeliberateSnapshot, SpiError> {
            unreachable!("this double serves recall only")
        }

        #[cfg(feature = "deliberation")]
        async fn commit_cognition(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _subject_id: Option<&str>,
            _holder: &CognitionReference,
            _expected_carrier_revision: u64,
            _record: Value,
            _cited: &[CitedRecord],
            _deadline: Instant,
        ) -> Result<u64, SpiError> {
            unreachable!("this double serves recall only")
        }
    }

    /// A binding whose recall snapshot and settlement are fixed, for testing a settlement that
    /// breaks the workflow's token-budget contract.
    struct FixedSettlementBinding {
        records: Vec<RetainedRecord>,
        tokens_used: usize,
    }

    fn recall_record() -> RetainedRecord {
        serde_json::from_value(json!({
            "schema_version": 1,
            "record_id": "rec_1",
            "space_id": "spc_1",
            "subject_id": "subj_1",
            "kind": "fact",
            "content": { "text": "the north gate is closed at dusk" },
            "scope": { "visibility": "shared" },
            "provenance": {
                "source_context_ids": ["ctx_a"],
                "anchors": [],
                "captured_by": "prn_driver",
                "captured_at": "2026-11-20T09:00:00Z"
            },
            "created_at": "2026-11-20T09:00:00Z",
            "updated_at": "2026-11-20T09:00:00Z",
            "revision": 1,
            "extensions": {}
        }))
        .expect("record JSON matches the schema")
    }

    #[async_trait]
    impl WorkflowBinding for FixedSettlementBinding {
        async fn recall_snapshot(
            &self,
            _principal: &Principal,
            _request: &MemoryRecallRequest,
            _plan: &KnowledgeReadPlan,
        ) -> Result<RecallSnapshot, SpiError> {
            Ok(RecallSnapshot {
                records: self.records.clone(),
                knowledge: KnowledgePin {
                    snapshot_digest: Some("0123456789abcdef0123456789abcdef".to_string()),
                    after_entry_id: None,
                },
            })
        }

        async fn recall_vectors(
            &self,
            _principal: &Principal,
            _request: &MemoryRecallRequest,
            _identity: &EmbeddingIdentity,
            _expected: &[PageFact],
        ) -> Result<PageVectors, SpiError> {
            unreachable!("a lexical recall never reads vectors")
        }

        async fn settle_recall(
            &self,
            _principal: &Principal,
            _request: &MemoryRecallRequest,
            _identity: Option<&EmbeddingIdentity>,
            _expected: &SnapshotFact,
            _fills: &[RecordFill],
            _plan: &KnowledgeReadPlan,
            _knowledge_budget: usize,
        ) -> Result<KnowledgePack, SpiError> {
            Ok(KnowledgePack {
                entries: Vec::new(),
                tokens_used: self.tokens_used,
            })
        }

        async fn capture(
            &self,
            _principal: &Principal,
            _request: &MemoryCaptureRequest,
            _body: &Value,
        ) -> Result<CaptureOutcome, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn record_absorb_pending(
            &self,
            _principal: &Principal,
            _request: &MemoryCaptureRequest,
            _body: &Value,
            _pending_candidate_ids: &[&str],
        ) -> Result<(), SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn absorb_snapshot(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _candidate_id: &str,
            _max_items: u64,
        ) -> Result<AbsorbSnapshot, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn review_candidate(
            &self,
            _principal: &Principal,
            _request: &MemoryCandidatesReviewRequest,
            _cited: &[CitedRecord],
        ) -> Result<Vec<SettledRevision>, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn update_candidate(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _update: &MemoryRecordsUpdateRequest,
            _dismiss: &MemoryCandidatesDismissRequest,
            _cited: &[CitedRecord],
        ) -> Result<Vec<SettledRevision>, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn settled_record(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _record_id: &str,
        ) -> Result<Option<SettledRecord>, SpiError> {
            unreachable!("this double serves recall only")
        }

        async fn fill_record_vectors(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _identity: &EmbeddingIdentity,
            _fills: &[RecordFill],
        ) -> Result<(), SpiError> {
            unreachable!("a lexical recall never warms vectors")
        }

        async fn recorded_update(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _idempotency_key: &str,
        ) -> Result<Option<String>, SpiError> {
            unreachable!("this double serves recall only")
        }

        #[cfg(feature = "deliberation")]
        async fn deliberate_snapshot(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _subject_id: Option<&str>,
            _holder: &CognitionReference,
            _max_items: u64,
        ) -> Result<DeliberateSnapshot, SpiError> {
            unreachable!("this double serves recall only")
        }

        #[cfg(feature = "deliberation")]
        async fn commit_cognition(
            &self,
            _principal: &Principal,
            _space_id: &str,
            _subject_id: Option<&str>,
            _holder: &CognitionReference,
            _expected_carrier_revision: u64,
            _record: Value,
            _cited: &[CitedRecord],
            _deadline: Instant,
        ) -> Result<u64, SpiError> {
            unreachable!("this double serves recall only")
        }
    }

    fn recall_inputs() -> (Principal, MemoryRecallRequest, MindCapabilities<'static>) {
        let principal: Principal =
            serde_json::from_value(json!({ "principal_id": "prn_1", "extensions": {} }))
                .expect("principal");
        let request: MemoryRecallRequest = serde_json::from_value(json!({
            "space_id": "spc_1",
            "subject_id": "subj_1",
            "selection": { "mode": "shared_only" },
            "budget": { "max_items": 10 },
        }))
        .expect("recall request");
        (principal, request, bare_caps())
    }

    /// A settlement that spends more than its Knowledge budget is refused, never packed.
    #[tokio::test]
    async fn recall_rejects_a_settlement_over_its_knowledge_budget() {
        let workflows = SpiMindWorkflows::new(FixedSettlementBinding {
            records: Vec::new(),
            tokens_used: 65,
        });
        let (principal, request, caps) = recall_inputs();
        let error = workflows
            .recall_context(
                &principal,
                &request,
                NonZeroUsize::new(64).expect("budget"),
                &caps,
            )
            .await
            .expect_err("a settlement over the knowledge budget must be refused");
        let SpiError::Settlement(reject) = error else {
            panic!("expected a settlement refusal, got {error:?}");
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
    }

    /// A settlement reporting `usize::MAX` tokens cannot wrap the pack's total, even beside a
    /// selected record: it is refused by the budget check before the addition runs.
    #[tokio::test]
    async fn recall_rejects_a_settlement_whose_tokens_would_overflow_the_pack() {
        let workflows = SpiMindWorkflows::new(FixedSettlementBinding {
            records: vec![recall_record()],
            tokens_used: usize::MAX,
        });
        let (principal, request, caps) = recall_inputs();
        let error = workflows
            .recall_context(
                &principal,
                &request,
                NonZeroUsize::new(4096).expect("budget"),
                &caps,
            )
            .await
            .expect_err("an overflowing settlement must be refused");
        let SpiError::Settlement(reject) = error else {
            panic!("expected a settlement refusal, got {error:?}");
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
    }

    struct StubEmbedder(EmbeddingIdentity);

    #[async_trait]
    impl Embedder for StubEmbedder {
        fn identity(&self) -> Option<&EmbeddingIdentity> {
            Some(&self.0)
        }

        async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
            Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
        }
    }

    /// A refused page is decided by the read alone: it never consults the warm
    /// query slot, which survives for a later authorized recall.
    #[tokio::test]
    async fn a_refused_page_never_probes_the_query_slot() {
        let workflows = SpiMindWorkflows::new(RefusingBinding);
        let identity = EmbeddingIdentity {
            provider_id: "provider".to_string(),
            model_id: "model".to_string(),
            model_version: "version".to_string(),
            dim: 2,
        };
        workflows.install_query(QuerySlot {
            scope: (
                "prn_1".to_string(),
                "spc_1".to_string(),
                "subj_1".to_string(),
                "north gate".to_string(),
            ),
            identity: identity.clone(),
            vector: vec![1.0, 0.0],
        });
        let embedder = StubEmbedder(identity);
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            embedder: Some(&embedder),
            ..bare_caps()
        };
        let principal: Principal =
            serde_json::from_value(json!({ "principal_id": "prn_1", "extensions": {} }))
                .expect("principal");
        let request: MemoryRecallRequest = serde_json::from_value(json!({
            "space_id": "spc_1",
            "subject_id": "subj_1",
            "selection": { "mode": "shared_only" },
            "budget": { "max_items": 10 },
            "query": "north gate",
        }))
        .expect("recall request");

        let error = workflows
            .recall_context(
                &principal,
                &request,
                NonZeroUsize::new(64).expect("budget"),
                &caps,
            )
            .await
            .expect_err("a refused page must not release a pack");

        let SpiError::Settlement(reject) = error else {
            panic!("expected a settlement refusal, got {error:?}");
        };
        assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
        assert_eq!(
            workflows.query_slot_probes(),
            0,
            "a refused page never looks the query slot up"
        );
    }

    #[test]
    fn score_preserves_legacy_stable_order() {
        let texts = ["same text", "same text", "unrelated"];
        let vectors = vec![
            Some(vec![1.0, 0.0]),
            Some(vec![1.0, 0.0]),
            Some(vec![0.0, 1.0]),
        ];
        let scores = hybrid_scores(&texts, "same", &[1.0, 0.0], &vectors);
        let mut legacy: Vec<usize> = (0..texts.len()).collect();
        legacy.sort_by(|&left, &right| scores[right].total_cmp(&scores[left]));
        assert_eq!(score(&texts, "same", &[1.0, 0.0], &vectors), legacy);
        assert_eq!(legacy, [0, 1, 2]);
    }

    /// A caller that passes fewer vectors than texts gets a defined score
    /// instead of a panic.
    #[test]
    fn a_short_vector_slice_scores_without_panicking() {
        let scores = hybrid_scores(
            &["north gate", "market dawn"],
            "north gate",
            &[1.0, 0.0],
            &[Some(vec![1.0, 0.0])],
        );
        assert_eq!(scores.len(), 2);
        assert!(scores.iter().all(|score| score.is_finite()));
    }

    #[test]
    fn bm25_scores_use_shared_cjk_tokenizer() {
        let scores = bm25_scores(&["关于发布策略的说明", "完全无关的内容"], "发布策略");
        assert!(scores[0] > scores[1]);
        assert_eq!(scores[1], 0.0);
    }

    #[cfg(feature = "deliberation")]
    fn anchored_record_for_gate(anchors: Value) -> RetainedRecord {
        serde_json::from_value(json!({
            "schema_version": 1,
            "record_id": "rec_1",
            "space_id": "space",
            "subject_id": "subject",
            "kind": "fact",
            "content": { "text": "remembered" },
            "scope": { "visibility": "shared" },
            "provenance": {
                "source_context_ids": [],
                "anchors": anchors,
                "captured_by": "principal",
                "captured_at": "2026-01-01T00:00:00Z",
            },
            "created_at": "2026-01-01T00:00:00Z",
            "updated_at": "2026-01-01T00:00:00Z",
            "revision": 1,
            "extensions": {},
        }))
        .expect("the record")
    }

    /// The deliberation proposal gate accepts all three typed provenance kinds and still refuses
    /// an anchor-less or malformed record, so typed attribution never loosens the gate.
    #[cfg(feature = "deliberation")]
    #[test]
    fn record_carries_anchor_accepts_typed_kinds_and_refuses_anchorless_records() {
        for namespace in [
            json!({ "quote_span": { "start": 0, "end": 5 } })
                .as_object()
                .cloned()
                .expect("object"),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
            })
            .as_object()
            .cloned()
            .expect("object"),
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "kept",
            })
            .as_object()
            .cloned()
            .expect("object"),
        ] {
            let record = anchored_record_for_gate(json!([{
                "schema_version": 1,
                "source_id": "docs/one",
                "extensions": { "mindcore": namespace },
            }]));
            assert!(record_carries_anchor(&record), "typed anchor must carry");
        }

        for anchors in [
            json!([]),
            json!([{
                "schema_version": 1,
                "source_id": "docs/one",
                "extensions": { "mindcore": {} },
            }]),
            json!([{
                "schema_version": 1,
                "source_id": "docs/one",
                "extensions": { "mindcore": {
                    "provenance_kind": "conversation_ref",
                    "conversation_id": "conv_42",
                } },
            }]),
            json!([{
                "schema_version": 1,
                "source_id": "docs/one",
                "extensions": { "mindcore": {
                    "provenance_kind": "manual_note",
                    "author_id": "operator_7",
                    "note": "kept",
                    "byte_start": 0,
                    "byte_end": 4,
                } },
            }]),
        ] {
            let record = anchored_record_for_gate(anchors);
            assert!(
                !record_carries_anchor(&record),
                "an anchor-less or malformed record must stay refused"
            );
        }
    }
}
