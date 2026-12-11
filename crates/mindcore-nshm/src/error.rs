//! Refusals: the lossless `SpokeReject` envelope every method may throw.

use nsh_core::JsonValue;
use nsh_core::element::{
    JsError, JsHost, JsIn, JsObject, JsOwned, JsValue, PropEnum, PropError, TsTypes,
};

/// The rejection code a [`MindcoreRefusal`] carries: the wire strings
/// `spoke_operations::SpokeRejectCode` publishes, one variant each, no alias.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum SpokeRejectCode {
    /// The request or one of its inputs is invalid.
    #[prop(rename = "INVALID_INPUT")]
    InvalidInput,
    /// The named status is not one the operation accepts.
    #[prop(rename = "INVALID_STATUS")]
    InvalidStatus,
    /// The requested status transition is not allowed.
    #[prop(rename = "INVALID_STATUS_TRANSITION")]
    InvalidStatusTransition,
    /// The candidate is not provisional, so a decision cannot settle it.
    #[prop(rename = "CANDIDATE_NOT_PROVISIONAL")]
    CandidateNotProvisional,
    /// The candidate is already in a terminal status.
    #[prop(rename = "CANDIDATE_TERMINAL_STATUS")]
    CandidateTerminalStatus,
    /// A canonical name is empty.
    #[prop(rename = "EMPTY_CANONICAL_NAME")]
    EmptyCanonicalName,
    /// A merge names its own target.
    #[prop(rename = "MERGE_TARGET_SELF")]
    MergeTargetSelf,
    /// A required member is missing.
    #[prop(rename = "MISSING_REQUIRED_FIELD")]
    MissingRequiredField,
    /// The packet input is not a valid packet.
    #[prop(rename = "INVALID_PACKET_INPUT")]
    InvalidPacketInput,
    /// The entry moved under the caller's expected revision.
    #[prop(rename = "REVISION_CONFLICT")]
    RevisionConflict,
    /// The stored revision is older than the one the caller holds.
    #[prop(rename = "STORED_REVISION_STALE")]
    StoredRevisionStale,
    /// The named Knowledge entry status is not one the operation accepts.
    #[prop(rename = "INVALID_KNOWLEDGE_ENTRY_STATUS")]
    InvalidKnowledgeEntryStatus,
    /// The requested Knowledge entry status transition is not allowed.
    #[prop(rename = "INVALID_KNOWLEDGE_ENTRY_STATUS_TRANSITION")]
    InvalidKnowledgeEntryStatusTransition,
    /// An active entry with the same identity already exists.
    #[prop(rename = "DUPLICATE_ACTIVE_KNOWLEDGE_ENTRY")]
    DuplicateActiveKnowledgeEntry,
    /// The Knowledge entry does not exist or is hidden from the caller.
    #[prop(rename = "KNOWLEDGE_ENTRY_NOT_FOUND")]
    KnowledgeEntryNotFound,
    /// The Knowledge entry already exists.
    #[prop(rename = "KNOWLEDGE_ENTRY_ALREADY_EXISTS")]
    KnowledgeEntryAlreadyExists,
    /// The Knowledge entry is in a terminal status.
    #[prop(rename = "KNOWLEDGE_ENTRY_TERMINAL_STATUS")]
    KnowledgeEntryTerminalStatus,
    /// A relation names its own endpoint.
    #[prop(rename = "RELATION_SELF_EDGE")]
    RelationSelfEdge,
    /// A relation names an endpoint that does not exist.
    #[prop(rename = "RELATION_MISSING_ENDPOINT")]
    RelationMissingEndpoint,
    /// The relation does not exist.
    #[prop(rename = "RELATION_NOT_FOUND")]
    RelationNotFound,
    /// The relation already exists.
    #[prop(rename = "RELATION_ALREADY_EXISTS")]
    RelationAlreadyExists,
    /// A capability port the operation needs is not wired.
    #[prop(rename = "CAPABILITY_PORT_MISSING")]
    CapabilityPortMissing,
    /// The peer has not negotiated a capability the request needs.
    #[prop(rename = "CAPABILITY_MISSING")]
    CapabilityMissing,
    /// An internal failure that is not the caller's fault.
    #[prop(rename = "INTERNAL_ERROR")]
    InternalError,
    /// The named target does not exist or is hidden from the caller.
    #[prop(rename = "NOT_FOUND")]
    NotFound,
    /// The caller lacks coverage for the operation.
    #[prop(rename = "NOT_AUTHORIZED")]
    NotAuthorized,
    /// The grant the caller presented is revoked or expired.
    #[prop(rename = "GRANT_REVOKED")]
    GrantRevoked,
    /// The space is frozen for maintenance or migration.
    #[prop(rename = "SPACE_FROZEN")]
    SpaceFrozen,
    /// The subject is fenced: writes are refused, reads allowed.
    #[prop(rename = "SUBJECT_FENCED")]
    SubjectFenced,
    /// The candidate was already consumed.
    #[prop(rename = "CANDIDATE_CONSUMED")]
    CandidateConsumed,
    /// A required profile kind is absent or empty.
    #[prop(rename = "PROFILE_INCOMPLETE")]
    ProfileIncomplete,
    /// The provider's data-sufficiency policy gate refused.
    #[prop(rename = "INSUFFICIENT_DATA")]
    InsufficientData,
    /// The same idempotency key replayed with another payload digest.
    #[prop(rename = "IDEMPOTENCY_CONFLICT")]
    IdempotencyConflict,
    /// The provider cannot tell whether a mutating operation committed.
    #[prop(rename = "OUTCOME_UNCERTAIN")]
    OutcomeUncertain,
    /// The export bundle is past its retention.
    #[prop(rename = "EXPORT_EXPIRED")]
    ExportExpired,
    /// A staged import failed verification or left its staged state.
    #[prop(rename = "IMPORT_CONFLICT")]
    ImportConflict,
    /// The receipt body was evicted from the dedup tombstone.
    #[prop(rename = "RECEIPT_EXPIRED")]
    ReceiptExpired,
    /// The pagination cursor is invalid: state or a grant changed under it.
    #[prop(rename = "CURSOR_INVALID")]
    CursorInvalid,
    /// The requested revision sits below the retained floor.
    #[prop(rename = "HISTORY_TRUNCATED")]
    HistoryTruncated,
    /// The host does not serve the requested entity kind.
    #[prop(rename = "HISTORY_ENTITY_UNSUPPORTED")]
    HistoryEntityUnsupported,
    /// The requested revision cannot be reconstructed from the retained history.
    #[prop(rename = "HISTORY_NOT_RETAINED")]
    HistoryNotRetained,
    /// A normal put tried to change or remove an adoption anchor.
    #[prop(rename = "ADOPTION_ANCHOR_IMMUTABLE")]
    AdoptionAnchorImmutable,
    /// Retirement-chain resolution found a cycle, an ambiguity or a deleted terminal.
    #[prop(rename = "SOURCE_RETIRED")]
    SourceRetired,
}

