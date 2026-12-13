//! The Mind registry and its operations. A Mind is one memory space: its id is the space's
//! `space_id` and there is no second Mind id. `create` establishes the space, the cognition
//! carrier entry, the registry row and the creating principal's one default grant row in the
//! caller's transaction; a failure leaves no row. `list` and `get` read the registry back under
//! the caller's live grants. No operation archives or deletes a Mind: deactivation is the
//! space's frozen state.

use std::future::poll_fn;

use chrono::Utc;
use serde::Deserialize;
use serde_json::{Map, Number, Value};
use sqlx::sqlite::SqliteRow;
use sqlx::{Executor, Row, Sqlite, Transaction};

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{mint, MindId, SpaceId};
use mindcore_base::ir::{expiry_passed, MemoryGrantRow, MemoryRepository, MemorySpaceRow};
use mindcore_base::knowledge::KnowledgeScope;
use spoke_operations::{jcs_sha256_hex, spoke_reject, SpokeRejectCode, SpokeResult};
use spoke_schemas::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::KnowledgeEntry;

use crate::connection::TransactionGuard;
use crate::knowledge::{internal, write_entry};
use crate::repository::SqliteMemoryRepository;
use crate::store::MindStore;

/// One Mind, as its registry row and its space row state it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mind {
    pub id: MindId,
    pub display_name: Option<String>,
    pub status: MindStatus,
    /// The collection the Mind's entries and carrier live in.
    pub knowledge: KnowledgeScope,
    /// The entry in `knowledge` that holds the Mind's current judgment.
    pub carrier_entry_id: String,
    pub created_at: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MindStatus {
    Active,
    Frozen,
}

/// What `create` writes a Mind from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateMind {
    /// The id the caller names; `None` lets the library assign one.
    pub mind_id: Option<MindId>,
    pub display_name: Option<String>,
    /// The principal that receives the default grant row.
    pub owner: CallerId,
}

/// The definition a host saves for one Mind: what the entity is and how material names it. It is
/// descriptive only — it is never an access grant and never a role filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileInput {
    /// The entity's name; not empty after trimming.
    pub name: String,
    pub tags: Vec<String>,
    pub description: Option<String>,
    /// Other ways material refers to the entity.
    pub aliases: Vec<String>,
}

/// A saved definition: the input as stored, the primary Subject a run binds, the digest a run
/// pins, and when it was written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MindProfile {
    pub name: String,
    pub tags: Vec<String>,
    pub description: Option<String>,
    pub aliases: Vec<String>,
    /// The one primary Subject this profile bound; a run names no other.
    pub subject_id: String,
    pub digest: String,
    pub saved_at: String,
}

/// The capabilities of the one grant row `create` writes, in the owner's order.
pub const DEFAULT_GRANT_CAPABILITIES: [&str; 7] = [
    "recall",
    "capture",
    "review",
    "records_write",
    "knowledge_read",
    "knowledge_write",
    "admin",
];

/// The carrier entry id inside every Mind's collection.
pub const CARRIER_ENTRY_ID: &str = "ke_carrier";

/// `details.reason` of the refusal a taken Mind id answers.
pub const MIND_ALREADY_EXISTS: &str = "MIND_ALREADY_EXISTS";

/// `details.reason` of the refusal a Mind id the schema cannot hold answers.
pub const MIND_ID_INVALID: &str = "MIND_ID_INVALID";

/// `details.reason` of the refusal a populated target collection answers.
pub const MIND_COLLECTION_OCCUPIED: &str = "MIND_COLLECTION_OCCUPIED";
/// `details.reason` of the refusal a registered carrier's supersede answers.
pub const MIND_CARRIER_CANNOT_BE_SUPERSEDED: &str = "MIND_CARRIER_CANNOT_BE_SUPERSEDED";
/// `details.reason` of the refusal a registered carrier's revocation answers.
pub const MIND_CARRIER_CANNOT_BE_REVOKED: &str = "MIND_CARRIER_CANNOT_BE_REVOKED";

/// The collection a Mind's entries and carrier live in: `mind:` and the Mind's id.
pub fn knowledge_collection_of(id: &MindId) -> String {
    format!("mind:{id}")
}

