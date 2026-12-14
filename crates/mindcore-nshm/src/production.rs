//! The Mind's saved definition and its sources: the one profile write, and the source identity,
//! import and versioned reads the new contract opens.
//!
//! The bounds integration contract §4 assigns to this module are enforced here, before any byte
//! reaches the authority: at most 16 tags and 32 aliases of at most 200 characters each, a
//! description of at most 2,000 characters, and at most 2,000 sources per query or import with a
//! relative display path of at most 1,024 bytes. Every disposition the answers carry — `present`,
//! `analyzed`, `replayed` and the current version — is the authority's own; nothing here infers
//! storage state, and no name, id, key or version is guessed.

use mindcore_base::knowledge::validate_display_path;
use mindcore_runtime::ingest::perspective;
use mindcore_runtime::ingest::{
    DocumentProgress as RuntimeDocumentProgress,
    DocumentProgressState as RuntimeDocumentProgressState, IngestRole as RuntimeIngestRole,
    IngestRunSummary as RuntimeIngestRunSummary, IngestStatusView as RuntimeIngestStatusView,
    IngestStep as RuntimeIngestStep, ProductionImportStart as RuntimeProductionImportStart,
    ProductionPinsStart as RuntimeProductionPinsStart, RoleReply as RuntimeRoleReply,
    RoleRequest as RuntimeRoleRequest, RunContributions as RuntimeRunContributions,
    SourceDocumentInput as RuntimeSourceDocument, SourceIdentityView as RuntimeSourceIdentity,
    SourcePin as RuntimeSourcePin,
};
use mindcore_runtime::minds::{MindProfile, ProfileInput as RuntimeProfileInput};
use mindcore_runtime::{
    BatchReceipt, BatchState, CallerId, Mind, MindId, MindStore, SpokeReject,
    SpokeRejectCode as RuntimeRejectCode, SpokeResult, minds,
};
use nsh_core::JsonValue;
use nsh_core::element::{JsError, JsObject, PropEnum};
use serde_json::json;

use crate::error::{SpokeRejectCode, invalid_input, reject_to_js_error, resolve};
use crate::types::validate_text;
use crate::write::{
    WriteOperationKind, WriteProvenance, WriteReceipt, WriteReceiptState, WriteTargetOutcome,
};

/// The most tags one definition may carry.
const MAX_TAGS: usize = 16;
/// The most aliases one definition may carry.
const MAX_ALIASES: usize = 32;
/// The most characters one tag or alias may carry.
const MAX_TERM_CHARS: usize = 200;
/// The most characters one description may carry.
const MAX_DESCRIPTION_CHARS: usize = 2_000;
/// The most sources one identity query or one import may carry.
const MAX_DOCUMENTS: usize = 2_000;

/// The most bytes one import's caller key may carry.
const MAX_BATCH_BYTES: usize = 128;
/// The most characters one run's batch note may carry.
const MAX_SOURCE_NOTE_CHARS: usize = 500;

/// How the host saves one Mind's definition.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct ProfileInput {
    /// The entity's name; not empty after trimming.
    pub name: String,
    /// A few words describing the entity, at most 16.
    pub tags: Vec<String>,
    /// One or two sentences in the user's own words, at most 2,000 characters.
    pub description: Option<String>,
    /// Other ways material refers to the entity, at most 32.
    pub aliases: Vec<String>,
}

/// One saved definition as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct ProfileView {
    /// The entity's name, trimmed by the authority.
    pub name: String,
    /// The descriptive tags the definition carries.
    pub tags: Vec<String>,
    /// The description the definition carries, when it has one.
    pub description: Option<String>,
    /// The other names the definition carries.
    pub aliases: Vec<String>,
    /// The lowercase JCS SHA-256 digest the saved definition binds.
    pub profile_digest: String,
    /// The RFC 3339 instant the authority wrote the definition at.
    pub saved_at: String,
}

impl ProfileInput {
    /// The module's own bounds, refused before the authority reads any field.
    fn validate(&self) -> Result<(), JsError> {
        if self.tags.len() > MAX_TAGS {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a definition carries at most {MAX_TAGS} tags"),
            ));
        }
        if self.aliases.len() > MAX_ALIASES {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a definition carries at most {MAX_ALIASES} aliases"),
            ));
        }
        if self
            .description
            .as_ref()
            .is_some_and(|description| description.chars().count() > MAX_DESCRIPTION_CHARS)
        {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a description carries at most {MAX_DESCRIPTION_CHARS} characters"),
            ));
        }
        if self
            .tags
            .iter()
            .chain(self.aliases.iter())
            .any(|term| term.chars().count() > MAX_TERM_CHARS)
        {
            return Err(invalid_input(
                "PROFILE_INPUT_INVALID",
                format!("a tag or alias carries at most {MAX_TERM_CHARS} characters"),
            ));
        }
        Ok(())
    }

    /// The authority's own request type.
    fn into_input(self) -> RuntimeProfileInput {
        RuntimeProfileInput {
            name: self.name,
            tags: self.tags,
            description: self.description,
            aliases: self.aliases,
        }
    }
}

