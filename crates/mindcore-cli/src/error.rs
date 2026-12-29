use mindcore_runtime::{SpokeReject, SpokeRejectCode};
use serde::Serialize;
use serde_json::{Map, Value};

/// Exit code for internal or unexpected errors (including `OUTCOME_UNCERTAIN`).
pub const EXIT_INTERNAL: i32 = 1;
/// Exit code for invalid input, CLI usage errors, or unsupported parameters.
pub const EXIT_INVALID_INPUT: i32 = 2;
/// Exit code for authorization failures, read-only secondary refusals, or disabled admin writes.
pub const EXIT_NOT_AUTHORIZED: i32 = 3;
/// Exit code for missing resources or uninitialized authority roots/tenants.
pub const EXIT_NOT_FOUND: i32 = 4;
/// Exit code for conflicts, writer locks, or frozen spaces.
pub const EXIT_CONFLICT: i32 = 5;

/// Structured CLI error payload emitted on failure.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CliError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
    #[serde(skip)]
    pub exit_code: i32,
}

impl CliError {
    pub fn new(
        code: impl Into<String>,
        message: impl Into<String>,
        details: Option<Value>,
        exit_code: i32,
    ) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details,
            exit_code,
        }
    }

    pub fn invalid_input(message: impl Into<String>) -> Self {
        Self::new("INVALID_INPUT", message, None, EXIT_INVALID_INPUT)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new("INTERNAL_ERROR", message, None, EXIT_INTERNAL)
    }

    pub fn admin_writes_disabled(operation: &str) -> Self {
        let mut details = Map::new();
        details.insert("operation".to_owned(), Value::String(operation.to_owned()));
        details.insert(
            "required_flag".to_owned(),
            Value::String("--allow-admin-writes".to_owned()),
        );
        Self::new(
            "ADMIN_WRITES_DISABLED",
            format!(
                "administrative write '{operation}' is disabled; pass --allow-admin-writes explicitly"
            ),
            Some(Value::Object(details)),
            EXIT_NOT_AUTHORIZED,
        )
    }

    /// `mcp` is a stdio server loop, not an inline command `MindcoreApp::execute` can run.
    pub fn mcp_requires_serve_stdio() -> Self {
        Self::invalid_input(
            "`mcp` runs the stdio server loop and cannot be executed inline; call MindcoreApp::serve_stdio instead",
        )
    }

    pub fn capability_unavailable(operation: &str) -> Self {
        let mut details = Map::new();
        details.insert("operation".to_owned(), Value::String(operation.to_owned()));
        let provider = if operation == "reindex" {
            "Embedder"
        } else {
            "Reasoner"
        };
        details.insert(
            "required_provider".to_owned(),
            Value::String(provider.to_owned()),
        );
        Self::new(
            "CAPABILITY_UNAVAILABLE",
            format!(
                "'{operation}' is not installed in this binary; compose a MindcoreCliBuilder with an injected {provider} provider to enable it"
            ),
            Some(Value::Object(details)),
            EXIT_INVALID_INPUT,
        )
    }

    pub fn from_reject(reject: SpokeReject) -> Self {
        let reason = reject
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);
        let write_lint = reject
            .details
            .as_ref()
            .and_then(|d| d.get("code"))
            .and_then(Value::as_str)
            == Some("WRITE_LINT_FAILED");

        let (code, exit_code) = if write_lint {
            ("WRITE_LINT_FAILED", EXIT_INVALID_INPUT)
        } else {
            match reason {
                Some("READ_ONLY_SECONDARY") => ("READ_ONLY_SECONDARY", EXIT_NOT_AUTHORIZED),
                Some("NOT_INITIALIZED") => ("NOT_INITIALIZED", EXIT_NOT_FOUND),
                Some("WRITER_LOCKED") => ("WRITER_LOCKED", EXIT_CONFLICT),
                Some("SPACE_FROZEN") => ("SPACE_FROZEN", EXIT_CONFLICT),
                Some("HARD_LINK_REFUSED") => ("HARD_LINK_REFUSED", EXIT_NOT_AUTHORIZED),
                Some("MIGRATION_REQUIRED") => ("MIGRATION_REQUIRED", EXIT_CONFLICT),
                Some("STORE_TIMEOUT") => ("STORE_TIMEOUT", EXIT_CONFLICT),
                Some("STORE_ALREADY_OPEN") => ("STORE_ALREADY_OPEN", EXIT_CONFLICT),
                _ => reject_mapping(reject.code),
            }
        };

        Self::new(
            code,
            reject.message,
            reject.details.map(Value::Object),
            exit_code,
        )
    }

    pub fn to_json_value(&self) -> Value {
        serde_json::json!({
            "code": self.code,
            "message": self.message,
            "details": self.details,
        })
    }

    pub fn render_json(&self) -> String {
        serde_json::to_string(&self.to_json_value()).unwrap_or_else(|_| {
            r#"{"code":"INTERNAL_ERROR","message":"failed to serialize error","details":null}"#
                .to_owned()
        })
    }
}