/// The one primary Subject a Mind's profile provisions. Its id is derived from the Mind id, so a
/// reopen resolves the same Subject and no second one is ever registered.
pub fn primary_subject_of(id: &MindId) -> String {
    format!("subj_{id}")
}

/// The one answer a failed statement gives here, mirroring the knowledge face: a driver message
/// names local tables and columns.
fn storage_unavailable<T>() -> SpokeResult<T> {
    internal("mind storage is unavailable")
}

fn already_exists<T>(id: &MindId) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("reason".to_string(), Value::from(MIND_ALREADY_EXISTS));
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        format!("mind {id} already exists"),
        Some(details),
    )
}

fn invalid_input<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

fn invalid_input_with_reason<T>(message: impl Into<String>, reason: &str) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("reason".to_string(), Value::from(reason));
    spoke_reject(SpokeRejectCode::InvalidInput, message, Some(details))
}

/// The refusal superseding a registered carrier answers; shared with the knowledge port, which
/// owns the supersede write.
pub(crate) fn carrier_cannot_be_superseded<T>(entry_id: &str) -> SpokeResult<T> {
    invalid_input_with_reason(
        format!("mind carrier {entry_id} cannot be superseded"),
        MIND_CARRIER_CANNOT_BE_SUPERSEDED,
    )
}

/// The refusal revoking a registered carrier answers; shared with the knowledge port, which owns
/// the revocation write.
pub(crate) fn carrier_cannot_be_revoked<T>(entry_id: &str) -> SpokeResult<T> {
    invalid_input_with_reason(
        format!("mind carrier {entry_id} cannot be revoked"),
        MIND_CARRIER_CANNOT_BE_REVOKED,
    )
}

/// The empty carrier `create` establishes: an ordinary entry of type `character` with no
/// modules, so it holds no records until the first append.
fn carrier_entry(
) -> Result<KnowledgeEntry, spoke_schemas::data::knowledge_entry::error::ConversionError> {
    Ok(KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(format!(
            "{CARRIER_ENTRY_ID} carrier"
        ))?,
        created_at: None,
        disclosure: None,
        entry_id: CARRIER_ENTRY_ID.to_string(),
        entry_type: "character".to_string(),
        extensions: std::collections::HashMap::new(),
        modules: std::collections::HashMap::new(),
        owner: None,
        revision: Some(1),
        // SAFETY: the wire baseline is one; see .agents/specs/architecture/mind-model.md
        schema_version: unsafe { std::num::NonZeroU64::new_unchecked(1) },
        source_anchor: None,
        status: "confirmed".to_string(),
        updated_at: None,
    })
}