impl ProfileView {
    /// The boundary shape of one saved definition.
    fn of(profile: MindProfile) -> Self {
        Self {
            name: profile.name,
            tags: profile.tags,
            description: profile.description,
            aliases: profile.aliases,
            profile_digest: profile.digest,
            saved_at: profile.saved_at,
        }
    }
}

/// Saves one Mind's definition once, under the client's own principal and its live `admin`.
///
/// The same content replays the stored definition; other content is the authority's
/// `IDEMPOTENCY_CONFLICT` with `details.reason = "PROFILE_ALREADY_SAVED"`.
pub(crate) async fn save_profile(
    store: &MindStore,
    caller: &CallerId,
    mind_id: String,
    input: ProfileInput,
) -> Result<ProfileView, JsError> {
    input.validate()?;
    validate_text(&mind_id, "MIND_ID_INVALID", "the Mind id")?;
    let saved = resolve(
        minds::save_profile(store, caller, &MindId::new(mind_id), &input.into_input()).await,
    )?;
    Ok(ProfileView::of(saved))
}

/// One Mind's saved definition, or `None` while its setup is unfinished.
///
/// The read re-admits the handle's own principal through the registry's visibility rule, so a
/// caller without a live grant in the Mind's space reads nothing.
pub(crate) async fn profile(
    store: &MindStore,
    principal_id: &str,
    mind_id: &str,
) -> Result<Option<ProfileView>, JsError> {
    let caller = CallerId::new(principal_id.to_owned());
    let saved = resolve(minds::profile(store, &caller, &MindId::new(mind_id.to_owned())).await)?;
    Ok(saved.map(ProfileView::of))
}

/// One source as the host supplies it: the exact UTF-8 text and an optional relative display path.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct SourceDocumentInput {
    /// The exact UTF-8 source text.
    pub bytes: String,
    /// The relative display path the document declared, when it has one.
    pub path: Option<String>,
}

/// The batch whose content identities the host asks for.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct SourceIdentityQuery {
    /// The sources to identify, in the order their answers are wanted.
    pub documents: Vec<SourceDocumentInput>,
}

/// One source's content identity and the two dispositions a caller acts on.
#[derive(Debug, Clone, JsObject)]
pub struct SourceIdentity {
    /// The document gate's reserved id for these bytes.
    pub entry_id: String,
    /// The lowercase BLAKE3 of the exact source bytes.
    pub digest: String,
    /// Whether this Mind already holds a live document for that content.
    pub present: bool,
    /// Whether a finished perspective run settled every chunk of that pinned document.
    pub analyzed: bool,
}

/// One batch of sources to import.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct DocumentImportRequest {
    /// The caller key the batch is filed under.
    pub batch_id: String,
    /// The sources to admit, in declared order.
    pub documents: Vec<SourceDocumentInput>,
}

/// One document an import committed.
#[derive(Debug, Clone, JsObject)]
pub struct AdmittedDocument {
    /// The document gate's reserved id for these bytes.
    pub entry_id: String,
    /// The version the publication assigned.
    pub version: u64,
    /// The lowercase BLAKE3 of the exact admitted bytes.
    pub digest: String,
    /// The first relative display path the document declared, or null for a pathless document.
    pub path: Option<String>,
}

/// What one import answered: the gate's operation identity and receipt, and the documents it
/// committed in declared order.
#[derive(Debug, Clone, JsObject)]
pub struct DocumentImportResult {
    /// The document gate request the sources came from.
    pub request_id: String,
    /// The request digest the gate bound.
    pub request_digest: String,
    /// The receipt the gate settled, including whether this call replayed a retained one.
    pub receipt: WriteReceipt,
    /// The committed documents in declared order, each with its durable display path.
    pub documents: Vec<AdmittedDocument>,
}

/// One pinned source version as JS reads it.
#[derive(Debug, Clone, JsObject)]
pub struct SourceDocumentView {
    /// The document gate's reserved id.
    pub entry_id: String,
    /// The pinned version this answer restored.
    pub version: u64,
    /// The exact UTF-8 bytes that version carries.
    pub bytes: String,
    /// The display path the document declared, or null for a pathless document.
    pub path: Option<String>,
}

/// One passage to cut from a pinned source version.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct PassageRequest {
    /// The document gate's reserved id.
    pub entry_id: String,
    /// The pinned version the passage is cut from.
    pub version: u64,
    /// The passage's first byte, in UTF-8 bytes of the pinned version.
    pub byte_start: u64,
    /// The passage's end, exclusive, in UTF-8 bytes of the pinned version.
    pub byte_end: u64,
}

/// One passage as JS reads it: the exact source text and the document's display path.
#[derive(Debug, Clone, JsObject)]
pub struct PassageView {
    /// The display path the document declared, or null for a pathless document.
    pub path: Option<String>,
    /// The exact text the requested byte span covers.
    pub text: String,
}

