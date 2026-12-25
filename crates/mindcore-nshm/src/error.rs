//! Refusals: the lossless `SpokeReject` envelope every method may throw.

use mindcore_runtime::{SpokeReject, SpokeResult, StoreError};
use nsh_core::JsonValue;
use nsh_core::element::{
    JsError, JsHost, JsIn, JsKind, JsObject, JsOwned, JsValue, PropEnum, PropError, TsTypes,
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
///
/// A property that reads `undefined` is no property: a refusal the authority raised without
/// `details` must not gain a `null` one on the way back.
fn property(value: &JsIn<'_>, name: &str) -> Option<JsonValue> {
    let field = value.field(name).ok()?;
    let read = field.get();
    if read.kind() == JsKind::Undefined {
        return None;
    }
    read.to_json().ok()
}

impl SpokeRejectCode {
    /// The variant one wire string names, `None` for a code this module does not publish.
    pub(crate) fn from_wire(code: &str) -> Option<Self> {
        mindcore_runtime::SpokeRejectCode::try_from_str(code).map(Self::from)
    }
}

/// One authority refusal as JS receives it: its code as `code`, its message as the `Error`'s own
/// and its details untouched beside them.
///
/// Storage-layer reason codes are normalized to this module's `STORE_*` namespace while keeping
/// `READ_ONLY_SECONDARY` and `STORE_ALREADY_OPEN` unchanged.
pub(crate) fn reject_to_js_error(reject: SpokeReject) -> JsError {
    let error = JsError::Error(reject.message).with_code(reject.code.as_str());
    match reject.details {
        Some(mut details) => {
            normalize_store_details(&mut details);
            error.with("details", JsonValue::Object(details))
        }
        None => error,
    }
}

/// Normalizes typed storage reasons from `mindcore-sqlite`/`mindcore-runtime` onto this module's
/// public `STORE_*` / `READ_ONLY_SECONDARY` wire names.
fn normalize_store_details(details: &mut serde_json::Map<String, JsonValue>) {
    let Some(reason) = details.get("reason").and_then(JsonValue::as_str) else {
        return;
    };
    let mapped = match reason {
        "WRITER_LOCKED" => Some(("STORE_WRITER_LOCKED", "retryable")),
        "NOT_INITIALIZED" => Some(("STORE_NOT_INITIALIZED", "terminal")),
        "MIGRATION_REQUIRED" => Some(("STORE_MIGRATION_REQUIRED", "terminal")),
        "HARD_LINK_REFUSED" => Some(("STORE_HARD_LINK_REFUSED", "terminal")),
        "READ_ONLY_SECONDARY" => Some(("READ_ONLY_SECONDARY", "retryable")),
        "STORE_ALREADY_OPEN" => Some(("STORE_ALREADY_OPEN", "terminal")),
        _ => None,
    };
    if let Some((reason, retry_class)) = mapped {
        details.insert("reason".to_owned(), JsonValue::String(reason.to_owned()));
        details.insert(
            "retry_class".to_owned(),
            JsonValue::String(retry_class.to_owned()),
        );
    }
}

/// The refusal a write answers on a read-only secondary client or handle.
pub(crate) fn read_only_secondary() -> JsError {
    reject_to_js_error(mindcore_runtime::read_only_secondary_reject())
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
/// `reason` is the operation's own; a refusal the storage classifies keeps the storage's shape: a
/// closed owner keeps `STORE_ALREADY_OPEN`, a schema this build cannot serve keeps the storage
/// envelope (`INVALID_STATUS` plus `details.kind` and schema versions), and an elapsed deadline is
/// retryable rather than terminal. `INVALID_STATUS` with a schema `details.kind` is the documented
/// schema-mismatch signal; it is not an invitation to retry with a different status.
pub(crate) fn store_refusal(reason: &'static str, error: StoreError) -> JsError {
    match error {
        // The authority's own envelope: its code, message and full schema metadata, unchanged.
        StoreError::Schema(refusal) => reject_to_js_error(refusal.into_spoke_reject()),
        StoreError::AlreadyOpen(_) => store_error("STORE_ALREADY_OPEN", "terminal", &error),
        StoreError::ReadOnly => store_error("READ_ONLY_SECONDARY", "retryable", &error),
        StoreError::WriterLocked(_) => store_error("STORE_WRITER_LOCKED", "retryable", &error),
        StoreError::NotInitialized(_) => store_error("STORE_NOT_INITIALIZED", "terminal", &error),
        StoreError::MigrationRequired {
            ref applied,
            ref embedded,
        } => {
            let mut map = serde_json::Map::new();
            map.insert(
                "reason".to_owned(),
                JsonValue::String("STORE_MIGRATION_REQUIRED".to_owned()),
            );
            map.insert(
                "retry_class".to_owned(),
                JsonValue::String("terminal".to_owned()),
            );
            map.insert("applied".to_owned(), serde_json::json!(applied));
            map.insert("embedded".to_owned(), serde_json::json!(embedded));
            JsError::Error(error.to_string())
                .with_code(SpokeRejectCode::InternalError.js_name())
                .with("details", JsonValue::Object(map))
        }
        StoreError::HardLinkRefused(_) => {
            store_error("STORE_HARD_LINK_REFUSED", "terminal", &error)
        }
        // A deadline that elapsed is retryable, not a fault of the file.
        StoreError::AcquireTimeout | StoreError::FenceTimeout => {
            store_error(reason, "retryable", &error)
        }
        StoreError::Sqlx(_) | StoreError::ConnectionClosed | StoreError::InvalidAcquireTimeout => {
            store_error(reason, "terminal", &error)
        }
    }
}

/// One storage failure as this module's own `INTERNAL_ERROR` envelope.
fn store_error(reason: &str, retry_class: &str, error: &StoreError) -> JsError {
    JsError::Error(error.to_string())
        .with_code(SpokeRejectCode::InternalError.js_name())
        .with("details", details(reason, retry_class))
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

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_runtime::{SchemaRefusal, SchemaRefusalKind};
    use std::path::PathBuf;

    /// The code, message and `details` one thrown refusal carries.
    fn split(error: JsError) -> (String, String, JsonValue) {
        let JsError::Fields(fields) = error else {
            panic!("expected a structured refusal, got {error:?}");
        };
        let code = fields
            .field("code")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_owned();
        let details = fields.field("details").cloned().unwrap_or(JsonValue::Null);
        (code, fields.message, details)
    }

    /// Every schema kind the storage classifies keeps its own name and its full metadata.
    #[test]
    fn a_typed_schema_refusal_keeps_its_kind_and_versions() {
        for (kind, name) in [
            (SchemaRefusalKind::NewerSchema, "schema_newer"),
            (SchemaRefusalKind::DivergentSchema, "schema_divergent"),
            (SchemaRefusalKind::UnrecognizedSchema, "schema_unrecognized"),
            (SchemaRefusalKind::DirtySchema, "schema_dirty"),
        ] {
            let refusal = SchemaRefusal {
                kind,
                applied: vec![1, 2, 9_999],
                embedded: vec![1, 2],
                version: Some(9_999),
            };
            let (code, _, details) = split(store_refusal(
                "STORE_OPEN_FAILED",
                StoreError::Schema(refusal),
            ));
            assert_eq!(code, "INVALID_STATUS", "{name} kept the storage's own code");
            assert_eq!(details["kind"], name);
            assert_eq!(
                details["applied"],
                serde_json::json!([1, 2, 9_999]),
                "{name} kept the applied set"
            );
            assert_eq!(details["embedded"], serde_json::json!([1, 2]));
            assert_eq!(details["version"], serde_json::json!(9_999));
        }
    }

    /// A closed owner keeps the authority's own name; an elapsed deadline says it may be retried.
    #[test]
    fn a_closed_owner_and_an_elapsed_deadline_keep_their_own_reasons() {
        let (code, message, details) = split(store_refusal(
            "STORE_OPEN_FAILED",
            StoreError::AlreadyOpen(PathBuf::from("/authority/authority.sqlite3")),
        ));
        assert_eq!(code, "INTERNAL_ERROR");
        assert_eq!(details["reason"], "STORE_ALREADY_OPEN");
        assert_eq!(details["retry_class"], "terminal");
        assert!(message.contains("already open"), "{message}");

        let (_, _, details) = split(store_refusal(
            "STORE_OPEN_FAILED",
            StoreError::AcquireTimeout,
        ));
        assert_eq!(details["reason"], "STORE_OPEN_FAILED");
        assert_eq!(details["retry_class"], "retryable");

        let (code, _, details) = split(store_refusal(
            "STORE_CLOSE_FAILED",
            StoreError::ConnectionClosed,
        ));
        assert_eq!(code, "INTERNAL_ERROR");
        assert_eq!(details["reason"], "STORE_CLOSE_FAILED");
        assert_eq!(details["retry_class"], "terminal");
    }

    #[test]
    fn multiprocess_store_errors_map_to_documented_reasons_and_retry_classes() {
        let (_, _, details) = split(store_refusal(
            "STORE_OPEN_FAILED",
            StoreError::WriterLocked(PathBuf::from("/authority/.authority.sqlite3.writer.lock")),
        ));
        assert_eq!(details["reason"], "STORE_WRITER_LOCKED");
        assert_eq!(details["retry_class"], "retryable");

        let (_, _, details) = split(store_refusal("STORE_OPEN_FAILED", StoreError::ReadOnly));
        assert_eq!(details["reason"], "READ_ONLY_SECONDARY");
        assert_eq!(details["retry_class"], "retryable");

        let (_, _, details) = split(store_refusal(
            "STORE_OPEN_FAILED",
            StoreError::NotInitialized(PathBuf::from("/authority/tenants/acme")),
        ));
        assert_eq!(details["reason"], "STORE_NOT_INITIALIZED");
        assert_eq!(details["retry_class"], "terminal");

        let (_, _, details) = split(store_refusal(
            "STORE_OPEN_FAILED",
            StoreError::MigrationRequired {
                applied: vec![1],
                embedded: vec![1, 2],
            },
        ));
        assert_eq!(details["reason"], "STORE_MIGRATION_REQUIRED");
        assert_eq!(details["retry_class"], "terminal");
        assert_eq!(details["applied"], serde_json::json!([1]));
        assert_eq!(details["embedded"], serde_json::json!([1, 2]));

        let (_, _, details) = split(store_refusal(
            "STORE_OPEN_FAILED",
            StoreError::HardLinkRefused(PathBuf::from("/authority/tenants/acme/authority.sqlite3")),
        ));
        assert_eq!(details["reason"], "STORE_HARD_LINK_REFUSED");
        assert_eq!(details["retry_class"], "terminal");

        let (_, _, details) = split(read_only_secondary());
        assert_eq!(details["reason"], "READ_ONLY_SECONDARY");
        assert_eq!(details["retry_class"], "retryable");
    }

    #[test]
    fn runtime_store_reasons_normalize_to_nshm_wire_names() {
        for (raw_reason, expected_reason, expected_retry) in [
            ("WRITER_LOCKED", "STORE_WRITER_LOCKED", "retryable"),
            ("NOT_INITIALIZED", "STORE_NOT_INITIALIZED", "terminal"),
            ("MIGRATION_REQUIRED", "STORE_MIGRATION_REQUIRED", "terminal"),
            ("HARD_LINK_REFUSED", "STORE_HARD_LINK_REFUSED", "terminal"),
            ("READ_ONLY_SECONDARY", "READ_ONLY_SECONDARY", "retryable"),
            ("STORE_ALREADY_OPEN", "STORE_ALREADY_OPEN", "terminal"),
        ] {
            let reject = SpokeReject {
                code: mindcore_runtime::SpokeRejectCode::InternalError,
                message: "boom".to_owned(),
                details: serde_json::json!({
                    "reason": raw_reason,
                    "retry_class": "terminal",
                })
                .as_object()
                .cloned(),
            };
            let (_, _, details) = split(reject_to_js_error(reject));
            assert_eq!(details["reason"], expected_reason, "{raw_reason}");
            assert_eq!(details["retry_class"], expected_retry, "{raw_reason}");
        }
    }
}