/// The operation both entry points call. It borrows `tx`: the caller begins, commits and rolls
/// back. Writes, in order, inside the caller's transaction: the space row, the carrier entry,
/// the registry row and the creating principal's one default grant row. Every refusal returns
/// before the commit and the caller's rollback leaves no row.
pub async fn create(tx: &mut Transaction<'_, Sqlite>, request: &CreateMind) -> SpokeResult<Mind> {
    if let Some(id) = &request.mind_id {
        if id.as_str().is_empty() {
            return invalid_input("mind id must not be empty");
        }
    }
    if request.owner.as_str().is_empty() {
        return invalid_input("mind owner must not be empty");
    }
    let id = request
        .mind_id
        .clone()
        .unwrap_or_else(|| MindId::new(mint("spc")));
    let space = SpaceId::new(id.as_str());
    let created_at = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();

    let repository = SqliteMemoryRepository;
    let space_row = MemorySpaceRow {
        space_id: space.clone(),
        display_name: request.display_name.clone(),
        authority_host_id: "mindcore".to_string(),
        authority_generation: 1,
        status: "active".to_string(),
        revision: Number::from(1),
        created_at: created_at.clone(),
        pending_receipts: 0,
    };
    if let Err(error) = repository.insert_space(tx, &space_row).await {
        return match error {
            crate::repository::SqliteRepositoryError::Conflict(_) => already_exists(&id),
            _ => storage_unavailable(),
        };
    }

    let collection = knowledge_collection_of(&id);
    let occupied =
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM knowledge_entries WHERE collection = ?")
            .bind(&collection)
            .fetch_one(&mut **tx)
            .await;
    match occupied {
        Ok(0) => {}
        Ok(_) => {
            return invalid_input_with_reason(
                format!("mind {id} collection is occupied"),
                MIND_COLLECTION_OCCUPIED,
            )
        }
        Err(_) => return storage_unavailable(),
    }

    let carrier = match carrier_entry() {
        Ok(entry) => entry,
        Err(error) => return internal(format!("the carrier entry could not be built: {error}")),
    };
    match write_entry(tx, &collection, carrier, None).await {
        SpokeResult::Ok(_) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }

    let written = sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
    )
    .bind(space.as_str())
    .bind(&collection)
    .bind(CARRIER_ENTRY_ID)
    .execute(&mut **tx)
    .await;
    if let Err(error) = written {
        return driver_error(error, &id);
    }

    let grant = MemoryGrantRow {
        grant_id: mint("grt"),
        space_id: space,
        subject_id: None,
        principal_id: request.owner.clone(),
        capabilities: DEFAULT_GRANT_CAPABILITIES
            .iter()
            .map(|capability| (*capability).to_string())
            .collect(),
        context_ids: Vec::new(),
        shared_access: false,
        expires_at: None,
        revoked_at: None,
        revision: Number::from(1),
        created_at: created_at.clone(),
        extensions: Map::new(),
    };
    if repository.insert_grant(tx, &grant).await.is_err() {
        return storage_unavailable();
    }

    SpokeResult::Ok(Mind {
        id,
        display_name: request.display_name.clone(),
        status: MindStatus::Active,
        knowledge: KnowledgeScope::new(collection),
        carrier_entry_id: CARRIER_ENTRY_ID.to_string(),
        created_at,
    })
}

/// `details.reason` of the refusal a second save with other content answers.
pub const PROFILE_ALREADY_SAVED: &str = "PROFILE_ALREADY_SAVED";

/// The refusal a second save of other content answers: the stored definition is never rewritten.
fn profile_conflict<T>(id: &MindId) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("reason".to_string(), Value::from(PROFILE_ALREADY_SAVED));
    spoke_reject(
        SpokeRejectCode::IdempotencyConflict,
        format!("mind {id} already has a different profile"),
        Some(details),
    )
}

/// `details.reason` of the refusal a first save whose primary Subject id is already registered
/// answers.
pub const PROFILE_SUBJECT_OCCUPIED: &str = "PROFILE_SUBJECT_OCCUPIED";

/// The refusal a first save answers when a Subject under the derived primary id is already
/// registered by an earlier binding: that row is not this profile's, so it is neither adopted nor
/// revived, and the profile row is not written.
fn profile_subject_occupied<T>(id: &MindId, subject: &str) -> SpokeResult<T> {
    invalid_input_with_reason(
        format!("mind {id} primary subject {subject} is already registered"),
        PROFILE_SUBJECT_OCCUPIED,
    )
}

/// One stored profile row decoded and checked before it can describe a perspective: the digest
/// must match the bytes it names, and the stored Subject must be the one derived from this Mind.
/// A row the schema allows but that fails either check answers the fixed internal failure rather
/// than feeding a mismatched digest or identity into a later run.
fn profile_of(
    id: &MindId,
    profile_json: &str,
    digest: String,
    subject_id: String,
    saved_at: String,
) -> SpokeResult<MindProfile> {
    let value: Value = match serde_json::from_str(profile_json) {
        Ok(value) => value,
        Err(_) => return internal("the mind profile is not decodable"),
    };
    let recomputed = match jcs_sha256_hex(&value) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if recomputed != digest {
        return internal("the mind profile does not match its digest");
    }
    let stored: StoredProfile = match serde_json::from_value(value) {
        Ok(stored) => stored,
        Err(_) => return internal("the mind profile is not decodable"),
    };
    if subject_id != primary_subject_of(id) {
        return internal("the mind profile names another primary subject");
    }
    SpokeResult::Ok(MindProfile {
        name: stored.name,
        tags: stored.tags,
        description: stored.description,
        aliases: stored.aliases,
        subject_id,
        digest,
        saved_at,
    })
}