/// The authority's own source input for one host-supplied document.
fn runtime_document(document: &SourceDocumentInput) -> RuntimeSourceDocument {
    RuntimeSourceDocument {
        bytes: document.bytes.clone(),
        path: document.path.clone(),
    }
}

impl SourceIdentity {
    /// The boundary shape of one authority identity.
    fn of(identity: RuntimeSourceIdentity) -> Self {
        Self {
            entry_id: identity.entry_id,
            digest: identity.digest,
            present: identity.present,
            analyzed: identity.analyzed,
        }
    }
}

/// The identity and the two dispositions of one batch, in declared order.
pub(crate) async fn source_identities(
    mind: &Mind,
    input: SourceIdentityQuery,
) -> Result<Vec<SourceIdentity>, JsError> {
    validate_documents(&input.documents)?;
    let documents: Vec<RuntimeSourceDocument> =
        input.documents.iter().map(runtime_document).collect();
    let identities = resolve(mind.source_identities(&documents).await)?;
    Ok(identities.into_iter().map(SourceIdentity::of).collect())
}

/// One path-carrying import under the caller's own batch key.
///
/// `replayed` is the gate's own fresh-versus-retained verdict, and `documents[].path` is read back
/// from each committed document's durable metadata, never echoed from the request.
pub(crate) async fn import_documents(
    mind: &Mind,
    principal_id: &str,
    mind_id: &str,
    input: DocumentImportRequest,
) -> Result<DocumentImportResult, JsError> {
    validate_batch_key(&input.batch_id)?;
    validate_documents(&input.documents)?;
    let documents: Vec<RuntimeSourceDocument> =
        input.documents.iter().map(runtime_document).collect();
    let (imported, paths) = resolve(
        mind.import_source_documents_with_paths(&input.batch_id, &documents)
            .await,
    )?;
    let outcomes = import_outcomes(serialized(&imported.result.receipt)?);
    let artifact_ids: Vec<String> = outcomes
        .iter()
        .filter(|outcome| outcome.published)
        .map(|outcome| outcome.entry_id.clone())
        .collect();
    let admitted = imported
        .result
        .documents
        .into_iter()
        .zip(paths)
        .map(|(document, path)| AdmittedDocument {
            entry_id: document.entry_id,
            version: document.version,
            digest: document.digest,
            path,
        })
        .collect();
    Ok(DocumentImportResult {
        request_id: imported.result.request_id.clone(),
        request_digest: imported.result.request_digest.clone(),
        receipt: WriteReceipt {
            receipt_id: imported.result.request_id.clone(),
            idempotency_key: input.batch_id,
            request_digest: Some(imported.result.request_digest.clone()),
            state: receipt_state(imported.result.receipt.state),
            replayed: imported.replayed,
            provenance: WriteProvenance {
                principal_id: principal_id.to_owned(),
                mind_id: mind_id.to_owned(),
                operation: WriteOperationKind::KnowledgeDocumentWrite,
                artifact_ids,
                committed_revision: None,
                created_at: None,
                completed_at: None,
            },
            outcomes,
            failure: None,
        },
        documents: admitted,
    })
}

/// One pinned source version, or the current authorized head when the caller names no version.
pub(crate) async fn read_source(
    mind: &Mind,
    entry_id: String,
    version: Option<u64>,
) -> Result<SourceDocumentView, JsError> {
    let source = resolve(mind.read_source_at(&entry_id, version).await)?;
    Ok(SourceDocumentView {
        entry_id: source.entry_id,
        version: source.version,
        bytes: source.bytes,
        path: source.path,
    })
}

/// One passage cut from the named pinned version, on character boundaries inside its bytes.
pub(crate) async fn source_passage(
    mind: &Mind,
    input: PassageRequest,
) -> Result<PassageView, JsError> {
    let source = resolve(
        mind.read_source_at(&input.entry_id, Some(input.version))
            .await,
    )?;
    let start = usize::try_from(input.byte_start).map_err(|_| span_refused())?;
    let end = usize::try_from(input.byte_end).map_err(|_| span_refused())?;
    if start >= end || end > source.bytes.len() {
        return Err(span_refused());
    }
    let text = source.bytes.get(start..end).ok_or_else(span_refused)?;
    Ok(PassageView {
        path: source.path,
        text: text.to_owned(),
    })
}

/// The module's own source bounds, refused before the authority reads a field.
fn validate_documents(documents: &[SourceDocumentInput]) -> Result<(), JsError> {
    if documents.len() > MAX_DOCUMENTS {
        return Err(invalid_input(
            "SOURCE_INPUT_INVALID",
            format!("a batch carries at most {MAX_DOCUMENTS} documents"),
        ));
    }
    for document in documents {
        if let Some(path) = &document.path {
            validate_path(path)?;
        }
    }
    Ok(())
}

