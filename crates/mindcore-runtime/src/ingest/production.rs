//! The `mindcore-perspective-v2` production run's start, reopen and caller-scoped discovery.
//!
//! This module is the internal half of the step driver Task 7 exposes as `startProduction`,
//! `ingestStep` and `listIngestRuns`. It makes no role call and settles nothing: it journals the
//! immutable manifest and the deterministic chunks over the caller's ordered source selection,
//! revalidates that journal after a reopen, and lists only the caller's own runs.
//!
//! The manifest is canonical over its ordered sources. The import branches resolve the real
//! admission receipt — from the full result or from the public identity a generated host holds —
//! and pin the versions it committed; the pins branch resolves the same ordered documents from the
//! Mind's stored versions, so the same ordered input yields the same manifest bytes whichever
//! branch a restarted host uses. A run therefore replays its journal identity instead of
//! journaling a second run, and a changed selection under one run id conflicts.
//!
//! Every refusal that is not the journal's own happens before the first row: the caller's live
//! grants, the saved profile, the space's freeze state, the handle's bound settlement policy and
//! every pin are checked first, so a refused start reads no source bytes into the run and writes
//! nothing. This driver settles claims and judgments without asking a policy hook, so it journals
//! no settlement policy: a supplied descriptor and a handle that binds one are both refused
//! instead of being recorded and then bypassed.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use mindcore_base::ids::SpaceId;
use mindcore_base::ir::MemoryRepository;
use mindcore_sqlite::ingest::{
    self, IngestChunk, IngestRun, StartOutcome, PERSPECTIVE_METHODOLOGY_VERSION,
};
use mindcore_sqlite::minds::MindProfile;
use mindcore_sqlite::{SqliteMemoryRepository, TransactionGuard};
use spoke_operations::{jcs_sha256_hex, spoke_reject, SpokeRejectCode, SpokeResult};

use super::{
    chunk_sources, internal, invalid, receipt_covers, run_not_found, validate_run_id,
    DocumentImportResult, IngestSource, PolicyDescriptor, VerifiedSource, CHUNK_VERSION,
    PRODUCTION_CHUNK_VERSION,
};
use crate::Mind;

/// The most characters one batch note may carry. The note is journaled once and rendered into
/// every payload, so it is bounded before it can enter either.
pub(crate) const MAX_SOURCE_NOTE_CHARS: usize = 500;

/// `details.reason` of the refusal a Mind whose profile was never saved answers.
pub(crate) const PROFILE_ABSENT: &str = "PROFILE_ABSENT";

/// One source the caller selected, already authorized and read at an exact document version.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProductionPin<'a> {
    pub document_id: &'a str,
    pub version: u64,
    pub digest: &'a str,
}

/// The ordered source selection a run starts from: the import result that committed exactly these
/// documents, the public identity that result carries as a generated host holds it, or the same
/// ordered documents as pins after a reopen.
#[derive(Clone, Copy, Debug)]
pub(crate) enum ProductionSources<'a> {
    Import(&'a DocumentImportResult),
    ImportIdentity {
        request_id: &'a str,
        request_digest: &'a str,
        pins: &'a [ProductionPin<'a>],
    },
    Pins(&'a [ProductionPin<'a>]),
}

/// One internal start request. The host's `startProduction` resolves its own DTO into this. This
/// driver enforces no settlement policy, so it records none: a supplied descriptor is refused
/// before the journal, and so is any handle that binds one.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StartProduction<'a> {
    pub run_id: &'a str,
    pub sources: ProductionSources<'a>,
    pub source_note: Option<&'a str>,
    pub settlement_policy: Option<&'a PolicyDescriptor>,
}

/// The immutable manifest one production run journals. It names the methodology, the saved
/// profile and its subject, the batch note, the settlement policy a historical row recorded (this
/// build journals none, and recovery refuses a row that carries one), the chunking scheme and the
/// exact ordered source versions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProductionManifest {
    pub methodology_version: String,
    pub profile_digest: String,
    pub subject_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settlement_policy: Option<PolicyDescriptor>,
    pub chunk_version: String,
    pub sources: Vec<IngestSource>,
}