#[derive(Deserialize)]
struct StoredProfile {
    name: String,
    tags: Vec<String>,
    description: Option<String>,
    aliases: Vec<String>,
}

/// The definition `id` saves, once: the same content replays the stored row, other content is the
/// idempotency conflict. A first save observes the Mind's freeze state and refuses before any
/// write while the space is frozen, and refuses a primary Subject id another binding already
/// registered instead of adopting it. Writes the profile row and the one primary Subject in the
/// caller's transaction — the caller begins, commits and rolls back — so a refusal or a failed
/// commit leaves neither row. Authorization is the caller's: the write runs after its live
/// `admin` check.
pub async fn save_profile(
    tx: &mut Transaction<'_, Sqlite>,
    id: &MindId,
    input: &ProfileInput,
) -> SpokeResult<MindProfile> {
    let name = input.name.trim();
    if name.is_empty() {
        return invalid_input("profile name must not be empty");
    }
    let value = serde_json::json!({
        "name": name,
        "tags": input.tags,
        "description": input.description,
        "aliases": input.aliases,
    });
    let digest = match jcs_sha256_hex(&value) {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let stored: Result<Option<(String, String, String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT profile_json, profile_digest, subject_id, created_at FROM mind_profiles \
         WHERE space_id = ?",
    )
    .bind(id.as_str())
    .fetch_optional(&mut **tx)
    .await;
    match stored {
        Ok(Some((profile_json, existing, subject_id, saved_at))) => {
            if existing != digest {
                return profile_conflict(id);
            }
            return profile_of(id, &profile_json, existing, subject_id, saved_at);
        }
        Ok(None) => {}
        Err(_) => return storage_unavailable(),
    }
    // The freeze gate every fresh write passes: the state is read on this transaction, before the
    // first row, so a frozen Mind takes no profile and a replay above still answers.
    let repository = SqliteMemoryRepository;
    let space = repository.space(&mut *tx, &SpaceId::new(id.as_str())).await;
    match space {
        Ok(Some(space)) if space.status == "frozen" => {
            return spoke_reject(
                SpokeRejectCode::SpaceFrozen,
                format!(
                    "space {id} is frozen; the mind profile is outside the maintenance allowlist"
                ),
                None,
            )
        }
        Ok(Some(_)) => {}
        Ok(None) | Err(_) => return storage_unavailable(),
    }
    // A row under the derived id was registered before this profile bound it: it is another
    // binding's Subject, so it is never adopted, reused or revived — active, fenced or archived.
    let subject = primary_subject_of(id);
    let registered: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT status FROM memory_subjects WHERE space_id = ? AND subject_id = ?",
    )
    .bind(id.as_str())
    .bind(&subject)
    .fetch_optional(&mut **tx)
    .await;
    match registered {
        Ok(None) => {}
        Ok(Some(_)) => return profile_subject_occupied(id, &subject),
        Err(_) => return storage_unavailable(),
    }
    let profile_json = match serde_jcs::to_string(&value) {
        Ok(profile_json) => profile_json,
        Err(_) => return storage_unavailable(),
    };
    let saved_at = Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string();
    let written = sqlx::query(
        "INSERT INTO mind_profiles (space_id, profile_json, profile_digest, subject_id, created_at) \
         VALUES (?, ?, ?, ?, ?)",
    )
    .bind(id.as_str())
    .bind(&profile_json)
    .bind(&digest)
    .bind(&subject)
    .bind(&saved_at)
    .execute(&mut **tx)
    .await;
    if written.is_err() {
        return storage_unavailable();
    }
    let inserted = sqlx::query(
        "INSERT INTO memory_subjects (space_id, subject_id, status, revision, created_at) \
         VALUES (?, ?, 'active', 1, ?)",
    )
    .bind(id.as_str())
    .bind(&subject)
    .bind(&saved_at)
    .execute(&mut **tx)
    .await;
    if let Err(error) = inserted {
        return match error {
            sqlx::Error::Database(error) if error.is_unique_violation() => {
                profile_subject_occupied(id, &subject)
            }
            _ => storage_unavailable(),
        };
    }
    SpokeResult::Ok(MindProfile {
        name: name.to_string(),
        tags: input.tags.clone(),
        description: input.description.clone(),
        aliases: input.aliases.clone(),
        subject_id: subject,
        digest,
        saved_at,
    })
}