/// One display path under the authority's public source-path contract.
fn validate_path(path: &str) -> Result<(), JsError> {
    validate_display_path(path).map_err(|reason| {
        invalid_input(
            "SOURCE_PATH_INVALID",
            format!("a path is invalid: {reason}"),
        )
    })
}

/// The batch key every import requires: `1` to `128` bytes and no control characters.
fn validate_batch_key(key: &str) -> Result<(), JsError> {
    if key.is_empty() || key.len() > MAX_BATCH_BYTES || key.chars().any(char::is_control) {
        return Err(invalid_input(
            "IDEMPOTENCY_KEY_INVALID",
            format!("`batchId` is 1 to {MAX_BATCH_BYTES} bytes and carries no control characters"),
        ));
    }
    Ok(())
}

/// The pinned bytes a passage span cannot name: outside the bytes or off a character boundary.
fn span_refused() -> JsError {
    invalid_input(
        "PASSAGE_INVALID",
        "a passage needs byteStart < byteEnd inside the pinned bytes, on UTF-8 boundaries",
    )
}

/// The receipt as the wire object the authority prints.
fn serialized(receipt: &BatchReceipt) -> Result<JsonValue, JsError> {
    serde_json::to_value(receipt).map_err(|error| {
        JsError::Error(format!("the import receipt does not print: {error}"))
            .with_code(SpokeRejectCode::InternalError.js_name())
            .with(
                "details",
                json!({"reason": "RESPONSE_UNEXPECTED", "retry_class": "terminal"}),
            )
    })
}

/// The receipt state a settled batch reports, as the shared receipt vocabulary spells it.
fn receipt_state(state: BatchState) -> WriteReceiptState {
    match state {
        BatchState::Committed => WriteReceiptState::Committed,
        BatchState::InFlight => WriteReceiptState::InFlight,
        BatchState::Incomplete => WriteReceiptState::Incomplete,
        BatchState::Unknown => WriteReceiptState::Unknown,
    }
}

/// Every target the import's receipt classifies: the published documents, then the ones that
/// stayed unpublished with the authority's reason.
fn import_outcomes(receipt: JsonValue) -> Vec<WriteTargetOutcome> {
    let mut outcomes = Vec::new();
    let committed = receipt
        .get("committed")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten();
    for item in committed {
        let identity = item.get("identity").unwrap_or(&JsonValue::Null);
        outcomes.push(WriteTargetOutcome {
            collection: member(identity, "collection"),
            entry_id: member(identity, "entry_id"),
            published: true,
            version: identity.get("version").and_then(JsonValue::as_u64),
            commit: identity
                .get("commit")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
            reason: None,
        });
    }
    let unsettled = receipt
        .get("incomplete")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
        .chain(
            receipt
                .get("skipped")
                .and_then(JsonValue::as_array)
                .into_iter()
                .flatten(),
        );
    for item in unsettled {
        outcomes.push(WriteTargetOutcome {
            collection: String::new(),
            entry_id: member(item, "item_id"),
            published: false,
            version: None,
            commit: None,
            reason: item
                .get("reason")
                .and_then(JsonValue::as_str)
                .map(str::to_owned),
        });
    }
    outcomes
}

/// One text member of a wire object, empty when absent.
fn member(value: &JsonValue, name: &str) -> String {
    value
        .get(name)
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// The production state a Mind is in, as the rail reads it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum ProductionKind {
    /// No definition is saved yet, so the setup is unfinished.
    #[prop(rename = "unfinished_setup")]
    UnfinishedSetup,
    /// The definition is saved and no material has been importd.
    #[prop(rename = "blank")]
    Blank,
    /// The definition is saved and the Mind holds material.
    #[prop(rename = "readable")]
    Readable,
    /// One of this caller's runs stopped before it finished.
    #[prop(rename = "interrupted")]
    Interrupted,
    /// This reader lacks the supplemental read grant, so no truthful summary can be answered.
    #[prop(rename = "unavailable")]
    Unavailable,
}

/// One Mind's production summary: its state, its authorized document count and its newest
/// perspective run.
#[derive(Debug, Clone, JsObject)]
pub struct ProductionStateView {
    /// The state the rail shows.
    pub kind: ProductionKind,
    /// The caller's readable document count: zero for a new Mind, null only when unavailable.
    pub document_count: Option<u64>,
    /// The newest perspective run of this caller, or null before the first run.
    pub run: Option<IngestRunSummary>,
}

impl ProductionStateView {
    /// The true summary of a Mind this client has only just created: no definition, no material,
    /// no run. This is the one state that needs no authority read to state truthfully.
    pub(crate) fn brand_new() -> Self {
        Self {
            kind: ProductionKind::UnfinishedSetup,
            document_count: Some(0),
            run: None,
        }
    }

    /// The summary a reader without the supplemental read grant gets: no count, no run and no
    /// claim about material. It is neither blank nor unfinished.
    pub(crate) fn unavailable() -> Self {
        Self {
            kind: ProductionKind::Unavailable,
            document_count: None,
            run: None,
        }
    }
}