/// A refusal as JS receives it: the code, the message and, when the refusal
/// carried any, its details exactly as the authority wrote them.
#[derive(Debug, Clone, JsObject)]
pub struct MindcoreRefusal {
    /// The stable rejection code.
    pub code: SpokeRejectCode,
    /// The human-readable refusal message.
    pub message: String,
    /// The refusal's own details, unchanged; absent when it carried none.
    #[prop(skip_none)]
    pub details: Option<JsonValue>,
}

/// The thrown value `MindcoreClient.parseRefusal` inspects: any JS value,
/// taken as JSON so the probe never fails on a shape it does not know.
#[derive(Debug, Clone)]
pub struct RefusalProbe(pub JsonValue);

impl JsValue for RefusalProbe {
    fn ts_type(_types: &mut TsTypes) -> String {
        "unknown".to_owned()
    }

    fn from_js(value: JsIn<'_>) -> Result<Self, PropError> {
        Ok(Self(value.to_json()?))
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        self.0.to_js(host)
    }
}

/// What a method answers while its authority composition is not wired.
///
/// shortcut: the Q05 client and handle bodies land in the next layer; this
/// refusal keeps every declared signature honest until then.
pub(crate) fn unwired(operation: &str) -> JsError {
    JsError::Error(format!("mindcore {operation} is not wired in this layer"))
}