/// The stored definition of `id`, or `None` while the Mind's setup is unfinished. It takes an
/// executor, so a caller reads on its own transaction or on a bare connection alike.
pub async fn read_profile<'e, E>(executor: E, id: &MindId) -> SpokeResult<Option<MindProfile>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let row: Result<Option<(String, String, String, String)>, sqlx::Error> = sqlx::query_as(
        "SELECT profile_json, profile_digest, subject_id, created_at FROM mind_profiles \
         WHERE space_id = ?",
    )
    .bind(id.as_str())
    .fetch_optional(executor)
    .await;
    match row {
        Ok(None) => SpokeResult::Ok(None),
        Ok(Some((profile_json, digest, subject_id, saved_at))) => {
            match profile_of(id, &profile_json, digest, subject_id, saved_at) {
                SpokeResult::Ok(profile) => SpokeResult::Ok(Some(profile)),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            }
        }
        Err(_) => storage_unavailable(),
    }
}

/// A driver failure of the registry write: a unique violation is the taken-id refusal, a
/// violated length check on the id is invalid input, anything else is the fixed storage answer.
fn driver_error<T>(error: sqlx::Error, id: &MindId) -> SpokeResult<T> {
    match error {
        sqlx::Error::Database(error) if error.is_unique_violation() => already_exists(id),
        sqlx::Error::Database(error) if error.is_check_violation() => {
            invalid_input_with_reason(format!("mind id {id} is not storable"), MIND_ID_INVALID)
        }
        _ => storage_unavailable(),
    }
}

/// One row of the shared read: the registry row joined to its space row and one live-grant
/// candidate, with the two grant columns whose decode admission requires.
type JoinRow = (
    String,
    String,
    String,
    Option<String>,
    String,
    String,
    Option<String>,
    String,
    String,
);

macro_rules! grant_columns {
    () => {
        "SELECT m.space_id, m.knowledge_collection, m.carrier_entry_id, \
         s.display_name, s.status, s.created_at, g.expires_at, g.capabilities_json, \
         g.context_ids_json \
         FROM memory_grants g \
         JOIN minds m ON m.space_id = g.space_id \
         JOIN memory_spaces s ON s.space_id = g.space_id"
    };
}

/// A joined row that admission would refuse because its grant columns do not decode admits
/// nothing, so the registry reads skip it instead of erroring or naming a Mind.
fn row_decodes(capabilities_json: &str, context_ids_json: &str) -> bool {
    crate::repository::decode_grant_columns(capabilities_json, context_ids_json).is_ok()
}

/// One joined row from a raw driver row, or `None` when any column does not decode.
///
/// `query_as` maps the whole row through SQLx's `try_map`, whose error ends the stream, so a good
/// row sorted after an undecodable one would never be seen. The registry reads take raw driver
/// rows and decode each one here: an undecodable row is invisible rather than fatal.
fn join_of(row: &SqliteRow) -> Option<JoinRow> {
    Some((
        row.try_get("space_id").ok()?,
        row.try_get("knowledge_collection").ok()?,
        row.try_get("carrier_entry_id").ok()?,
        row.try_get("display_name").ok()?,
        row.try_get("status").ok()?,
        row.try_get("created_at").ok()?,
        row.try_get("expires_at").ok()?,
        row.try_get("capabilities_json").ok()?,
        row.try_get("context_ids_json").ok()?,
    ))
}

/// One `visible_mind_ids` row from a raw driver row, or `None` when any column does not decode:
/// the id read omits an undecodable row and keeps serving the rest.
fn visible_id_of(row: &SqliteRow) -> Option<(String, Option<String>, String, String)> {
    Some((
        row.try_get("space_id").ok()?,
        row.try_get("expires_at").ok()?,
        row.try_get("capabilities_json").ok()?,
        row.try_get("context_ids_json").ok()?,
    ))
}