/// One Mind's current production summary, read under the caller's own live grants.
///
/// The profile read uses the registry's visibility rule; the document count and the run listing
/// each read the caller's live `knowledge_read` before any row, so a caller that cannot read the
/// Mind refuses instead of being shown an empty or blank state.
pub(crate) async fn production_state(
    store: &MindStore,
    caller: &CallerId,
    mind_id: &str,
    mind: &Mind,
) -> Result<ProductionStateView, JsError> {
    // The count and the listing each read this caller's live `knowledge_read` before any row. A
    // reader without it gets the one truthful answer a summary alone may carry: unavailable, with
    // no count and no run. Any other refusal is the authority's and is not swallowed.
    let documents = match mind.document_count().await {
        SpokeResult::Ok(documents) => documents,
        SpokeResult::Reject(reject) if without_read_grant(&reject) => {
            return Ok(ProductionStateView::unavailable());
        }
        SpokeResult::Reject(reject) => return Err(reject_to_js_error(reject)),
    };
    let runs = match mind.list_ingest_runs().await {
        SpokeResult::Ok(runs) => runs,
        SpokeResult::Reject(reject) if without_read_grant(&reject) => {
            return Ok(ProductionStateView::unavailable());
        }
        SpokeResult::Reject(reject) => return Err(reject_to_js_error(reject)),
    };
    let profile = resolve(minds::profile(store, caller, &MindId::new(mind_id.to_owned())).await)?;
    let run = runs
        .into_iter()
        .find(|run| run.methodology == perspective::METHODOLOGY_VERSION);
    let kind = if profile.is_none() {
        ProductionKind::UnfinishedSetup
    } else if run.as_ref().is_some_and(|run| !run_is_terminal(&run.state)) {
        ProductionKind::Interrupted
    } else if documents == 0 {
        ProductionKind::Blank
    } else {
        ProductionKind::Readable
    };
    Ok(ProductionStateView {
        kind,
        document_count: Some(documents),
        run: run.map(IngestRunSummary::of),
    })
}

/// Whether a journaled run state is terminal: `completed`, `failed` and `partial` are, and the
/// three work states are not.
fn run_is_terminal(state: &str) -> bool {
    matches!(state, "completed" | "failed" | "partial")
}

/// Whether a read answered that this caller has no live read coverage, as opposed to any other
/// failure.
fn without_read_grant(reject: &SpokeReject) -> bool {
    reject.code == RuntimeRejectCode::NotAuthorized
}

/// Starts one production run from exactly one of the two branch inputs and answers the run's
/// actual next step.
///
/// The fresh-import branch names the public identity the gate's result answered; the authority
/// resolves the real receipt through this caller's own admission and refuses an altered, foreign
/// or differently ordered identity before the journal. The ordered branch takes admitted sources
/// only and pins each one through the same admission. Repeating the same start and run id answers
/// the journaled run; the next step is read from the journal, never from the start's status.
pub(crate) async fn start_ingest(
    mind: &Mind,
    input: StartIngestRequest,
) -> Result<IngestStep, JsError> {
    if input
        .source_note
        .as_ref()
        .is_some_and(|note| note.chars().count() > MAX_SOURCE_NOTE_CHARS)
    {
        return Err(invalid_input(
            "SOURCE_NOTE_INVALID",
            format!("`sourceNote` carries at most {MAX_SOURCE_NOTE_CHARS} characters"),
        ));
    }
    let run_id = input.run_id.clone();
    match (input.import, input.sources) {
        (Some(import), None) => {
            let sources: Vec<RuntimeSourcePin> = import
                .documents
                .into_iter()
                .map(|document| RuntimeSourcePin {
                    entry_id: document.entry_id,
                    version: document.version,
                    digest: document.digest,
                })
                .collect();
            resolve(
                mind.start_production_import(&RuntimeProductionImportStart {
                    run_id: run_id.clone(),
                    request_id: import.request_id,
                    request_digest: import.request_digest,
                    sources,
                    source_note: input.source_note,
                })
                .await,
            )?;
        }
        (None, Some(selection)) => {
            let sources: Vec<RuntimeSourcePin> = selection
                .into_iter()
                .map(|pin| RuntimeSourcePin {
                    entry_id: pin.entry_id,
                    version: pin.version,
                    digest: pin.digest,
                })
                .collect();
            resolve(
                mind.start_production_pins(&RuntimeProductionPinsStart {
                    run_id: run_id.clone(),
                    sources,
                    source_note: input.source_note,
                })
                .await,
            )?;
        }
        _ => {
            return Err(invalid_input(
                "INGEST_SELECTION_INVALID",
                "exactly one of `import` or `sources` starts a run",
            ));
        }
    }
    let step = resolve(mind.ingest_step(&run_id).await)?;
    Ok(IngestStep::of(step))
}