/// Exhaustive wire-name and exit-code mapping for every `SpokeRejectCode` variant.
fn reject_mapping(code: SpokeRejectCode) -> (&'static str, i32) {
    match code {
        SpokeRejectCode::InvalidInput => ("INVALID_INPUT", EXIT_INVALID_INPUT),
        SpokeRejectCode::InvalidStatus => ("INVALID_STATUS", EXIT_INVALID_INPUT),
        SpokeRejectCode::InvalidStatusTransition => ("INVALID_STATUS_TRANSITION", EXIT_CONFLICT),
        SpokeRejectCode::CandidateNotProvisional => ("CANDIDATE_NOT_PROVISIONAL", EXIT_CONFLICT),
        SpokeRejectCode::CandidateTerminalStatus => ("CANDIDATE_TERMINAL_STATUS", EXIT_CONFLICT),
        SpokeRejectCode::EmptyCanonicalName => ("EMPTY_CANONICAL_NAME", EXIT_INVALID_INPUT),
        SpokeRejectCode::MergeTargetSelf => ("MERGE_TARGET_SELF", EXIT_INVALID_INPUT),
        SpokeRejectCode::MissingRequiredField => ("MISSING_REQUIRED_FIELD", EXIT_INVALID_INPUT),
        SpokeRejectCode::InvalidPacketInput => ("INVALID_PACKET_INPUT", EXIT_INVALID_INPUT),
        SpokeRejectCode::RevisionConflict => ("REVISION_CONFLICT", EXIT_CONFLICT),
        SpokeRejectCode::StoredRevisionStale => ("STORED_REVISION_STALE", EXIT_CONFLICT),
        SpokeRejectCode::InvalidKnowledgeEntryStatus => {
            ("INVALID_KNOWLEDGE_ENTRY_STATUS", EXIT_INVALID_INPUT)
        }
        SpokeRejectCode::InvalidKnowledgeEntryStatusTransition => {
            ("INVALID_KNOWLEDGE_ENTRY_STATUS_TRANSITION", EXIT_CONFLICT)
        }
        SpokeRejectCode::DuplicateActiveKnowledgeEntry => {
            ("DUPLICATE_ACTIVE_KNOWLEDGE_ENTRY", EXIT_CONFLICT)
        }
        SpokeRejectCode::KnowledgeEntryNotFound => ("KNOWLEDGE_ENTRY_NOT_FOUND", EXIT_NOT_FOUND),
        SpokeRejectCode::KnowledgeEntryAlreadyExists => {
            ("KNOWLEDGE_ENTRY_ALREADY_EXISTS", EXIT_CONFLICT)
        }
        SpokeRejectCode::KnowledgeEntryTerminalStatus => {
            ("KNOWLEDGE_ENTRY_TERMINAL_STATUS", EXIT_CONFLICT)
        }
        SpokeRejectCode::RelationSelfEdge => ("RELATION_SELF_EDGE", EXIT_INVALID_INPUT),
        SpokeRejectCode::RelationMissingEndpoint => ("RELATION_MISSING_ENDPOINT", EXIT_NOT_FOUND),
        SpokeRejectCode::RelationNotFound => ("RELATION_NOT_FOUND", EXIT_NOT_FOUND),
        SpokeRejectCode::RelationAlreadyExists => ("RELATION_ALREADY_EXISTS", EXIT_CONFLICT),
        SpokeRejectCode::CapabilityPortMissing => ("CAPABILITY_PORT_MISSING", EXIT_INTERNAL),
        SpokeRejectCode::CapabilityMissing => ("CAPABILITY_MISSING", EXIT_NOT_AUTHORIZED),
        SpokeRejectCode::InternalError => ("INTERNAL_ERROR", EXIT_INTERNAL),
        SpokeRejectCode::NotFound => ("NOT_FOUND", EXIT_NOT_FOUND),
        SpokeRejectCode::NotAuthorized => ("NOT_AUTHORIZED", EXIT_NOT_AUTHORIZED),
        SpokeRejectCode::GrantRevoked => ("GRANT_REVOKED", EXIT_NOT_AUTHORIZED),
        SpokeRejectCode::SpaceFrozen => ("SPACE_FROZEN", EXIT_CONFLICT),
        SpokeRejectCode::SubjectFenced => ("SUBJECT_FENCED", EXIT_NOT_AUTHORIZED),
        SpokeRejectCode::CandidateConsumed => ("CANDIDATE_CONSUMED", EXIT_CONFLICT),
        SpokeRejectCode::ProfileIncomplete => ("PROFILE_INCOMPLETE", EXIT_CONFLICT),
        SpokeRejectCode::InsufficientData => ("INSUFFICIENT_DATA", EXIT_CONFLICT),
        SpokeRejectCode::IdempotencyConflict => ("IDEMPOTENCY_CONFLICT", EXIT_CONFLICT),
        SpokeRejectCode::OutcomeUncertain => ("OUTCOME_UNCERTAIN", EXIT_INTERNAL),
        SpokeRejectCode::ExportExpired => ("EXPORT_EXPIRED", EXIT_NOT_FOUND),
        SpokeRejectCode::ImportConflict => ("IMPORT_CONFLICT", EXIT_CONFLICT),
        SpokeRejectCode::ReceiptExpired => ("RECEIPT_EXPIRED", EXIT_NOT_FOUND),
        SpokeRejectCode::CursorInvalid => ("CURSOR_INVALID", EXIT_INVALID_INPUT),
        SpokeRejectCode::HistoryTruncated => ("HISTORY_TRUNCATED", EXIT_NOT_FOUND),
        SpokeRejectCode::HistoryEntityUnsupported => {
            ("HISTORY_ENTITY_UNSUPPORTED", EXIT_INVALID_INPUT)
        }
        SpokeRejectCode::HistoryNotRetained => ("HISTORY_NOT_RETAINED", EXIT_NOT_FOUND),
        SpokeRejectCode::AdoptionAnchorImmutable => ("ADOPTION_ANCHOR_IMMUTABLE", EXIT_CONFLICT),
        SpokeRejectCode::SourceRetired => ("SOURCE_RETIRED", EXIT_CONFLICT),
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CliError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn reject(code: SpokeRejectCode, reason: Option<&str>) -> SpokeReject {
        let details = reason.map(|r| {
            let mut m = Map::new();
            m.insert("reason".to_owned(), Value::String(r.to_owned()));
            m
        });
        SpokeReject {
            code,
            message: "msg".to_owned(),
            details,
        }
    }

    #[test]
    fn maps_write_lint_failed_top_level_preserving_details() {
        let mut details = Map::new();
        details.insert(
            "code".to_owned(),
            Value::String("WRITE_LINT_FAILED".to_owned()),
        );
        details.insert(
            "violations".to_owned(),
            Value::Array(vec![serde_json::json!({
                "rule": "secret_leak",
                "field": "content.text",
                "message": "content looks like a credential or secret",
                "hint": "remove secrets and credentials before writing"
            })]),
        );
        details.insert(
            "retry_class".to_owned(),
            Value::String("terminal".to_owned()),
        );
        let err = CliError::from_reject(SpokeReject {
            code: SpokeRejectCode::InvalidInput,
            message: "write failed lint checks".to_owned(),
            details: Some(details),
        });
        assert_eq!(err.code, "WRITE_LINT_FAILED");
        assert_eq!(err.exit_code, EXIT_INVALID_INPUT);
        let details = err.details.expect("details preserved");
        assert_eq!(details["code"], "WRITE_LINT_FAILED");
        assert_eq!(details["retry_class"], "terminal");
        assert_eq!(details["violations"][0]["rule"], "secret_leak");
    }

    #[test]
    fn maps_revision_conflict_and_auth_and_store_reasons() {
        let rev = CliError::from_reject(reject(SpokeRejectCode::RevisionConflict, None));
        assert_eq!(rev.code, "REVISION_CONFLICT");
        assert_eq!(rev.exit_code, EXIT_CONFLICT);

        let revoked = CliError::from_reject(reject(SpokeRejectCode::GrantRevoked, None));
        assert_eq!(revoked.code, "GRANT_REVOKED");
        assert_eq!(revoked.exit_code, EXIT_NOT_AUTHORIZED);

        let expired = CliError::from_reject(reject(SpokeRejectCode::ReceiptExpired, None));
        assert_eq!(expired.code, "RECEIPT_EXPIRED");
        assert_eq!(expired.exit_code, EXIT_NOT_FOUND);

        let port = CliError::from_reject(reject(SpokeRejectCode::CapabilityPortMissing, None));
        assert_eq!(port.code, "CAPABILITY_PORT_MISSING");
        assert_eq!(port.exit_code, EXIT_INTERNAL);

        let timeout = CliError::from_reject(reject(
            SpokeRejectCode::InternalError,
            Some("STORE_TIMEOUT"),
        ));
        assert_eq!(timeout.code, "STORE_TIMEOUT");
        assert_eq!(timeout.exit_code, EXIT_CONFLICT);

        let open = CliError::from_reject(reject(
            SpokeRejectCode::InternalError,
            Some("STORE_ALREADY_OPEN"),
        ));
        assert_eq!(open.code, "STORE_ALREADY_OPEN");
        assert_eq!(open.exit_code, EXIT_CONFLICT);
    }
}