/// One joined row becomes a Mind; the strict status decode refuses a row the schema's CHECK
/// forbids, and the fixed message names no stored value.
fn mind_of(
    space_id: String,
    collection: String,
    carrier: String,
    display_name: Option<String>,
    status: String,
    created_at: String,
) -> SpokeResult<Mind> {
    let status = match status.as_str() {
        "active" => MindStatus::Active,
        "frozen" => MindStatus::Frozen,
        _ => {
            return internal(format!(
                "the status of mind space {space_id} is not decodable"
            ))
        }
    };
    SpokeResult::Ok(Mind {
        id: MindId::new(space_id),
        display_name,
        status,
        knowledge: KnowledgeScope::new(collection),
        carrier_entry_id: carrier,
        created_at,
    })
}

/// The read `list_minds` runs, driven from the principal's grant index. Rows stream one at a
/// time — peak memory is the output plus the current row, never one copy per matching grant.
/// Rows arrive grouped by Mind: the adjacent-group de-duplication keeps the first live row of
/// each group and skips the rest, and an expired row only hides its Mind when no later row of
/// the same group is live. A row whose columns do not decode is invisible rather than fatal:
/// it is skipped and the read keeps going, so a good row sorted after it still lists the Mind.
async fn read_visible(store: &MindStore, caller: &CallerId) -> SpokeResult<Vec<Mind>> {
    let mut lease = match store.connection().acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage_unavailable(),
    };
    let mut rows = sqlx::query(concat!(
        grant_columns!(),
        " WHERE g.principal_id = ?1 AND g.revoked_at IS NULL ORDER BY m.space_id, g.grant_id"
    ))
    .bind(caller.as_str())
    .fetch(&mut *lease);
    let mut minds = Vec::new();
    let mut emitted: Option<String> = None;
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let row = match row {
            Ok(row) => row,
            Err(_) => return storage_unavailable(),
        };
        let Some((
            space_id,
            collection,
            carrier,
            display_name,
            status,
            created_at,
            expires_at,
            capabilities_json,
            context_ids_json,
        )) = join_of(&row)
        else {
            continue;
        };
        if emitted.as_deref() == Some(space_id.as_str()) {
            continue;
        }
        if expiry_passed(expires_at.as_deref(), Utc::now()) {
            continue;
        }
        if !row_decodes(&capabilities_json, &context_ids_json) {
            continue;
        }
        let mind = match mind_of(
            space_id,
            collection,
            carrier,
            display_name,
            status,
            created_at,
        ) {
            SpokeResult::Ok(mind) => mind,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        emitted = Some(mind.id.as_str().to_string());
        minds.push(mind);
    }
    SpokeResult::Ok(minds)
}

/// The read `get_mind` runs: the point constraint on `(principal_id, space_id)` lets the grant
/// index seek directly, so a point read never scans unrelated grants. The visibility rule is the
/// one `read_visible` applies.
async fn read_one_visible(
    store: &MindStore,
    caller: &CallerId,
    id: &MindId,
) -> SpokeResult<Vec<Mind>> {
    let mut lease = match store.connection().acquire().await {
        Ok(lease) => lease,
        Err(_) => return storage_unavailable(),
    };
    let mut rows = sqlx::query(concat!(
        grant_columns!(),
        " WHERE g.principal_id = ?1 AND g.space_id = ?2 AND g.revoked_at IS NULL ORDER BY g.grant_id"
    ))
    .bind(caller.as_str())
    .bind(id.as_str())
    .fetch(&mut *lease);
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let row = match row {
            Ok(row) => row,
            Err(_) => return storage_unavailable(),
        };
        let Some((
            space_id,
            collection,
            carrier,
            display_name,
            status,
            created_at,
            expires_at,
            capabilities_json,
            context_ids_json,
        )) = join_of(&row)
        else {
            continue;
        };
        if expiry_passed(expires_at.as_deref(), Utc::now()) {
            continue;
        }
        if !row_decodes(&capabilities_json, &context_ids_json) {
            continue;
        }
        return match mind_of(
            space_id,
            collection,
            carrier,
            display_name,
            status,
            created_at,
        ) {
            SpokeResult::Ok(mind) => SpokeResult::Ok(vec![mind]),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        };
    }
    SpokeResult::Ok(Vec::new())
}