/// One source an ordered start names: an admitted document, its pinned version and the full
/// digest of that version's bytes. A pin conveys no authority.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct SourcePin {
    /// The document gate's reserved id.
    pub entry_id: String,
    /// The pinned version the run reads.
    pub version: u64,
    /// The lowercase BLAKE3 of that version's exact bytes.
    pub digest: String,
}

/// What one start asks for: a run id, exactly one of a fresh import's public identity or an
/// ordered selection of admitted sources, and the batch's optional note.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct StartIngestRequest {
    /// The caller-chosen run id the journal files the run under.
    pub run_id: String,
    /// The result a fresh import answered; its request identity and ordered documents start the
    /// run. Never together with `sources`.
    pub import: Option<DocumentImportResult>,
    /// An ordered selection of already-admitted sources, present documents and fresh ones alike.
    /// Never together with `import`.
    pub sources: Option<Vec<SourcePin>>,
    /// One descriptive line about where the batch came from, at most 500 characters.
    pub source_note: Option<String>,
}

/// One role a host answers for a production run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum IngestRole {
    /// The view's access decision for one document.
    #[prop(rename = "access")]
    Access,
    /// The durable claims one document chunk states.
    #[prop(rename = "extractor")]
    Extractor,
    /// The reviewer's decisions on one chunk's claims.
    #[prop(rename = "reviewer")]
    Reviewer,
    /// The view's judgments over the items of a batch.
    #[prop(rename = "synthesis")]
    Synthesis,
}

/// One role call the host answers: the stable call identity, the document it reads, the fixed
/// prompt and closed output schema, and the bounded payload.
#[derive(Debug, Clone, JsObject)]
pub struct RoleRequest {
    /// The stable call identity an answer names.
    pub call_id: String,
    /// The document a document leg belongs to; null only for a judgment batch.
    pub document_id: Option<String>,
    /// The role the answer is for.
    pub role: IngestRole,
    /// The fixed system prompt the host sends verbatim.
    pub system_prompt: String,
    /// The closed schema the host checks the reply against.
    pub output_schema: JsonValue,
    /// The bounded payload, an ordinary JSON object the host sends.
    pub payload: String,
}

/// What a run's continuation answers: one role call or its finished status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum IngestStepKind {
    /// One role call is waiting for the host's answer.
    #[prop(rename = "needs")]
    Needs,
    /// The run has no call left and answers its status.
    #[prop(rename = "finished")]
    Finished,
}

/// The next thing a run needs, as the host reads it.
#[derive(Debug, Clone, JsObject)]
pub struct IngestStep {
    /// Whether this step needs a reply or carries the finished status.
    pub kind: IngestStepKind,
    /// The call to answer, present only for a `needs` step.
    #[prop(skip_none)]
    pub request: Option<RoleRequest>,
    /// The finished run's status, present only for a `finished` step.
    #[prop(skip_none)]
    pub status: Option<IngestStatusView>,
}

/// What one host answer says about the call it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum RoleReplyKind {
    /// The role's output, as the closed schema admits it.
    #[prop(rename = "output")]
    Output,
    /// The role failed; no checkpoint is written and the call is asked again.
    #[prop(rename = "failed")]
    Failed,
}

/// One host answer to a [`RoleRequest`]: exactly one of an output value or a failure detail.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct RoleReply {
    /// Whether this answer carries an output or a failure.
    pub kind: RoleReplyKind,
    /// The role's output, present only for an `output` reply.
    pub value: Option<JsonValue>,
    /// Why the role failed, present only for a `failed` reply.
    pub detail: Option<String>,
}

/// One role answer to checkpoint under the call it names.
#[derive(Debug, Clone, JsObject)]
#[prop(exact)]
pub struct IngestAnswerInput {
    /// The run the answer belongs to.
    pub run_id: String,
    /// The call id this answer replies to, exactly as the step named it.
    pub call_id: String,
    /// The host's answer to that call.
    pub reply: RoleReply,
}

/// One document's progress as the caller reads it.
#[derive(Debug, Clone, JsObject)]
pub struct DocumentProgress {
    /// The document's gate id.
    pub document_id: String,
    /// The pinned version the run reads.
    pub version: u64,
    /// The document's display path, when it declared one.
    pub path: Option<String>,
    /// The document's settled, pending, uncertain, empty or failed outcome.
    pub state: DocumentProgressState,
}

/// The five document outcomes the contract names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PropEnum)]
pub enum DocumentProgressState {
    /// Every chunk committed or rejected, nothing left to retry.
    #[prop(rename = "settled")]
    Settled,
    /// The run has not finished this document.
    #[prop(rename = "pending")]
    Pending,
    /// A role or settlement answer is not confirmed.
    #[prop(rename = "uncertain")]
    Uncertain,
    /// The document was read and nothing under this perspective supports anything.
    #[prop(rename = "nothing_to_infer")]
    NothingToInfer,
    /// The document ended without a usable result.
    #[prop(rename = "failed")]
    Failed,
}