/// One started or recovered run: what the driver needs to continue it and nothing a provider
/// answered. `chunks` are the journal's own rows in ordinal order and `report` is the journal's
/// persisted terminal report, when the run wrote one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProductionRun {
    pub run_id: String,
    pub state: String,
    pub manifest: ProductionManifest,
    pub profile: MindProfile,
    pub chunks: Vec<IngestChunk>,
    pub report: Option<Value>,
}

/// One run as the caller-scoped, bounded discovery answers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProductionRunSummary {
    pub run_id: String,
    pub state: String,
    /// The run's own methodology, decoded leniently so a stored v1 run keeps listing.
    pub methodology: String,
    /// The saved profile a production run pinned; absent on a v1 run and older manifests.
    pub profile_digest: Option<String>,
    pub total_documents: u32,
    pub settled_documents: u32,
}

impl Mind {
    /// Start one production run over the caller's ordered source selection.
    ///
    /// The caller's live grants, the saved profile, the space's freeze state, the handle's bound
    /// settlement policy and every pin are checked before the journal write. A fresh run observes
    /// the freeze gate; a replay of an already journaled run answers its row without one, exactly
    /// as a profile replay does. A run id already journaled under another manifest is the
    /// journal's own `IDEMPOTENCY_CONFLICT` and writes nothing.
    ///
    /// A replay adopts the partition strategy the journaled row recorded, once that row is
    /// validated against this build: a caller retrying an admitted run with the same ordered
    /// selection and note answers that run even after fresh runs partition differently. Every
    /// other difference still conflicts, and a row this build cannot decode or serve answers its
    /// own refusal. The v1 contract owns its own run ids, so its rows keep answering conflicts.
    pub(crate) async fn start_production_run(
        &self,
        request: &StartProduction<'_>,
    ) -> SpokeResult<ProductionRun> {
        let (port, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = validate_run_id(request.run_id) {
            return SpokeResult::Reject(reject);
        }
        if let Some(note) = request.source_note {
            if note.chars().count() > MAX_SOURCE_NOTE_CHARS {
                return invalid(format!(
                    "the source note carries more than the {MAX_SOURCE_NOTE_CHARS} characters a \
                     run journals"
                ));
            }
        }
        let profile = match production_profile(&authority, &self.row().id).await {
            SpokeResult::Ok(profile) => profile,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let policy = match self.production_policy(request.settlement_policy) {
            SpokeResult::Ok(policy) => policy,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // The replay probe precedes the freeze gate: a frozen Mind still answers an old run id,
        // and a fresh run reads no source pin before the gate has admitted it.
        let existing = match ingest::status(
            &authority.connection,
            scope.scope_id.as_str(),
            &requester,
            request.run_id,
        )
        .await
        {
            SpokeResult::Ok(existing) => existing,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if existing.is_none() {
            if let SpokeResult::Reject(reject) =
                production_open(&authority, scope.scope_id.as_str()).await
            {
                return SpokeResult::Reject(reject);
            }
        }
        let sources = match self
            .production_sources(&port, &scope, &request.sources)
            .await
        {
            SpokeResult::Ok(sources) => sources,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        // A replay answers the journal's own partition: the persisted, validated scheme decides
        // how this selection is cut, so a newer fresh rule alone never turns an old run id into a
        // conflict. A row this build cannot decode or serve keeps its own refusal instead of being
        // masked as one, while a v1 row owns the id and answers the conflict.
        let chunk_version = match existing.as_ref() {
            Some(run) => {
                if v1_run(&run.manifest) {
                    return conflict(run.run_id.as_str());
                }
                match production_manifest(run.manifest.clone()) {
                    SpokeResult::Ok(journaled) => journaled.chunk_version,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            None => PRODUCTION_CHUNK_VERSION.to_owned(),
        };
        let manifest = ProductionManifest {
            methodology_version: PERSPECTIVE_METHODOLOGY_VERSION.to_owned(),
            profile_digest: profile.digest.clone(),
            subject_id: profile.subject_id.clone(),
            source_note: request.source_note.map(str::to_owned),
            settlement_policy: policy,
            chunk_version,
            sources: sources
                .iter()
                .map(|source| IngestSource {
                    document_id: source.document_id.clone(),
                    version: source.version,
                    digest: source.digest.clone(),
                })
                .collect(),
        };
        let manifest_value = match serde_json::to_value(&manifest) {
            Ok(value) => value,
            Err(_) => return internal("the production manifest is not representable"),
        };
        let manifest_digest = match jcs_sha256_hex(&manifest_value) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let Some(run) = existing {
            return production_replay(run, &manifest, manifest_digest, &sources, profile);
        }
        let chunks = match chunk_sources(&sources, PRODUCTION_CHUNK_VERSION) {
            SpokeResult::Ok(chunks) => chunks,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let outcome = ingest::start_exclusive(
            &authority.connection,
            scope.scope_id.as_str(),
            &requester,
            request.run_id,
            &manifest_value,
            &manifest_digest,
            chunks,
        )
        .await;
        match outcome {
            SpokeResult::Ok(StartOutcome::Created(run)) => production_run(run, manifest, profile),
            SpokeResult::Ok(StartOutcome::Existing(run)) => {
                production_replay(run, &manifest, manifest_digest, &sources, profile)
            }
            SpokeResult::Ok(StartOutcome::Conflict) => conflict(request.run_id),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// Load one journaled production run after a reopen, revalidated against the current store.
    ///
    /// The caller's live grants are read first, then the run keyed by this caller: another
    /// requester's id answers the same not-found an unseen id does. The journaled manifest must
    /// match its stored digest, the saved profile must still be the one it pinned, neither the
    /// handle nor the row may bind a settlement policy this driver cannot enforce, every pin must
    /// still resolve to the same version and bytes, and every chunk must still cut from those
    /// bytes. The driver then continues from the journal, never from a re-derived request.
    pub(crate) async fn recover_production(&self, run_id: &str) -> SpokeResult<ProductionRun> {
        let (_, authority, requester, scope) = match self.ingest_authority().await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) = validate_run_id(run_id) {
            return SpokeResult::Reject(reject);
        }
        let run = match ingest::status(
            &authority.connection,
            scope.scope_id.as_str(),
            &requester,
            run_id,
        )
        .await
        {
            SpokeResult::Ok(run) => run,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let Some(run) = run else {
            return run_not_found(run_id);
        };
        let journaled = match jcs_sha256_hex(&run.manifest) {
            SpokeResult::Ok(digest) => digest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if journaled != run.manifest_digest {
            return internal("the journaled production manifest does not match its digest");
        }
        let manifest = match production_manifest(run.manifest.clone()) {
            SpokeResult::Ok(manifest) => manifest,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let profile = match production_profile(&authority, &self.row().id).await {
            SpokeResult::Ok(profile) => profile,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if manifest.profile_digest != profile.digest || manifest.subject_id != profile.subject_id {
            return invalid(format!(
                "run {run_id} pins a profile that is not this Mind's saved profile"
            ));
        }
        if let Some(bound) = self
            .ingest_providers()
            .map(|providers| &providers.policy.descriptor)
        {
            return invalid(format!(
                "this driver cannot enforce the settlement policy {} this handle binds",
                bound.policy_id
            ));
        }
        // A row recording a policy was journaled for a hook this driver never asks. Continuing it
        // would settle behind that restriction, and dropping the descriptor to keep the run
        // recoverable would rewrite the run's identity, so the recovery is refused instead.
        if manifest.settlement_policy.is_some() {
            return invalid(format!(
                "run {run_id} records a settlement policy this driver cannot enforce"
            ));
        }
        let pinned = match self.production_pins(&manifest).await {
            SpokeResult::Ok(pinned) => pinned,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        if let SpokeResult::Reject(reject) =
            verify_chunks(&run.chunks, &pinned, &manifest.chunk_version)
        {
            return SpokeResult::Reject(reject);
        }
        SpokeResult::Ok(ProductionRun {
            run_id: run.run_id,
            state: run.state,
            manifest,
            profile,
            chunks: run.chunks,
            report: run.report,
        })
    }

    /// This caller's runs on this Mind, bounded and scoped exactly as the journal lists them: the
    /// unfinished production run comes first under mixed v1 pressure, every other run follows
    /// newest first, and another requester's runs are never among them. Each manifest is decoded
    /// leniently, so a stored v1 run lists with its own methodology and no profile digest instead
    /// of failing the whole listing.
    pub(crate) async fn production_runs(&self) -> SpokeResult<Vec<ProductionRunSummary>> {
        let Some(port) = self.knowledge_port() else {
            return super::refuse();
        };
        let scope = match self.authenticated_scope() {
            SpokeResult::Ok(scope) => scope,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let (authority, requester) = match port.read_context(&scope).await {
            SpokeResult::Ok(context) => context,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let runs = match ingest::runs(
            &authority.connection,
            scope.scope_id.as_str(),
            &requester,
            PERSPECTIVE_METHODOLOGY_VERSION,
        )
        .await
        {
            SpokeResult::Ok(runs) => runs,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(
            runs.into_iter()
                .map(|run| ProductionRunSummary {
                    methodology: run
                        .manifest
                        .get("methodology_version")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    profile_digest: run
                        .manifest
                        .get("profile_digest")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    run_id: run.run_id,
                    state: run.state,
                    total_documents: run.total_documents,
                    settled_documents: run.settled_documents,
                })
                .collect(),
        )
    }

    /// This run's settlement policy: none.
    ///
    /// `mindcore-perspective-v2` settles claims and judgments without a `PolicyHook`, so no
    /// descriptor here is enforceable and a run that journaled one would be settled behind it. A
    /// supplied descriptor and a hook this handle binds are therefore both refused before the
    /// first row, whatever their declared mode: an explicit host restriction is never silently
    /// bypassed.
    fn production_policy(
        &self,
        supplied: Option<&PolicyDescriptor>,
    ) -> SpokeResult<Option<PolicyDescriptor>> {
        if let Some(bound) = self
            .ingest_providers()
            .map(|providers| &providers.policy.descriptor)
        {
            return invalid(format!(
                "this driver cannot enforce the settlement policy {} this handle binds",
                bound.policy_id
            ));
        }
        match supplied {
            Some(_) => invalid(
                "this handle binds no settlement policy, so it cannot enforce the requested one",
            ),
            None => SpokeResult::Ok(None),
        }
    }

    /// The ordered sources, each resolved to a version whose bytes hash to the selected digest.
    ///
    /// The import branch keeps the gate's own receipt resolution: the receipt must commit exactly
    /// these documents, in this order, and each is read back at its pinned version. The pins
    /// branch takes no receipt at all: every pin must resolve through the caller's own admission
    /// to a visible committed version of this Mind, and the full digest is compared, never a
    /// prefix. One document is pinned at one version, so two spans never read one document's
    /// bytes for the other's offsets.
    async fn production_sources(
        &self,
        port: &mindcore_spoke::MindKnowledgePort,
        scope: &spoke_schemas::Scope,
        selection: &ProductionSources<'_>,
    ) -> SpokeResult<Vec<VerifiedSource>> {
        let pins = match selection {
            ProductionSources::Import(import) => {
                return self.verified_sources(port, scope, import).await;
            }
            // The identity a generated host holds is not a receipt: the committed receipt is
            // resolved through the caller's own admission and must name exactly these ordered
            // documents before any pin is read.
            ProductionSources::ImportIdentity {
                request_id,
                request_digest,
                pins,
            } => {
                let receipt = match port
                    .write_receipt(scope, request_id, Some(*request_digest))
                    .await
                {
                    SpokeResult::Ok(receipt) => receipt,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if let SpokeResult::Reject(reject) = receipt_covers(
                    &receipt,
                    pins.iter().map(|pin| (pin.document_id, pin.version)),
                ) {
                    return SpokeResult::Reject(reject);
                }
                *pins
            }
            ProductionSources::Pins(pins) => *pins,
        };
        if pins.is_empty() {
            return invalid("a production run needs at least one source document");
        }
        let mut versions: BTreeMap<&str, u64> = BTreeMap::new();
        let mut sources = Vec::with_capacity(pins.len());
        for pin in pins {
            if pin.document_id.is_empty() {
                return invalid("a source pin names no document id");
            }
            if let Some(first) = versions.insert(pin.document_id, pin.version) {
                return if first == pin.version {
                    invalid(format!(
                        "the selection names document {} more than once",
                        pin.document_id
                    ))
                } else {
                    invalid(format!(
                        "the selection pins document {} at versions {first} and {}; a run pins \
                         one version per document",
                        pin.document_id, pin.version
                    ))
                };
            }
            let (version, bytes) = match self.pinned_source(pin.document_id, pin.version).await {
                SpokeResult::Ok(source) => source,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
            if version != pin.version || digest != pin.digest {
                return pin_refusal();
            }
            sources.push(VerifiedSource {
                document_id: pin.document_id.to_owned(),
                version,
                digest,
                bytes,
            });
        }
        SpokeResult::Ok(sources)
    }

    /// Every manifest source re-read through the caller's own admission and answered as its exact
    /// bytes, in manifest order. A source that no longer resolves, moved or was replaced under a
    /// different digest is a refusal: a resumed run never reads bytes its manifest did not pin.
    async fn production_pins(
        &self,
        manifest: &ProductionManifest,
    ) -> SpokeResult<Vec<VerifiedSource>> {
        let mut pinned = Vec::with_capacity(manifest.sources.len());
        for source in &manifest.sources {
            let (version, bytes) = match self
                .pinned_source(&source.document_id, source.version)
                .await
            {
                SpokeResult::Ok(source) => source,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
            if version != source.version || digest != source.digest {
                return pin_refusal();
            }
            pinned.push(VerifiedSource {
                document_id: source.document_id.clone(),
                version,
                digest,
                bytes,
            });
        }
        SpokeResult::Ok(pinned)
    }
}

/// The saved profile a production run binds, read live: a Mind without one has not finished its
/// setup, and the stored digest is re-verified by the registry read.
async fn production_profile(
    authority: &mindcore_sqlite::TenantDb,
    mind: &mindcore_base::ids::MindId,
) -> SpokeResult<MindProfile> {
    let mut lease = match authority.connection.acquire().await {
        Ok(lease) => lease,
        Err(error) => return internal(format!("the mind profile read could not begin: {error}")),
    };
    let profile = match mindcore_sqlite::minds::read_profile(&mut *lease, mind).await {
        SpokeResult::Ok(profile) => profile,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    match profile {
        Some(profile) => SpokeResult::Ok(profile),
        None => spoke_reject(
            SpokeRejectCode::InvalidInput,
            "this Mind has no saved profile for the perspective contract",
            json!({ "reason": PROFILE_ABSENT }).as_object().cloned(),
        ),
    }
}

/// The fresh-write gate: the space's live state is read before the run's first row, so a frozen
/// Mind takes no new run.
pub(super) async fn production_open(
    authority: &mindcore_sqlite::TenantDb,
    space_id: &str,
) -> SpokeResult<()> {
    let mut lease = match authority.connection.acquire().await {
        Ok(lease) => lease,
        Err(error) => return internal(format!("the space state read could not begin: {error}")),
    };
    let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN").await {
        Ok(transaction) => transaction,
        Err(error) => return internal(format!("the space state read could not begin: {error}")),
    };
    let space = SqliteMemoryRepository
        .space(&mut transaction, &SpaceId::new(space_id.to_owned()))
        .await;
    let _ = transaction.rollback().await;
    match space {
        Ok(Some(space)) if space.status == "frozen" => spoke_reject(
            SpokeRejectCode::SpaceFrozen,
            format!("space {space_id} is frozen; a perspective run starts only on a writable Mind"),
            None,
        ),
        Ok(Some(_)) => SpokeResult::Ok(()),
        Ok(None) | Err(_) => internal("the Mind's space could not be read"),
    }
}

/// Whether a journaled row is the v1 contract's: that driver owns its run ids, so this start
/// answers the journal's conflict for them rather than that row's schema error.
fn v1_run(value: &Value) -> bool {
    value
        .get("methodology_version")
        .and_then(Value::as_str)
        .is_some_and(|methodology| methodology == super::methodology::METHODOLOGY_VERSION)
}

/// The journaled run as its canonical manifest, refusing a methodology or chunking scheme this
/// build does not serve instead of reinterpreting another contract's bytes.
///
/// The error classes follow the cause: another methodology or chunking scheme is a foreign
/// contract the driver reports as `INVALID_INPUT`, while a row this build's own contract could
/// not have written — undecodable, nameless or pinning no sources — is a corrupt journal row and
/// answers `InternalError`.
fn production_manifest(value: Value) -> SpokeResult<ProductionManifest> {
    match value.get("methodology_version").and_then(Value::as_str) {
        Some(PERSPECTIVE_METHODOLOGY_VERSION) => {}
        Some(other) => {
            return invalid(format!(
                "run manifest methodology {other} is not served by this runtime"
            ))
        }
        None => return internal("the journaled production manifest names no methodology"),
    }
    let manifest: ProductionManifest = match serde_json::from_value(value) {
        Ok(manifest) => manifest,
        Err(_) => return internal("the journaled production manifest is not decodable"),
    };
    // A run reopens under the scheme it recorded: a fresh window scheme or the first-newline
    // strategy earlier builds journaled, never another rule over the same bytes.
    if manifest.chunk_version != CHUNK_VERSION && manifest.chunk_version != PRODUCTION_CHUNK_VERSION
    {
        return invalid(format!(
            "run manifest chunking {} is not served by this runtime",
            manifest.chunk_version
        ));
    }
    // This layer refuses to start a run over no sources, so a perspective manifest without one is
    // a corrupt journal row, not a run with no work and not a caller fault.
    if manifest.sources.is_empty() {
        return internal("the journaled production manifest pins no source documents");
    }
    SpokeResult::Ok(manifest)
}

/// One journaled run assembled for the driver, after the manifest and chunks were verified.
fn production_run(
    run: IngestRun,
    manifest: ProductionManifest,
    profile: MindProfile,
) -> SpokeResult<ProductionRun> {
    SpokeResult::Ok(ProductionRun {
        run_id: run.run_id,
        state: run.state,
        manifest,
        profile,
        chunks: run.chunks,
        report: run.report,
    })
}

/// A replay must be the same journal identity, not merely the same run id: a digest the journal
/// already holds is the same manifest and answers its own bytes; anything else conflicts.
fn production_replay(
    run: IngestRun,
    manifest: &ProductionManifest,
    manifest_digest: String,
    sources: &[VerifiedSource],
    profile: MindProfile,
) -> SpokeResult<ProductionRun> {
    if run.manifest_digest != manifest_digest {
        return conflict(run.run_id.as_str());
    }
    let journaled = match production_manifest(run.manifest.clone()) {
        SpokeResult::Ok(manifest) => manifest,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if &journaled != manifest || journaled.profile_digest != profile.digest {
        return internal("the journaled production run does not hold this request's manifest");
    }
    if let SpokeResult::Reject(reject) =
        verify_chunks(&run.chunks, sources, &journaled.chunk_version)
    {
        return SpokeResult::Reject(reject);
    }
    production_run(run, journaled, profile)
}

/// Every journaled chunk must be exactly the deterministic chunk its manifest's pinned bytes
/// produce. Regenerating the canonical list is what fails closed on an incomplete row: missing,
/// extra, reordered or rewritten chunks, an empty chunk list over a non-empty source and any
/// tampered identity all refuse instead of becoming a run with less work than it started with.
fn verify_chunks(
    journaled: &[IngestChunk],
    sources: &[VerifiedSource],
    chunk_version: &str,
) -> SpokeResult<()> {
    let expected = match chunk_sources(sources, chunk_version) {
        SpokeResult::Ok(expected) => expected,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if expected.len() != journaled.len() {
        return internal("the journaled run does not carry the chunks its manifest pins");
    }
    for (expected, journaled) in expected.iter().zip(journaled) {
        if expected.chunk_id != journaled.chunk_id
            || expected.document_id != journaled.document_id
            || expected.version != journaled.version
            || expected.ordinal != journaled.ordinal
            || expected.start != journaled.start
            || expected.end != journaled.end
            || expected.digest != journaled.digest
        {
            return internal("the journaled run's chunks do not match its pinned sources");
        }
    }
    SpokeResult::Ok(())
}

/// The fixed refusal of a pin that does not name this Mind's stored version and content.
fn pin_refusal<T>() -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "a selected source pin does not match this Mind's stored document version and digest",
        None,
    )
}

fn conflict<T>(run_id: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::IdempotencyConflict,
        format!("production run {run_id} is journaled under a different manifest"),
        None,
    )
}
