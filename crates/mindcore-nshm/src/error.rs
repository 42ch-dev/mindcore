//! Refusals: the lossless `SpokeReject` envelope every method may throw.

use mindcore_runtime::{SpokeReject, SpokeResult};
use nsh_core::JsonValue;
use nsh_core::element::{
    JsError, JsHost, JsIn, JsObject, JsOwned, JsValue, PropEnum, PropError, TsTypes,
};

/// The wire name of every rejection code, listed once so the mapping below cannot drop one.
macro_rules! rejection_codes {
    ($($code:ident),* $(,)?) => {
        /// The runtime code with the same wire name, one variant each.
        impl From<mindcore_runtime::SpokeRejectCode> for SpokeRejectCode {
            fn from(code: mindcore_runtime::SpokeRejectCode) -> Self {
                use mindcore_runtime::SpokeRejectCode as Wire;
                match code {
                    $(Wire::$code => Self::$code,)*
                }
            }
        }
    };
}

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

rejection_codes!(
    InvalidInput,
    InvalidStatus,
    InvalidStatusTransition,
    CandidateNotProvisional,
    CandidateTerminalStatus,
    EmptyCanonicalName,
    MergeTargetSelf,
    MissingRequiredField,
    InvalidPacketInput,
    RevisionConflict,
    StoredRevisionStale,
    InvalidKnowledgeEntryStatus,
    InvalidKnowledgeEntryStatusTransition,
    DuplicateActiveKnowledgeEntry,
    KnowledgeEntryNotFound,
    KnowledgeEntryAlreadyExists,
    KnowledgeEntryTerminalStatus,
    RelationSelfEdge,
    RelationMissingEndpoint,
    RelationNotFound,
    RelationAlreadyExists,
    CapabilityPortMissing,
    CapabilityMissing,
    InternalError,
    NotFound,
    NotAuthorized,
    GrantRevoked,
    SpaceFrozen,
    SubjectFenced,
    CandidateConsumed,
    ProfileIncomplete,
    InsufficientData,
    IdempotencyConflict,
    OutcomeUncertain,
    ExportExpired,
    ImportConflict,
    ReceiptExpired,
    CursorInvalid,
    HistoryTruncated,
    HistoryEntityUnsupported,
    HistoryNotRetained,
    AdoptionAnchorImmutable,
    SourceRetired,
);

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
        // `field` reads a property the value carries even when it is not enumerable, which is how
        // an `Error` keeps `message`; a value that names none of them is no refusal.
        let mut probe = serde_json::Map::new();
        if let Some(code) = property(&value, "code") {
            probe.insert("code".to_owned(), code);
        }
        if let Some(message) = property(&value, "message") {
            probe.insert("message".to_owned(), message);
        }
        if let Some(details) = property(&value, "details") {
            probe.insert("details".to_owned(), details);
        }
        Ok(Self(JsonValue::Object(probe)))
    }

    fn to_js<'a>(&self, host: &'a dyn JsHost) -> Result<JsOwned<'a>, PropError> {
        self.0.to_js(host)
    }
}

/// One property of the thrown value as JSON, `None` when it carries none of that name.
fn property(value: &JsIn<'_>, name: &str) -> Option<JsonValue> {
    value
        .field(name)
        .ok()
        .and_then(|field| field.get().to_json().ok())
}

impl SpokeRejectCode {
    /// The variant one wire string names, `None` for a code this module does not publish.
    pub(crate) fn from_wire(code: &str) -> Option<Self> {
        mindcore_runtime::SpokeRejectCode::try_from_str(code).map(Self::from)
    }
}

/// One authority refusal as JS receives it: its code as `code`, its message as the `Error`'s own
/// and its details untouched beside them.
pub(crate) fn reject_to_js_error(reject: SpokeReject) -> JsError {
    let error = JsError::Error(reject.message).with_code(reject.code.as_str());
    match reject.details {
        Some(details) => error.with("details", JsonValue::Object(details)),
        None => error,
    }
}

/// One authority result as a method's answer.
pub(crate) fn resolve<T>(result: SpokeResult<T>) -> Result<T, JsError> {
    match result {
        SpokeResult::Ok(value) => Ok(value),
        SpokeResult::Reject(reject) => Err(reject_to_js_error(reject)),
    }
}

/// The refusal a host input answers before anything on disk is touched.
pub(crate) fn invalid_input(reason: &'static str, message: impl Into<String>) -> JsError {
    JsError::Error(message.into())
        .with_code(SpokeRejectCode::InvalidInput.js_name())
        .with("details", details(reason, "terminal"))
}

/// The refusal a call on a closed client or handle answers.
pub(crate) fn handle_closed(what: &str) -> JsError {
    JsError::Error(format!("{what} is closed"))
        .with_code(SpokeRejectCode::InvalidInput.js_name())
        .with("details", details("HANDLE_CLOSED", "terminal"))
}

/// The refusal a disposed instance's method answers: Native Shell's own `TypeError` shape.
pub(crate) fn disposed(class: &str) -> JsError {
    JsError::Type(format!("{class} is disposed"))
}

/// The refusal a store that would not open, close or serve its connection answers.
///
/// `reason` is the operation's own; a closed owner keeps the authority's name for it.
pub(crate) fn store_refusal(reason: &'static str, error: impl std::fmt::Display) -> JsError {
    let message = error.to_string();
    // shortcut: `mindcore-runtime` re-exports no `StoreError`, so a closed owner is recognized by
    // the refusal's own text; upgrade when the runtime re-exports the type.
    let reason = if message.contains("is already open in this process") {
        "STORE_ALREADY_OPEN"
    } else if message.starts_with("the database schema is") {
        "STORE_SCHEMA_NOT_COMPATIBLE"
    } else {
        reason
    };
    JsError::Error(message)
        .with_code(SpokeRejectCode::InternalError.js_name())
        .with("details", details(reason, "terminal"))
}

/// The `details` every refusal this module raises itself carries.
fn details(reason: &str, retry_class: &str) -> JsonValue {
    JsonValue::Object(
        [
            ("reason".to_owned(), JsonValue::String(reason.to_owned())),
            (
                "retry_class".to_owned(),
                JsonValue::String(retry_class.to_owned()),
            ),
        ]
        .into_iter()
        .collect(),
    )
}