/// One run's progress, documents and counts.
#[derive(Debug, Clone, JsObject)]
pub struct IngestStatusView {
    /// The run id the status answers for.
    pub run_id: String,
    /// The journaled run state.
    pub state: String,
    /// Each document's progress, in run order.
    pub documents: Vec<DocumentProgress>,
    /// How many documents the run pins.
    pub total_documents: u32,
    /// How many of them are settled.
    pub settled_documents: u32,
}

/// One run as the caller-scoped listing answers it.
#[derive(Debug, Clone, JsObject)]
pub struct IngestRunSummary {
    /// The run id.
    pub run_id: String,
    /// Its journaled state.
    pub state: String,
    /// The methodology the run was journaled under.
    pub methodology: String,
    /// The profile digest the run pins, absent for an older run.
    pub profile_digest: Option<String>,
    /// How many documents it pins.
    pub total_documents: u32,
    /// How many of them are settled.
    pub settled_documents: u32,
}

/// The artifacts one run contributed.
#[derive(Debug, Clone, JsObject)]
pub struct RunContributions {
    /// The run the contributions belong to.
    pub run_id: String,
    /// The settled Memory record ids.
    pub memory_record_ids: Vec<String>,
    /// The settled Knowledge entry ids.
    pub knowledge_entry_ids: Vec<String>,
    /// The carrier positions of the judgment records it appended.
    pub cognition_append_seqs: Vec<u64>,
    /// The carrier positions of the judgment records it revised.
    pub revised_cognition_append_seqs: Vec<u64>,
}

impl IngestRole {
    /// The boundary spelling of one authority role.
    fn of(role: RuntimeIngestRole) -> Self {
        match role {
            RuntimeIngestRole::Access => Self::Access,
            RuntimeIngestRole::Extractor => Self::Extractor,
            RuntimeIngestRole::Reviewer => Self::Reviewer,
            RuntimeIngestRole::Synthesis => Self::Synthesis,
        }
    }
}

impl RoleRequest {
    /// The boundary shape of one authority role call.
    fn of(request: RuntimeRoleRequest) -> Self {
        Self {
            call_id: request.call_id,
            document_id: request.document_id,
            role: IngestRole::of(request.role),
            system_prompt: request.system_prompt,
            output_schema: request.output_schema,
            payload: request.payload,
        }
    }
}

impl IngestStep {
    /// The boundary shape of one continuation answer.
    fn of(step: RuntimeIngestStep) -> Self {
        match step {
            RuntimeIngestStep::Needs(request) => Self {
                kind: IngestStepKind::Needs,
                request: Some(RoleRequest::of(request)),
                status: None,
            },
            RuntimeIngestStep::Finished(status) => Self {
                kind: IngestStepKind::Finished,
                request: None,
                status: Some(IngestStatusView::of(status)),
            },
        }
    }
}

impl RoleReply {
    /// The authority's own answer, refusing a reply that does not carry the one member its kind
    /// names.
    fn into_reply(self) -> Result<RuntimeRoleReply, JsError> {
        match self.kind {
            RoleReplyKind::Output => match (self.value, self.detail) {
                (Some(value), None) => Ok(RuntimeRoleReply::Output(value)),
                _ => Err(invalid_input(
                    "ROLE_REPLY_INVALID",
                    "an `output` reply carries exactly one `value` and no `detail`",
                )),
            },
            RoleReplyKind::Failed => match (self.value, self.detail) {
                (None, Some(detail)) => Ok(RuntimeRoleReply::Failed(detail)),
                _ => Err(invalid_input(
                    "ROLE_REPLY_INVALID",
                    "a `failed` reply carries exactly one `detail` and no `value`",
                )),
            },
        }
    }
}

impl DocumentProgress {
    /// The boundary shape of one document's progress.
    fn of(progress: RuntimeDocumentProgress) -> Self {
        Self {
            document_id: progress.document_id,
            version: progress.version,
            path: progress.path,
            state: match progress.state {
                RuntimeDocumentProgressState::Settled => DocumentProgressState::Settled,
                RuntimeDocumentProgressState::Pending => DocumentProgressState::Pending,
                RuntimeDocumentProgressState::Uncertain => DocumentProgressState::Uncertain,
                RuntimeDocumentProgressState::NothingToInfer => {
                    DocumentProgressState::NothingToInfer
                }
                RuntimeDocumentProgressState::Failed => DocumentProgressState::Failed,
            },
        }
    }
}

impl IngestStatusView {
    /// The boundary shape of one run's status.
    fn of(view: RuntimeIngestStatusView) -> Self {
        Self {
            run_id: view.run_id,
            state: view.state,
            documents: view
                .documents
                .into_iter()
                .map(DocumentProgress::of)
                .collect(),
            total_documents: view.total_documents,
            settled_documents: view.settled_documents,
        }
    }
}

