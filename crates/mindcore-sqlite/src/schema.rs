//! Schema classification: what `MindStore::open` serves, and the named states it refuses instead of
//! migrating over.
//!
//! An existing database is served when the migrations recorded in `_sqlx_migrations` are exactly the
//! known prefix of the embedded set — the remaining files are pending forward work. Everything else
//! is a schema this build cannot migrate without losing data, so it is refused by name before any
//! migration runs.

use spoke_operations::{SpokeReject, SpokeRejectCode};
use sqlx::migrate::{AppliedMigration, Migration};

/// Why an existing database's schema was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SchemaRefusalKind {
    #[error("the database schema is newer than this build supports")]
    NewerSchema,
    #[error("the database schema history is inconsistent")]
    DivergentSchema,
    #[error("the database schema was not recognized")]
    UnrecognizedSchema,
    #[error("the database migration did not complete")]
    DirtySchema,
}

impl SchemaRefusalKind {
    /// The stable name, also carried as `details.kind` in the addon refusal.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::NewerSchema => "schema_newer",
            Self::DivergentSchema => "schema_divergent",
            Self::UnrecognizedSchema => "schema_unrecognized",
            Self::DirtySchema => "schema_dirty",
        }
    }
}

/// A refused schema, with the applied and embedded version sets that produced it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{kind}: applied {applied:?}, embedded {embedded:?}")]
pub struct SchemaRefusal {
    pub kind: SchemaRefusalKind,
    /// Migration versions observed in `_sqlx_migrations`, ascending.
    pub applied: Vec<i64>,
    /// Versions known to this build, ascending.
    pub embedded: Vec<i64>,
    /// The first version that caused the refusal, when one exists.
    pub version: Option<i64>,
}

/// The message the addon's refusal envelope carries for any schema refusal.
const REFUSAL_MESSAGE: &str = "the database schema is not compatible with this build";

impl SchemaRefusal {
    /// Projects this refusal into the addon's existing refusal envelope.
    pub fn into_spoke_reject(self) -> SpokeReject {
        let details = serde_json::json!({
            "kind": self.kind.as_str(),
            "applied": self.applied,
            "embedded": self.embedded,
            "version": self.version,
        });
        SpokeReject {
            code: SpokeRejectCode::InvalidStatus,
            message: REFUSAL_MESSAGE.to_owned(),
            details: details.as_object().cloned(),
        }
    }
}

/// Everything opening a store can fail with.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(transparent)]
    Sqlx(#[from] sqlx::Error),
    #[error(transparent)]
    Schema(#[from] SchemaRefusal),
}

/// Classifies an applied migration set against the embedded set.
///
/// Precedence: an unknown or too-new version, then a changed historical checksum, then a gap. The
/// last step is what makes the set a prefix: applied versions must line up with the embedded ones
/// from the first file onward.
pub(crate) fn classify(
    applied: &[AppliedMigration],
    embedded: &[Migration],
) -> Result<(), SchemaRefusal> {
    let embedded_versions: Vec<i64> = embedded.iter().map(|migration| migration.version).collect();
    let observed: Vec<i64> = applied.iter().map(|migration| migration.version).collect();
    let refusal = |kind, version| SchemaRefusal {
        kind,
        applied: observed.clone(),
        embedded: embedded_versions.clone(),
        version,
    };

    if let Some(unknown) = observed
        .iter()
        .find(|version| !embedded_versions.contains(version))
    {
        return Err(refusal(SchemaRefusalKind::NewerSchema, Some(*unknown)));
    }
    for migration in applied {
        if let Some(known) = embedded
            .iter()
            .find(|known| known.version == migration.version)
        {
            if known.checksum != migration.checksum {
                return Err(refusal(
                    SchemaRefusalKind::DivergentSchema,
                    Some(migration.version),
                ));
            }
        }
    }
    for (index, version) in observed.iter().enumerate() {
        if embedded_versions.get(index) != Some(version) {
            return Err(refusal(
                SchemaRefusalKind::DivergentSchema,
                embedded_versions.get(index).copied(),
            ));
        }
    }
    Ok(())
}
