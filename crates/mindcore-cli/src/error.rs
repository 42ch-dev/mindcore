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

    pub fn from_reject(reject: SpokeReject) -> Self {
        let reason = reject
            .details
            .as_ref()
            .and_then(|d| d.get("reason"))
            .and_then(Value::as_str);

        let (code, exit_code) = match reason {
            Some("READ_ONLY_SECONDARY") => ("READ_ONLY_SECONDARY", EXIT_NOT_AUTHORIZED),
            Some("NOT_INITIALIZED") => ("NOT_INITIALIZED", EXIT_NOT_FOUND),
            Some("WRITER_LOCKED") => ("WRITER_LOCKED", EXIT_CONFLICT),
            Some("SPACE_FROZEN") => ("SPACE_FROZEN", EXIT_CONFLICT),
            Some("HARD_LINK_REFUSED") => ("HARD_LINK_REFUSED", EXIT_NOT_AUTHORIZED),
            Some("MIGRATION_REQUIRED") => ("MIGRATION_REQUIRED", EXIT_CONFLICT),
            _ => match reject.code {
                SpokeRejectCode::InvalidInput
                | SpokeRejectCode::InvalidStatus
                | SpokeRejectCode::CursorInvalid => {
                    (reject_code_str(reject.code), EXIT_INVALID_INPUT)
                }
                SpokeRejectCode::NotAuthorized => {
                    (reject_code_str(reject.code), EXIT_NOT_AUTHORIZED)
                }
                SpokeRejectCode::NotFound | SpokeRejectCode::KnowledgeEntryNotFound => {
                    (reject_code_str(reject.code), EXIT_NOT_FOUND)
                }
                SpokeRejectCode::IdempotencyConflict
                | SpokeRejectCode::RevisionConflict
                | SpokeRejectCode::StoredRevisionStale
                | SpokeRejectCode::KnowledgeEntryAlreadyExists
                | SpokeRejectCode::SpaceFrozen
                | SpokeRejectCode::CandidateConsumed
                | SpokeRejectCode::ImportConflict
                | SpokeRejectCode::SourceRetired => (reject_code_str(reject.code), EXIT_CONFLICT),
                SpokeRejectCode::SubjectFenced => {
                    (reject_code_str(reject.code), EXIT_NOT_AUTHORIZED)
                }
                SpokeRejectCode::OutcomeUncertain => ("OUTCOME_UNCERTAIN", EXIT_INTERNAL),
                _ => (reject_code_str(reject.code), EXIT_INTERNAL),
            },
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

fn reject_code_str(code: SpokeRejectCode) -> &'static str {
    match code {
        SpokeRejectCode::InvalidInput => "INVALID_INPUT",
        SpokeRejectCode::InvalidStatus => "INVALID_STATUS",
        SpokeRejectCode::CursorInvalid => "CURSOR_INVALID",
        SpokeRejectCode::NotAuthorized => "NOT_AUTHORIZED",
        SpokeRejectCode::NotFound => "NOT_FOUND",
        SpokeRejectCode::KnowledgeEntryNotFound => "KNOWLEDGE_ENTRY_NOT_FOUND",
        SpokeRejectCode::KnowledgeEntryAlreadyExists => "KNOWLEDGE_ENTRY_ALREADY_EXISTS",
        SpokeRejectCode::IdempotencyConflict => "IDEMPOTENCY_CONFLICT",
        SpokeRejectCode::RevisionConflict => "VERSION_CONFLICT",
        SpokeRejectCode::StoredRevisionStale => "STORED_REVISION_STALE",
        SpokeRejectCode::SpaceFrozen => "SPACE_FROZEN",
        SpokeRejectCode::SubjectFenced => "SUBJECT_FENCED",
        SpokeRejectCode::CandidateConsumed => "CANDIDATE_CONSUMED",
        SpokeRejectCode::ImportConflict => "IMPORT_CONFLICT",
        SpokeRejectCode::SourceRetired => "SOURCE_RETIRED",
        SpokeRejectCode::OutcomeUncertain => "OUTCOME_UNCERTAIN",
        SpokeRejectCode::InternalError => "INTERNAL_ERROR",
        other => {
            // Leak-free fallback via static formatting isn't needed for unknown future variants;
            // callers receive the Debug/Display name from to_string() in CliError::from_reject_string.
            let _ = other;
            "INTERNAL_ERROR"
        }
    }
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CliError {}