impl IngestRunSummary {
    /// The boundary shape of one listed run.
    fn of(summary: RuntimeIngestRunSummary) -> Self {
        Self {
            run_id: summary.run_id,
            state: summary.state,
            methodology: summary.methodology,
            profile_digest: summary.profile_digest,
            total_documents: summary.total_documents,
            settled_documents: summary.settled_documents,
        }
    }
}

impl RunContributions {
    /// The boundary shape of one run's contributions.
    fn of(contributions: RuntimeRunContributions) -> Self {
        Self {
            run_id: contributions.run_id,
            memory_record_ids: contributions.memory_record_ids,
            knowledge_entry_ids: contributions.knowledge_entry_ids,
            cognition_append_seqs: contributions.cognition_append_seqs,
            revised_cognition_append_seqs: contributions.revised_cognition_append_seqs,
        }
    }
}

/// The next role call one run needs, or its finished status.
pub(crate) async fn ingest_step(mind: &Mind, run_id: String) -> Result<IngestStep, JsError> {
    let step = resolve(mind.ingest_step(&run_id).await)?;
    Ok(IngestStep::of(step))
}

/// Checkpoints one role answer and answers the next step.
///
/// A reply that does not carry the one member its kind names is refused by this module before the
/// authority is asked; the same call id with the same reply replays, another reply is the
/// authority's `IDEMPOTENCY_CONFLICT`, and a failed reply writes no checkpoint.
pub(crate) async fn ingest_answer(
    mind: &Mind,
    input: IngestAnswerInput,
) -> Result<IngestStep, JsError> {
    let reply = input.reply.into_reply()?;
    let step = resolve(
        mind.ingest_answer(&input.run_id, &input.call_id, &reply)
            .await,
    )?;
    Ok(IngestStep::of(step))
}

/// One run's current progress, documents and counts.
pub(crate) async fn ingest_status(
    mind: &Mind,
    run_id: String,
) -> Result<IngestStatusView, JsError> {
    let view = resolve(mind.ingest_status_view(&run_id).await)?;
    Ok(IngestStatusView::of(view))
}

/// This caller's runs on this Mind, newest first with the unfinished run leading.
pub(crate) async fn list_ingest_runs(mind: &Mind) -> Result<Vec<IngestRunSummary>, JsError> {
    let runs = resolve(mind.list_ingest_runs().await)?;
    Ok(runs.into_iter().map(IngestRunSummary::of).collect())
}

/// One run's settled artifacts and the carrier positions of the judgments it wrote.
pub(crate) async fn run_contributions(
    mind: &Mind,
    run_id: String,
) -> Result<RunContributions, JsError> {
    let contributions = resolve(mind.run_contributions(&run_id).await)?;
    Ok(RunContributions::of(contributions))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_paths_follow_the_authority_contract() {
        for path in [
            "",
            "a:b.md",
            "1:notes.md",
            "C:/notes/plain.md",
            "/notes/plain.md",
            "\\\\server\\share\\plain.md",
            "notes\\plain.md",
            "../plain.md",
            "notes/../plain.md",
            "./plain.md",
            "notes//plain.md",
            "notes/",
            "notes/plain\0.md",
        ] {
            assert!(
                validate_path(path).is_err(),
                "the authority accepted path {path:?}"
            );
            let error = validate_path(path).expect_err("the authority refuses this path");
            let JsError::Fields(fields) = error else {
                panic!("the path refusal keeps its wire envelope");
            };
            assert_eq!(
                fields.field("code"),
                Some(&JsonValue::String("INVALID_INPUT".to_owned())),
                "path {path:?}"
            );
            let Some(JsonValue::Object(details)) = fields.field("details") else {
                panic!("the path refusal carries details");
            };
            assert_eq!(
                details.get("reason"),
                Some(&JsonValue::String("SOURCE_PATH_INVALID".to_owned())),
                "path {path:?}"
            );
        }
        for path in [
            "plain.md",
            "notes/station.md",
            "s3:key.txt",
            "资料/2024 年/会议纪要.md",
            &"a".repeat(1_024),
        ] {
            validate_path(path).unwrap_or_else(|error| panic!("path {path:?} is valid: {error:?}"));
        }
        assert!(validate_path(&"a".repeat(1_025)).is_err());
    }

    #[test]
    fn an_empty_source_path_is_refused_not_normalized_to_absence() {
        let error = validate_documents(&[SourceDocumentInput {
            bytes: "a note\n".to_owned(),
            path: Some(String::new()),
        }])
        .expect_err("an empty declared path is invalid");
        let JsError::Fields(fields) = error else {
            panic!("the document refusal keeps its wire envelope");
        };
        let Some(JsonValue::Object(details)) = fields.field("details") else {
            panic!("the document refusal carries details");
        };
        assert_eq!(
            details.get("reason"),
            Some(&JsonValue::String("SOURCE_PATH_INVALID".to_owned()))
        );
        validate_documents(&[SourceDocumentInput {
            bytes: "a note\n".to_owned(),
            path: None,
        }])
        .expect("an absent display path stays valid");
    }
}