/// The Mind ids `caller` holds a live grant in, read through the caller's own
/// transaction so `memory.spaces.list` sees exactly the rows its effect
/// commits against. This is the registry's own join `read_visible` runs,
/// reduced to the id: one joined row per live grant, de-duplicated in `id`
/// order by the same adjacent-group rule. A frozen Mind's id is answered — the
/// space row carries its status — and a space with no registry row never
/// joins, so it is never in the answer.
pub async fn visible_mind_ids(
    tx: &mut Transaction<'_, Sqlite>,
    caller: &str,
) -> SpokeResult<Vec<String>> {
    let mut rows = sqlx::query(
        "SELECT m.space_id, g.expires_at, g.capabilities_json, g.context_ids_json \
         FROM memory_grants g \
         JOIN minds m ON m.space_id = g.space_id \
         JOIN memory_spaces s ON s.space_id = g.space_id \
         WHERE g.principal_id = ?1 AND g.revoked_at IS NULL \
         ORDER BY m.space_id, g.grant_id",
    )
    .bind(caller)
    .fetch(&mut **tx);
    let mut ids = Vec::new();
    let mut emitted: Option<String> = None;
    while let Some(row) = poll_fn(|cx| rows.as_mut().poll_next(cx)).await {
        let row = match row {
            Ok(row) => row,
            Err(_) => return storage_unavailable(),
        };
        let Some((space_id, expires_at, capabilities_json, context_ids_json)) = visible_id_of(&row)
        else {
            continue;
        };
        if emitted.as_deref() == Some(space_id.as_str()) {
            continue;
        }
        if expiry_passed(expires_at.as_deref(), Utc::now()) {
            continue;
        }
        if !row_decodes(&capabilities_json, &context_ids_json) {
            continue;
        }
        emitted = Some(space_id.clone());
        ids.push(space_id);
    }
    SpokeResult::Ok(ids)
}

/// The collection the Mind registered for `space_id`, or `None` when no registry row names one.
///
/// The one registry read: it takes an executor, so a served op resolves its route on the
/// transaction its statement runs on and a caller holding a bare connection reads the same row.
pub async fn registered_collection<'e, E>(
    executor: E,
    space_id: &str,
) -> SpokeResult<Option<String>>
where
    E: Executor<'e, Database = Sqlite>,
{
    let collection: Result<Option<String>, sqlx::Error> =
        sqlx::query_scalar("SELECT knowledge_collection FROM minds WHERE space_id = ?")
            .bind(space_id)
            .fetch_optional(executor)
            .await;
    match collection {
        Ok(collection) => SpokeResult::Ok(collection),
        Err(_) => storage_unavailable(),
    }
}

impl MindStore {
    /// `create` in one immediate-write transaction.
    pub async fn create_mind(&self, request: &CreateMind) -> SpokeResult<Mind> {
        let mut lease = match self.connection().acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
            Ok(transaction) => transaction,
            Err(_) => return storage_unavailable(),
        };
        let created = create(&mut transaction, request).await;
        let mind = match created {
            SpokeResult::Ok(mind) => mind,
            SpokeResult::Reject(reject) => {
                let _ = transaction.rollback().await;
                return SpokeResult::Reject(reject);
            }
        };
        if transaction.commit().await.is_err() {
            return storage_unavailable();
        }
        SpokeResult::Ok(mind)
    }

    /// Every Mind whose space `caller` holds a live grant in, in `id` order.
    pub async fn list_minds(&self, caller: &CallerId) -> SpokeResult<Vec<Mind>> {
        read_visible(self, caller).await
    }

    /// One Mind `caller` may see; `NotFound` for any other id.
    pub async fn get_mind(&self, caller: &CallerId, id: &MindId) -> SpokeResult<Mind> {
        match read_one_visible(self, caller, id).await {
            SpokeResult::Ok(mut minds) => {
                if let Some(mind) = minds.pop() {
                    SpokeResult::Ok(mind)
                } else {
                    spoke_reject(
                        SpokeRejectCode::NotFound,
                        format!("mind {id} not found"),
                        None,
                    )
                }
            }
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}
