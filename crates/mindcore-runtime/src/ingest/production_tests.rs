//! The production start, reopen and discovery over a real tenant authority, a real Mind store and
//! the real document gate: an actual import and the same documents as ordered pins, a store
//! reopen, the one-open-run guard, the setup, freeze and policy refusals, forged and foreign pins,
//! and the caller-scoped bounded listing under mixed v1 pressure.

use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_spi::{
    PolicyDecision, PolicyHook, Reasoner, SettlementDraft, SpiError, StructuredReasonRequest,
};
use mindcore_sqlite::ingest as journal;
use mindcore_sqlite::{MindStore, TenantDb};
use serde_json::{json, Value};
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;
use tempfile::TempDir;

use crate::ingest::production::{
    ProductionManifest, ProductionPin, ProductionSources, StartProduction, MAX_SOURCE_NOTE_CHARS,
    PROFILE_ABSENT,
};
use crate::ingest::{
    chunk_sources, IngestChunk, IngestProviders, IngestSource, PolicyBinding, PolicyDescriptor,
    ProviderBinding, RoleBindingDescriptor, SourceDocumentInput, VerifiedSource, CHUNK_VERSION,
    PRODUCTION_CHUNK_VERSION,
};
use crate::minds::{self, CreateMind, ProfileInput};
use crate::{Mind, TenantAuthorities, TenantRepos};

use mindcore_sqlite::ingest::PERSPECTIVE_METHODOLOGY_VERSION;

const OWNER: &str = "caller_production";
const TENANT: &str = "acme";
const DOC_A: &str = "# A\n\n观测：华山松结实良好。\n";
const DOC_B: &str = "# B\n\n备忘：补给船 11 月 28 日到站。\n";
const DOC_C: &str = "A plain note with no metadata block.\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn reason(reject: &SpokeReject) -> Option<&str> {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(Value::as_str)
}

struct Fixture {
    _dir: TempDir,
    store: MindStore,
    authority: Arc<TenantDb>,
    repos: Arc<TenantRepos>,
    principal: Principal,
    caller: CallerId,
    mind: String,
    profile: Option<minds::MindProfile>,
    handle: Mind,
}

impl Fixture {
    async fn open() -> Self {
        Self::open_with_profile(true).await
    }

    async fn open_unprofiled() -> Self {
        Self::open_with_profile(false).await
    }

    async fn open_with_profile(save_profile: bool) -> Self {
        let dir = TempDir::new().expect("a temporary authority root");
        let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(crate::activation::activate(&authority.connection).await);
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the authority store");
        let caller = CallerId::new(OWNER);
        let created = ok(minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Production".to_owned()),
                owner: caller.clone(),
            },
        )
        .await);
        let profile = if save_profile {
            Some(ok(minds::save_profile(
                &store,
                &caller,
                &created.id,
                &input(),
            )
            .await))
        } else {
            None
        };
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        let handle =
            ok(
                Mind::open_authenticated(&store, principal.clone(), created.id.as_str(), &repos)
                    .await,
            );
        Fixture {
            _dir: dir,
            store,
            authority,
            repos,
            principal,
            caller,
            mind: created.id.as_str().to_owned(),
            profile,
            handle,
        }
    }

    async fn reopen(&self) -> Mind {
        ok(
            Mind::open_authenticated(&self.store, self.principal.clone(), &self.mind, &self.repos)
                .await,
        )
    }

    /// Reopen the same tenant with the collaborators a test binds; the run start itself never
    /// calls them, only the policy descriptor is read.
    async fn reopen_with(&self, providers: IngestProviders) -> Mind {
        ok(
            Mind::open_authenticated(&self.store, self.principal.clone(), &self.mind, &self.repos)
                .await,
        )
        .with_ingest_providers(providers)
    }

    fn saved(&self) -> &minds::MindProfile {
        self.profile.as_ref().expect("the fixture saved a profile")
    }

    async fn import(
        &self,
        batch: &str,
        documents: &[SourceDocumentInput],
    ) -> crate::ingest::DocumentImportResult {
        ok(self.handle.import_source_documents(batch, documents).await).result
    }

    async fn count(&self, table: &str) -> i64 {
        let sql = match table {
            "ingest_runs" => "SELECT COUNT(*) FROM ingest_runs WHERE space_id = ?",
            "ingest_chunks" => "SELECT COUNT(*) FROM ingest_chunks WHERE space_id = ?",
            other => panic!("the test counts no table named {other}"),
        };
        let mut lease = self
            .authority
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        sqlx::query_scalar(sql)
            .bind(&self.mind)
            .fetch_one(&mut *lease)
            .await
            .expect("the journal count")
    }

    /// A second authorized principal in the same Mind: the first live grant's coverage is copied,
    /// so only the requester key, never the grant, is what keeps the two callers apart.
    async fn peer(&self, peer: &str) -> Mind {
        let mut lease = self
            .authority
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             SELECT ?, space_id, subject_id, ?, capabilities_json, context_ids_json, \
                    shared_access, expires_at, revoked_at, revision, created_at \
             FROM memory_grants WHERE space_id = ? AND principal_id = ?",
        )
        .bind(format!("grt_{peer}"))
        .bind(peer)
        .bind(&self.mind)
        .bind(OWNER)
        .execute(&mut *lease)
        .await
        .expect("the peer's grant");
        drop(lease);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": peer,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the peer principal");
        ok(Mind::open_authenticated(&self.store, principal, &self.mind, &self.repos).await)
    }
}

fn input() -> ProfileInput {
    ProfileInput {
        name: "Wren".to_owned(),
        tags: vec!["林务".to_owned()],
        description: Some("the observing entity".to_owned()),
        aliases: vec!["小鹪".to_owned()],
    }
}

fn source(bytes: &str, path: &str) -> SourceDocumentInput {
    SourceDocumentInput {
        bytes: bytes.to_owned(),
        path: Some(path.to_owned()),
    }
}

fn pins(imported: &crate::ingest::DocumentImportResult) -> Vec<ProductionPin<'_>> {
    imported
        .documents
        .iter()
        .map(|document| ProductionPin {
            document_id: document.entry_id.as_str(),
            version: document.version,
            digest: document.digest.as_str(),
        })
        .collect()
}

fn start<'a>(
    run_id: &'a str,
    sources: ProductionSources<'a>,
    note: Option<&'a str>,
) -> StartProduction<'a> {
    StartProduction {
        run_id,
        sources,
        source_note: note,
        settlement_policy: None,
    }
}

struct UnusedReasoner;

#[async_trait::async_trait]
impl Reasoner for UnusedReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        Err(SpiError::ReasonerUnavailable)
    }
}

/// A hook that holds every settlement. The production driver never evaluates it, so a handle that
/// binds it must refuse the run instead of settling behind the host's restriction.
struct HoldingPolicy;

#[async_trait::async_trait]
impl PolicyHook for HoldingPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::RequireHumanReview {
            reason: "every settlement needs a human".to_owned(),
        })
    }
}

fn providers(policy: PolicyDescriptor) -> IngestProviders {
    let descriptor = RoleBindingDescriptor {
        binding_id: "production".to_owned(),
        implementation: "unused".to_owned(),
    };
    IngestProviders {
        extractor: ProviderBinding {
            descriptor: descriptor.clone(),
            reasoner: Arc::new(UnusedReasoner),
        },
        reviewer: ProviderBinding {
            descriptor,
            reasoner: Arc::new(UnusedReasoner),
        },
        policy: PolicyBinding {
            descriptor: policy,
            hook: Arc::new(HoldingPolicy),
        },
    }
}

/// One body's chunks under one scheme, cut exactly as the start would journal them.
fn chunks_of(document_id: &str, document: &str, chunk_version: &str) -> Vec<IngestChunk> {
    let sources = [VerifiedSource {
        document_id: document_id.to_owned(),
        version: 1,
        digest: blake3::hash(document.as_bytes()).to_hex().to_string(),
        bytes: document.to_owned(),
    }];
    ok(chunk_sources(&sources, chunk_version))
}

fn spans_of(chunks: &[IngestChunk]) -> Vec<(u64, u64)> {
    chunks
        .iter()
        .map(|chunk| (chunk.start, chunk.end))
        .collect()
}

/// The spans partition the body once, from its first byte to its last, at code-point boundaries.
fn assert_partition(document: &str, chunks: &[IngestChunk]) {
    let mut next = 0;
    for chunk in chunks {
        assert_eq!(chunk.start, next, "no gap and no overlap");
        assert!(chunk.end > chunk.start, "a span carries bytes");
        assert!(
            document.is_char_boundary(chunk.start as usize)
                && document.is_char_boundary(chunk.end as usize),
            "a span never splits a code point"
        );
        next = chunk.end;
    }
    assert_eq!(next, document.len() as u64);
}

fn ids(manifest: &ProductionManifest) -> Vec<(&str, u64, &str)> {
    manifest
        .sources
        .iter()
        .map(|source| {
            (
                source.document_id.as_str(),
                source.version,
                source.digest.as_str(),
            )
        })
        .collect()
}

/// One real import starts one run: the manifest binds the saved profile, the note and the exact
/// ordered versions, the chunks are journaled, a second identical call replays, and a cold reopen
/// recovers the same run without a second row.
#[tokio::test]
async fn a_real_import_starts_replays_and_survives_a_reopen() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.one", &[source(DOC_A, "a.md"), source(DOC_B, "b.md")])
        .await;
    let started = ok(fixture
        .handle
        .start_production_run(&start(
            "run.one",
            ProductionSources::Import(&imported),
            Some("October batch"),
        ))
        .await);
    assert_eq!(started.state, "declared");
    assert_eq!(
        started.manifest.methodology_version,
        PERSPECTIVE_METHODOLOGY_VERSION
    );
    assert_eq!(started.manifest.profile_digest, fixture.saved().digest);
    assert_eq!(started.manifest.subject_id, fixture.saved().subject_id);
    assert_eq!(
        started.manifest.source_note.as_deref(),
        Some("October batch")
    );
    assert_eq!(started.manifest.settlement_policy, None);
    assert_eq!(
        started.manifest.chunk_version, PRODUCTION_CHUNK_VERSION,
        "a fresh run fixes the window scheme, not the v1 first-newline split"
    );
    assert_eq!(
        ids(&started.manifest),
        imported
            .documents
            .iter()
            .map(|document| (
                document.entry_id.as_str(),
                document.version,
                document.digest.as_str()
            ))
            .collect::<Vec<_>>()
    );
    assert!(!started.chunks.is_empty(), "the run journals its chunks");
    assert!(started.report.is_none());
    assert_eq!(fixture.count("ingest_runs").await, 1);
    assert_eq!(
        fixture.count("ingest_chunks").await,
        started.chunks.len() as i64
    );

    let replayed = ok(fixture
        .handle
        .start_production_run(&start(
            "run.one",
            ProductionSources::Import(&imported),
            Some("October batch"),
        ))
        .await);
    assert_eq!(replayed.chunks, started.chunks);
    assert_eq!(fixture.count("ingest_runs").await, 1);

    // A changed note is another manifest under the same id: the journal's own conflict, no row.
    let conflict = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.one",
                ProductionSources::Import(&imported),
                Some("November batch"),
            ))
            .await,
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(fixture.count("ingest_runs").await, 1);

    let reopened = fixture.reopen().await;
    let recovered = ok(reopened.recover_production("run.one").await);
    assert_eq!(recovered.manifest, started.manifest);
    assert_eq!(recovered.chunks, started.chunks);
    assert_eq!(recovered.profile, *fixture.saved());
    let again = ok(reopened
        .start_production_run(&start(
            "run.one",
            ProductionSources::Import(&imported),
            Some("October batch"),
        ))
        .await);
    assert_eq!(again.run_id, "run.one");
    assert_eq!(fixture.count("ingest_runs").await, 1);
}

/// A fresh window keeps every adjacent line up to the byte target, so a short note is one citable
/// chunk; the v1 first-newline split keeps its own boundaries and identity over the same bytes.
#[test]
fn a_fresh_window_keeps_whole_lines_and_the_v1_split_is_unchanged() {
    // DOC_A is three short lines: one window, but one chunk per line under the v1 scheme.
    assert_eq!(
        spans_of(&chunks_of("doc.short", DOC_A, PRODUCTION_CHUNK_VERSION)),
        [(0, 39)]
    );
    let legacy = chunks_of("doc.short", DOC_A, CHUNK_VERSION);
    assert_eq!(spans_of(&legacy), [(0, 4), (4, 5), (5, 39)]);

    // The scheme is part of the chunk identity: one span, two strategies, two ids.
    let single = "# 记录\n";
    assert_ne!(
        chunks_of("doc.one", single, CHUNK_VERSION)[0].chunk_id,
        chunks_of("doc.one", single, PRODUCTION_CHUNK_VERSION)[0].chunk_id,
    );

    // The exact cap is one window, and one line past it ends the window at its last newline.
    let exact = "x".repeat(4096);
    assert_eq!(
        spans_of(&chunks_of("doc.cap", &exact, PRODUCTION_CHUNK_VERSION)),
        [(0, 4096)]
    );
    let over = format!("{}\n{}", "x".repeat(4095), "y".repeat(96));
    let capped = chunks_of("doc.cap", &over, PRODUCTION_CHUNK_VERSION);
    assert_eq!(spans_of(&capped), [(0, 4096), (4096, 4192)]);
    assert_partition(&over, &capped);

    // CRLF is kept byte for byte inside its window.
    let crlf = "甲\r\n乙\r\n";
    let kept = chunks_of("doc.crlf", crlf, PRODUCTION_CHUNK_VERSION);
    assert_eq!(spans_of(&kept), [(0, 10)]);
    assert_eq!(&crlf[kept[0].start as usize..kept[0].end as usize], crlf);

    // A line longer than a whole window is cut at the last code point boundary at or before it.
    let long = "中".repeat(2000);
    let cut = chunks_of("doc.long", &long, PRODUCTION_CHUNK_VERSION);
    assert_eq!(spans_of(&cut), [(0, 4095), (4095, 6000)]);
    assert_partition(&long, &cut);
}

/// A run journaled under the earlier first-newline strategy reopens under the scheme its manifest
/// recorded, with the spans and ids the journal already holds.
#[tokio::test]
async fn a_run_recorded_under_the_first_newline_strategy_reopens_under_it() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.legacy", &[source(DOC_A, "a.md")])
        .await;
    let document = &imported.documents[0];
    let legacy = chunks_of(&document.entry_id, DOC_A, CHUNK_VERSION);
    assert_eq!(spans_of(&legacy), [(0, 4), (4, 5), (5, 39)]);
    let manifest = manifest_over(&fixture, &imported);
    assert!(matches!(
        seed(&fixture, "run.legacy", &manifest, legacy.clone()).await,
        journal::StartOutcome::Created(_)
    ));

    let recovered = ok(fixture
        .reopen()
        .await
        .recover_production("run.legacy")
        .await);
    assert_eq!(recovered.manifest.chunk_version, CHUNK_VERSION);
    assert_eq!(recovered.chunks, legacy);
}

/// Every selected document's chunks under one scheme, in selection order and one running ordinal.
fn chunks_of_selection(
    documents: &[&str],
    imported: &crate::ingest::DocumentImportResult,
    chunk_version: &str,
) -> Vec<IngestChunk> {
    let sources: Vec<VerifiedSource> = documents
        .iter()
        .zip(&imported.documents)
        .map(|(bytes, document)| VerifiedSource {
            document_id: document.entry_id.clone(),
            version: document.version,
            digest: document.digest.clone(),
            bytes: (*bytes).to_owned(),
        })
        .collect();
    ok(chunk_sources(&sources, chunk_version))
}

/// A caller retrying an admitted run with the same ordered selection answers that run after a
/// newer fresh partition rule lands: the replay adopts the row's recorded, validated strategy for
/// all three source selections. Another note or selection under the same id still
/// conflicts, and a recorded strategy this build does not serve is never adopted.
#[tokio::test]
async fn an_older_admitted_run_replays_under_its_recorded_strategy() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import(
            "batch.replay.old",
            &[source(DOC_A, "a.md"), source(DOC_B, "b.md")],
        )
        .await;
    let legacy = chunks_of_selection(&[DOC_A, DOC_B], &imported, CHUNK_VERSION);
    assert_eq!(
        spans_of(&legacy),
        [(0, 4), (4, 5), (5, 39), (0, 4), (4, 5), (5, 47)],
        "the row is cut one line per chunk, document-local, as the earlier build journaled it"
    );
    let mut manifest = manifest_over(&fixture, &imported);
    manifest.source_note = Some("October batch".to_owned());
    assert_eq!(manifest.chunk_version, CHUNK_VERSION);
    assert!(matches!(
        seed(&fixture, "run.replay.old", &manifest, legacy.clone()).await,
        journal::StartOutcome::Created(_)
    ));

    // The receipt branch answers the admitted run and the bytes it recorded.
    let replayed = ok(fixture
        .handle
        .start_production_run(&start(
            "run.replay.old",
            ProductionSources::Import(&imported),
            Some("October batch"),
        ))
        .await);
    assert_eq!(replayed.run_id, "run.replay.old");
    assert_eq!(replayed.manifest, manifest);
    assert_eq!(replayed.chunks, legacy);
    assert_eq!(fixture.count("ingest_runs").await, 1);
    assert_eq!(
        fixture.count("ingest_chunks").await,
        legacy.len() as i64,
        "a replay rewrites no chunk"
    );

    // A reopened host holds the gate identity and ordered pins, not the full import result.
    let by_identity = ok(fixture
        .reopen()
        .await
        .start_production_run(&start(
            "run.replay.old",
            ProductionSources::ImportIdentity {
                request_id: &imported.request_id,
                request_digest: &imported.request_digest,
                pins: &pins(&imported),
            },
            Some("October batch"),
        ))
        .await);
    assert_eq!(by_identity, replayed);

    // The ordered-pins branch resolves the same selection to the same run.
    let by_pins = ok(fixture
        .handle
        .start_production_run(&start(
            "run.replay.old",
            ProductionSources::Pins(&pins(&imported)),
            Some("October batch"),
        ))
        .await);
    assert_eq!(by_pins.run_id, "run.replay.old");
    assert_eq!(by_pins.chunks, legacy);
    assert_eq!(fixture.count("ingest_runs").await, 1);

    // Adopting the recorded strategy never accepts another request under the same id.
    let changed_note = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.old",
                ProductionSources::Import(&imported),
                Some("November batch"),
            ))
            .await,
    );
    assert_eq!(changed_note.code, SpokeRejectCode::IdempotencyConflict);
    let other = fixture
        .import("batch.replay.other", &[source(DOC_C, "c.md")])
        .await;
    let changed_selection = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.old",
                ProductionSources::Import(&other),
                None,
            ))
            .await,
    );
    assert_eq!(changed_selection.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(fixture.count("ingest_runs").await, 1);
}

/// A recorded strategy this build does not serve answers its own refusal, never the journal's
/// conflict, and still writes nothing.
#[tokio::test]
async fn an_unsupported_recorded_strategy_answers_its_own_refusal() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.replay.bad", &[source(DOC_A, "a.md")])
        .await;
    let mut manifest = manifest_over(&fixture, &imported);
    manifest.chunk_version = "utf8-lines-v9".to_owned();
    assert!(matches!(
        seed(&fixture, "run.replay.bad", &manifest, Vec::new()).await,
        journal::StartOutcome::Created(_)
    ));
    let refusal = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.bad",
                ProductionSources::Import(&imported),
                None,
            ))
            .await,
    );
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InvalidInput,
        "{}",
        refusal.message
    );
    assert!(
        refusal.message.contains("is not served by this runtime"),
        "{} does not name the unserved scheme",
        refusal.message
    );
    assert_eq!(fixture.count("ingest_runs").await, 1);
    assert_eq!(fixture.count("ingest_chunks").await, 0);
}

/// A perspective row this build cannot decode answers its own corrupt-row refusal, never the
/// journal's conflict.
#[tokio::test]
async fn an_undecodable_recorded_row_answers_its_own_refusal() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.replay.corrupt", &[source(DOC_A, "a.md")])
        .await;
    let value = json!({
        "methodology_version": PERSPECTIVE_METHODOLOGY_VERSION,
        "sources": "not a list",
    });
    let digest = ok(jcs_sha256_hex(&value));
    assert!(matches!(
        ok(journal::start_exclusive(
            &fixture.authority.connection,
            &fixture.mind,
            OWNER,
            "run.replay.corrupt",
            &value,
            &digest,
            Vec::new(),
        )
        .await),
        journal::StartOutcome::Created(_)
    ));
    let refusal = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.corrupt",
                ProductionSources::Import(&imported),
                None,
            ))
            .await,
    );
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InternalError,
        "{}",
        refusal.message
    );
    assert!(
        refusal.message.contains("not decodable"),
        "{} does not name the corrupt row",
        refusal.message
    );
    assert_eq!(fixture.count("ingest_runs").await, 1);
    assert_eq!(fixture.count("ingest_chunks").await, 0);
}

/// A run id the v1 contract journaled stays a conflict for both start forms: that driver owns the
/// id, so this start never reinterprets its row or reports a schema error for it.
#[tokio::test]
async fn a_v1_run_id_collision_stays_a_conflict() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.replay.v1", &[source(DOC_A, "a.md")])
        .await;
    let v1 = json!({
        "request_id": "batch.replay.v1",
        "methodology_version": "mindcore-source-memory-v1",
        "sources": [{
            "document_id": imported.documents[0].entry_id,
            "version": imported.documents[0].version,
            "digest": imported.documents[0].digest,
        }],
    });
    let digest = ok(jcs_sha256_hex(&v1));
    ok(journal::start(
        &fixture.authority.connection,
        &fixture.mind,
        OWNER,
        "run.replay.v1",
        &v1,
        &digest,
        Vec::new(),
    )
    .await);

    let by_import = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.v1",
                ProductionSources::Import(&imported),
                None,
            ))
            .await,
    );
    assert_eq!(by_import.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(
        by_import.message,
        "production run run.replay.v1 is journaled under a different manifest"
    );
    let selected = pins(&imported);
    let by_pins = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.v1",
                ProductionSources::Pins(&selected),
                None,
            ))
            .await,
    );
    assert_eq!(by_pins.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(fixture.count("ingest_runs").await, 1);
    assert_eq!(fixture.count("ingest_chunks").await, 0);
}

/// A row of another production methodology this build does not serve answers its own refusal,
/// never the journal's conflict.
#[tokio::test]
async fn an_unserved_production_methodology_answers_its_own_refusal() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.replay.v3", &[source(DOC_A, "a.md")])
        .await;
    let v3 = json!({
        "methodology_version": "mindcore-perspective-v3",
        "sources": [],
    });
    let digest = ok(jcs_sha256_hex(&v3));
    ok(journal::start(
        &fixture.authority.connection,
        &fixture.mind,
        OWNER,
        "run.replay.v3",
        &v3,
        &digest,
        Vec::new(),
    )
    .await);
    let refusal = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.replay.v3",
                ProductionSources::Import(&imported),
                None,
            ))
            .await,
    );
    assert_eq!(
        refusal.code,
        SpokeRejectCode::InvalidInput,
        "{}",
        refusal.message
    );
    assert!(
        refusal
            .message
            .contains("mindcore-perspective-v3 is not served by this runtime"),
        "{} does not name the unserved methodology",
        refusal.message
    );
    assert_eq!(fixture.count("ingest_runs").await, 1);
    assert_eq!(fixture.count("ingest_chunks").await, 0);
}

/// The import and the ordered pins over the same documents build one canonical manifest, so a
/// host that restarted after the import resolves the same run identity; the order is part of it,
/// and a mixed selection of a present and a freshly imported document starts as one run and
/// replays after a reopen.
#[tokio::test]
async fn import_and_ordered_pins_build_one_canonical_manifest() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import(
            "batch.both",
            &[source(DOC_A, "a.md"), source(DOC_B, "b.md")],
        )
        .await;
    let by_import = ok(fixture
        .handle
        .start_production_run(&start(
            "run.import",
            ProductionSources::Import(&imported),
            None,
        ))
        .await);
    let selected = pins(&imported);
    // The import-form run closes before the same selection can start again under its own id: the
    // exclusive slot is one unfinished run per Mind.
    ok(journal::finish(
        &fixture.authority.connection,
        journal::RunKey {
            space_id: &fixture.mind,
            requester: OWNER,
            run_id: "run.import",
        },
        journal::STATE_COMPLETED,
        &json!({}),
    )
    .await);

    let reopened = fixture.reopen().await;
    let by_pins = ok(reopened
        .start_production_run(&start("run.pins", ProductionSources::Pins(&selected), None))
        .await);
    assert_eq!(by_pins.manifest, by_import.manifest);
    assert_eq!(
        serde_json::to_value(&by_pins.manifest).expect("a representable manifest"),
        serde_json::to_value(&by_import.manifest).expect("a representable manifest")
    );
    assert_eq!(
        ok(reopened
            .start_production_run(&start("run.pins", ProductionSources::Pins(&selected), None))
            .await)
        .chunks,
        by_pins.chunks,
        "the same ordered pins replay the same run"
    );
    let reversed = [selected[1], selected[0]];
    let conflict = refused(
        reopened
            .start_production_run(&start("run.pins", ProductionSources::Pins(&reversed), None))
            .await,
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(fixture.count("ingest_runs").await, 2);
    ok(journal::finish(
        &fixture.authority.connection,
        journal::RunKey {
            space_id: &fixture.mind,
            requester: OWNER,
            run_id: "run.pins",
        },
        journal::STATE_COMPLETED,
        &json!({}),
    )
    .await);

    // A mixed batch: DOC_C is imported now, DOC_A is already present, and both start as pins.
    let fresh = fixture.import("batch.c", &[source(DOC_C, "c.md")]).await;
    let mixed = [
        ProductionPin {
            document_id: imported.documents[0].entry_id.as_str(),
            version: imported.documents[0].version,
            digest: imported.documents[0].digest.as_str(),
        },
        ProductionPin {
            document_id: fresh.documents[0].entry_id.as_str(),
            version: fresh.documents[0].version,
            digest: fresh.documents[0].digest.as_str(),
        },
    ];
    let started = ok(reopened
        .start_production_run(&start("run.mixed", ProductionSources::Pins(&mixed), None))
        .await);
    assert_eq!(
        ids(&started.manifest)
            .into_iter()
            .map(|(id, _, _)| id.to_owned())
            .collect::<Vec<_>>(),
        vec![
            imported.documents[0].entry_id.clone(),
            fresh.documents[0].entry_id.clone(),
        ]
    );
    let recovered = ok(reopened.recover_production("run.mixed").await);
    assert_eq!(recovered.manifest, started.manifest);
    let replayed = ok(reopened
        .start_production_run(&start("run.mixed", ProductionSources::Pins(&mixed), None))
        .await);
    assert_eq!(replayed.chunks, started.chunks);
    assert_eq!(fixture.count("ingest_runs").await, 3);
}

/// A Mind without a saved profile answers the setup reason; a frozen Mind answers the freeze
/// refusal; both refuse a forged pin with the earlier guard's answer, never the pin's, so no
/// source read happened; and once writable the honest pin starts while the forged one is refused.
#[tokio::test]
async fn missing_setup_and_a_frozen_space_refuse_before_any_source_read() {
    let fixture = Fixture::open_unprofiled().await;
    let imported = fixture
        .import("batch.setup", &[source(DOC_A, "a.md")])
        .await;
    let document = &imported.documents[0];
    let forged = [ProductionPin {
        document_id: document.entry_id.as_str(),
        version: document.version,
        digest: "0000000000000000000000000000000000000000000000000000000000000000",
    }];
    let missing = refused(
        fixture
            .handle
            .start_production_run(&start("run.setup", ProductionSources::Pins(&forged), None))
            .await,
    );
    assert_eq!(missing.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&missing), Some(PROFILE_ABSENT));
    assert_eq!(fixture.count("ingest_runs").await, 0);
    assert_eq!(fixture.count("ingest_chunks").await, 0);

    ok(minds::save_profile(
        &fixture.store,
        &fixture.caller,
        &MindId::new(fixture.mind.as_str()),
        &input(),
    )
    .await);
    let mut lease = fixture
        .authority
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    sqlx::query("UPDATE memory_spaces SET status = 'frozen' WHERE space_id = ?")
        .bind(&fixture.mind)
        .execute(&mut *lease)
        .await
        .expect("freeze the space");
    drop(lease);
    let frozen = refused(
        fixture
            .handle
            .start_production_run(&start("run.frozen", ProductionSources::Pins(&forged), None))
            .await,
    );
    assert_eq!(frozen.code, SpokeRejectCode::SpaceFrozen);
    assert_eq!(fixture.count("ingest_runs").await, 0);
    assert_eq!(fixture.count("ingest_chunks").await, 0);

    let mut lease = fixture
        .authority
        .connection
        .acquire()
        .await
        .expect("the tenant's connection");
    sqlx::query("UPDATE memory_spaces SET status = 'active' WHERE space_id = ?")
        .bind(&fixture.mind)
        .execute(&mut *lease)
        .await
        .expect("unfreeze the space");
    drop(lease);
    let pin_refused = refused(
        fixture
            .handle
            .start_production_run(&start("run.open", ProductionSources::Pins(&forged), None))
            .await,
    );
    assert_eq!(pin_refused.code, SpokeRejectCode::InvalidInput);
    assert!(
        pin_refused.message.contains("pin"),
        "{} does not name the pin",
        pin_refused.message
    );
    assert_eq!(fixture.count("ingest_runs").await, 0);
    let honest = [ProductionPin {
        document_id: document.entry_id.as_str(),
        version: document.version,
        digest: document.digest.as_str(),
    }];
    let started = ok(fixture
        .handle
        .start_production_run(&start("run.open", ProductionSources::Pins(&honest), None))
        .await);
    assert_eq!(started.run_id, "run.open");
    assert_eq!(fixture.count("ingest_runs").await, 1);
}

/// A handle that binds a settlement policy is refused before the journal: this driver settles
/// without asking the policy hook, so recording the descriptor and settling anyway would silently
/// override the host's restriction. The refusal ignores the declared mode, so a permissive-looking
/// descriptor buys nothing. The same selection on an unbound handle starts, and only that run
/// recovers: the bound handle refuses the reopen exactly as it refused the start.
#[tokio::test]
async fn a_bound_settlement_policy_is_refused_instead_of_recorded_and_bypassed() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.policy", &[source(DOC_A, "a.md")])
        .await;
    let binding = PolicyDescriptor {
        policy_id: "policy.host".to_owned(),
        mode: "require_review".to_owned(),
    };
    let permissive = PolicyDescriptor {
        policy_id: "policy.default".to_owned(),
        mode: "auto_settle".to_owned(),
    };
    let restrictive = fixture.reopen_with(providers(binding.clone())).await;
    let auto = fixture.reopen_with(providers(permissive.clone())).await;
    for (handle, policy) in [(&restrictive, &binding), (&auto, &permissive)] {
        for supplied in [None, Some(&binding)] {
            let refused_start = refused(
                handle
                    .start_production_run(&StartProduction {
                        run_id: "run.policy",
                        sources: ProductionSources::Import(&imported),
                        source_note: None,
                        settlement_policy: supplied,
                    })
                    .await,
            );
            assert_eq!(refused_start.code, SpokeRejectCode::InvalidInput);
            assert!(
                refused_start
                    .message
                    .contains("cannot enforce the settlement policy"),
                "{} does not name the unenforceable policy",
                refused_start.message
            );
            assert!(
                refused_start.message.contains(policy.policy_id.as_str()),
                "{} does not name the bound policy",
                refused_start.message
            );
            assert_eq!(fixture.count("ingest_runs").await, 0);
        }
    }

    let started = ok(fixture
        .handle
        .start_production_run(&start(
            "run.policy",
            ProductionSources::Import(&imported),
            None,
        ))
        .await);
    assert_eq!(started.manifest.settlement_policy, None);
    assert_eq!(fixture.count("ingest_runs").await, 1);

    let recovery = refused(restrictive.recover_production("run.policy").await);
    assert_eq!(recovery.code, SpokeRejectCode::InvalidInput);
    assert!(
        recovery
            .message
            .contains("cannot enforce the settlement policy"),
        "{} does not name the unenforceable policy",
        recovery.message
    );
    let plain = fixture.reopen().await;
    let recovered = ok(plain.recover_production("run.policy").await);
    assert_eq!(recovered.manifest, started.manifest);
}

/// The canonical manifest this layer would journal for one import, so a test can seed a row that
/// did not come through the start.
fn manifest_over(
    fixture: &Fixture,
    imported: &crate::ingest::DocumentImportResult,
) -> ProductionManifest {
    ProductionManifest {
        methodology_version: PERSPECTIVE_METHODOLOGY_VERSION.to_owned(),
        profile_digest: fixture.saved().digest.clone(),
        subject_id: fixture.saved().subject_id.clone(),
        source_note: None,
        settlement_policy: None,
        chunk_version: CHUNK_VERSION.to_owned(),
        sources: imported
            .documents
            .iter()
            .map(|document| IngestSource {
                document_id: document.entry_id.clone(),
                version: document.version,
                digest: document.digest.clone(),
            })
            .collect(),
    }
}

/// Journal one perspective row exactly as the storage boundary would, bypassing this layer's
/// start so an incomplete row can be recovered.
async fn seed(
    fixture: &Fixture,
    run_id: &str,
    manifest: &ProductionManifest,
    chunks: Vec<IngestChunk>,
) -> journal::StartOutcome {
    let value = serde_json::to_value(manifest).expect("a representable manifest");
    let digest = ok(jcs_sha256_hex(&value));
    ok(journal::start_exclusive(
        &fixture.authority.connection,
        &fixture.mind,
        OWNER,
        run_id,
        &value,
        &digest,
        chunks,
    )
    .await)
}

/// An explicit policy needs a handle that binds one: on an unbound handle the start is refused
/// before the journal instead of journaling a policy recovery could never match, and the same
/// selection without a policy journals no policy and reopens unchanged.
#[tokio::test]
async fn an_explicit_policy_without_a_bound_handle_is_refused_before_the_journal() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.unbound", &[source(DOC_A, "a.md")])
        .await;
    let auto = PolicyDescriptor {
        policy_id: "policy.default".to_owned(),
        mode: "auto_settle".to_owned(),
    };
    let rejected = refused(
        fixture
            .handle
            .start_production_run(&StartProduction {
                run_id: "run.unbound",
                sources: ProductionSources::Import(&imported),
                source_note: None,
                settlement_policy: Some(&auto),
            })
            .await,
    );
    assert_eq!(rejected.code, SpokeRejectCode::InvalidInput);
    assert!(
        rejected.message.contains("binds no settlement policy"),
        "{} does not name the unbound handle",
        rejected.message
    );
    assert_eq!(fixture.count("ingest_runs").await, 0);

    let started = ok(fixture
        .handle
        .start_production_run(&start(
            "run.unbound",
            ProductionSources::Import(&imported),
            None,
        ))
        .await);
    assert_eq!(started.manifest.settlement_policy, None);
    let reopened = fixture.reopen().await;
    let recovered = ok(reopened.recover_production("run.unbound").await);
    assert_eq!(recovered.manifest, started.manifest);
    assert_eq!(fixture.count("ingest_runs").await, 1);

    // The mirror direction: a restart on a handle rebound with a policy must not adopt one the
    // run never bound, so recovery refuses on the unenforceable hook instead of changing the run's
    // effective policy.
    let rebound = fixture.reopen_with(providers(auto)).await;
    let rebound_refusal = refused(rebound.recover_production("run.unbound").await);
    assert_eq!(rebound_refusal.code, SpokeRejectCode::InvalidInput);
    assert!(
        rebound_refusal
            .message
            .contains("cannot enforce the settlement policy"),
        "{} does not name the unenforceable policy",
        rebound_refusal.message
    );
}

/// A row that recorded a settlement policy is never adopted by this build: the driver cannot
/// enforce the hook the descriptor names, so recovery refuses on an unbound handle and on a handle
/// binding that same policy, and the descriptor is never dropped to make the run recoverable.
#[tokio::test]
async fn a_recorded_settlement_policy_is_refused_rather_than_dropped() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.compatible", &[source(DOC_A, "a.md")])
        .await;
    let recorded = PolicyDescriptor {
        policy_id: "policy.host".to_owned(),
        mode: "require_review".to_owned(),
    };
    let mut manifest = manifest_over(&fixture, &imported);
    manifest.settlement_policy = Some(recorded.clone());
    assert!(matches!(
        seed(
            &fixture,
            "run.compatible",
            &manifest,
            chunks_of(
                imported.documents[0].entry_id.as_str(),
                DOC_A,
                CHUNK_VERSION,
            ),
        )
        .await,
        journal::StartOutcome::Created(_)
    ));
    assert_eq!(fixture.count("ingest_runs").await, 1);

    let plain = fixture.reopen().await;
    let unbound = refused(plain.recover_production("run.compatible").await);
    assert_eq!(unbound.code, SpokeRejectCode::InvalidInput);
    assert!(
        unbound.message.contains("records a settlement policy"),
        "{} does not name the recorded policy",
        unbound.message
    );

    let rebound = fixture.reopen_with(providers(recorded.clone())).await;
    let bound = refused(rebound.recover_production("run.compatible").await);
    assert_eq!(bound.code, SpokeRejectCode::InvalidInput);
    assert!(
        bound
            .message
            .contains("cannot enforce the settlement policy"),
        "{} does not name the unenforceable policy",
        bound.message
    );

    // A start that would journal the same descriptor is refused too, so no new row appears.
    let refused_start = refused(
        rebound
            .start_production_run(&StartProduction {
                run_id: "run.compatible",
                sources: ProductionSources::Import(&imported),
                source_note: None,
                settlement_policy: Some(&recorded),
            })
            .await,
    );
    assert_eq!(refused_start.code, SpokeRejectCode::InvalidInput);
    assert_eq!(fixture.count("ingest_runs").await, 1);
}

/// A journaled perspective row that does not carry the chunks its manifest pins, and one that
/// pins no sources at all, fail closed instead of loading as a run with less work.
#[tokio::test]
async fn an_incomplete_perspective_row_fails_closed() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.incomplete", &[source(DOC_A, "a.md")])
        .await;
    let complete = manifest_over(&fixture, &imported);
    assert!(matches!(
        seed(&fixture, "run.incomplete.chunks", &complete, Vec::new()).await,
        journal::StartOutcome::Created(_)
    ));
    let incomplete = refused(
        fixture
            .handle
            .recover_production("run.incomplete.chunks")
            .await,
    );
    assert_eq!(incomplete.code, SpokeRejectCode::InternalError);
    assert!(
        incomplete.message.contains("chunks"),
        "{} does not name the missing chunks",
        incomplete.message
    );

    ok(journal::finish(
        &fixture.authority.connection,
        journal::RunKey {
            space_id: &fixture.mind,
            requester: OWNER,
            run_id: "run.incomplete.chunks",
        },
        journal::STATE_FAILED,
        &json!({}),
    )
    .await);
    let mut sourceless = complete.clone();
    sourceless.sources.clear();
    assert!(matches!(
        seed(&fixture, "run.sourceless", &sourceless, Vec::new()).await,
        journal::StartOutcome::Created(_)
    ));
    let rejection = refused(fixture.handle.recover_production("run.sourceless").await);
    assert_eq!(rejection.code, SpokeRejectCode::InternalError);
    assert!(
        rejection.message.contains("pins no source"),
        "{} does not name the missing sources",
        rejection.message
    );
}

/// A forged digest, a version the document does not carry and another Mind's document are all
/// refused before the journal, and the same selection without the forgery still starts.
#[tokio::test]
async fn forged_and_foreign_pins_are_refused_and_write_nothing() {
    let fixture = Fixture::open().await;
    let imported = fixture.import("batch.pins", &[source(DOC_A, "a.md")]).await;
    let document = &imported.documents[0];

    let forged = [ProductionPin {
        document_id: document.entry_id.as_str(),
        version: document.version,
        digest: "1111111111111111111111111111111111111111111111111111111111111111",
    }];
    let digest_refusal = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.foreign",
                ProductionSources::Pins(&forged),
                None,
            ))
            .await,
    );
    assert_eq!(digest_refusal.code, SpokeRejectCode::InvalidInput);
    assert!(
        digest_refusal.message.contains("pin"),
        "{} does not name the pin",
        digest_refusal.message
    );
    let moved = [ProductionPin {
        document_id: document.entry_id.as_str(),
        version: document.version + 1,
        digest: document.digest.as_str(),
    }];
    assert_eq!(
        refused(
            fixture
                .handle
                .start_production_run(&start("run.foreign", ProductionSources::Pins(&moved), None))
                .await
        )
        .code,
        SpokeRejectCode::NotFound
    );
    assert_eq!(fixture.count("ingest_runs").await, 0);

    // A second Mind in the same store holds bytes of its own; this Mind's admission never
    // resolves them, so the pin answers the same not-found as an unseen document.
    let other = ok(minds::create(
        &fixture.store,
        &CreateMind {
            mind_id: Some(MindId::new("mind_other")),
            display_name: Some("Other".to_owned()),
            owner: fixture.caller.clone(),
        },
    )
    .await);
    let other_handle = ok(Mind::open_authenticated(
        &fixture.store,
        fixture.principal.clone(),
        other.id.as_str(),
        &fixture.repos,
    )
    .await);
    let elsewhere = ok(other_handle
        .import_source_documents("batch.other", &[source(DOC_C, "c.md")])
        .await)
    .result;
    let foreign_document = &elsewhere.documents[0];
    let foreign = [ProductionPin {
        document_id: foreign_document.entry_id.as_str(),
        version: foreign_document.version,
        digest: foreign_document.digest.as_str(),
    }];
    assert_eq!(
        refused(
            fixture
                .handle
                .start_production_run(&start(
                    "run.foreign",
                    ProductionSources::Pins(&foreign),
                    None
                ))
                .await
        )
        .code,
        SpokeRejectCode::NotFound
    );
    assert_eq!(fixture.count("ingest_runs").await, 0);

    let honest = [ProductionPin {
        document_id: document.entry_id.as_str(),
        version: document.version,
        digest: document.digest.as_str(),
    }];
    ok(fixture
        .handle
        .start_production_run(&start(
            "run.foreign",
            ProductionSources::Pins(&honest),
            None,
        ))
        .await);
    assert_eq!(fixture.count("ingest_runs").await, 1);
}

/// One unfinished run holds the slot, discovery lists only the caller's runs and keeps the
/// unfinished production run first under newer v1 pressure, a peer with the same coverage sees
/// none of them, and a reopen answers the same bounded list.
#[tokio::test]
async fn discovery_is_caller_scoped_bounded_and_keeps_the_unfinished_run_first() {
    let fixture = Fixture::open().await;
    let imported = fixture.import("batch.list", &[source(DOC_A, "a.md")]).await;
    let selected = pins(&imported);
    let started = ok(fixture
        .handle
        .start_production_run(&start("run.v2", ProductionSources::Pins(&selected), None))
        .await);
    let second = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.second",
                ProductionSources::Pins(&selected),
                None,
            ))
            .await,
    );
    assert_eq!(second.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&second), Some(journal::RUN_IN_PROGRESS));

    // Mixed v1 pressure: newer terminal v1 runs outnumber the listing bound.
    for index in 0..51 {
        let manifest = json!({
            "methodology_version": "mindcore-source-memory-v1",
            "sequence": index,
        });
        let digest = ok(jcs_sha256_hex(&manifest));
        let run_id = format!("run.v1.{index:02}");
        ok(journal::start(
            &fixture.authority.connection,
            &fixture.mind,
            OWNER,
            &run_id,
            &manifest,
            &digest,
            Vec::new(),
        )
        .await);
        ok(journal::finish(
            &fixture.authority.connection,
            journal::RunKey {
                space_id: &fixture.mind,
                requester: OWNER,
                run_id: &run_id,
            },
            journal::STATE_COMPLETED,
            &json!({}),
        )
        .await);
    }

    let listed = ok(fixture.handle.production_runs().await);
    assert_eq!(listed.len(), journal::RUN_LIST_LIMIT as usize);
    assert_eq!(listed[0].run_id, "run.v2");
    assert_eq!(listed[0].state, "declared");
    assert_eq!(listed[0].methodology, PERSPECTIVE_METHODOLOGY_VERSION);
    assert_eq!(
        listed[0].profile_digest.as_deref(),
        Some(fixture.saved().digest.as_str())
    );
    assert_eq!(
        listed[0].total_documents,
        started.manifest.sources.len() as u32
    );
    assert_eq!(listed[0].settled_documents, 0);
    let v1 = listed
        .iter()
        .find(|run| run.methodology == "mindcore-source-memory-v1")
        .expect("a stored v1 run still lists");
    assert_eq!(v1.profile_digest, None);

    let reopened = fixture.reopen().await;
    assert_eq!(ok(reopened.production_runs().await), listed);

    let peer = fixture.peer("caller_peer").await;
    assert!(
        ok(peer.production_runs().await).is_empty(),
        "another requester's listing is empty, not the owner's"
    );
    assert_eq!(
        refused(peer.recover_production("run.v2").await).code,
        SpokeRejectCode::NotFound
    );
    let recovered = ok(reopened.recover_production("run.v2").await);
    assert_eq!(recovered.manifest, started.manifest);

    // A terminal run releases the slot and a fresh run starts.
    ok(journal::finish(
        &fixture.authority.connection,
        journal::RunKey {
            space_id: &fixture.mind,
            requester: OWNER,
            run_id: "run.v2",
        },
        journal::STATE_COMPLETED,
        &json!({}),
    )
    .await);
    let after = ok(reopened
        .start_production_run(&start(
            "run.after",
            ProductionSources::Pins(&selected),
            None,
        ))
        .await);
    assert_eq!(after.run_id, "run.after");
    assert_eq!(
        ok(reopened.production_runs().await)[0].run_id,
        "run.after",
        "the newest unfinished production run leads"
    );
}

/// The note bound is one exact boundary: the five-hundredth multibyte character is accepted and
/// recorded verbatim, and the five hundred and first is refused before the journal. The
/// over-bound attempt is the first start on this Mind, so its refusal cannot be the exclusive-run
/// guard's; a later competing start under the open run shows that distinct refusal.
#[tokio::test]
async fn the_source_note_stops_at_its_character_bound() {
    let fixture = Fixture::open().await;
    let imported = fixture.import("batch.note", &[source(DOC_A, "a.md")]).await;

    // No run is open yet: the only refusal this start can meet is the note bound.
    let beyond = "字".repeat(MAX_SOURCE_NOTE_CHARS + 1);
    let refused_note = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.note.long",
                ProductionSources::Import(&imported),
                Some(&beyond),
            ))
            .await,
    );
    assert_eq!(refused_note.code, SpokeRejectCode::InvalidInput);
    assert!(
        refused_note.message.contains("source note"),
        "{} does not name the note bound",
        refused_note.message
    );
    assert_eq!(
        reason(&refused_note),
        None,
        "the note refusal is not the exclusive-run refusal"
    );
    assert_eq!(fixture.count("ingest_runs").await, 0);
    assert_eq!(fixture.count("ingest_chunks").await, 0);

    // The exact bound, in multibyte characters, is accepted and journaled as written.
    let at_bound = "字".repeat(MAX_SOURCE_NOTE_CHARS);
    let started = ok(fixture
        .handle
        .start_production_run(&start(
            "run.note",
            ProductionSources::Import(&imported),
            Some(&at_bound),
        ))
        .await);
    assert_eq!(
        started.manifest.source_note.as_deref(),
        Some(at_bound.as_str())
    );
    assert_eq!(fixture.count("ingest_runs").await, 1);

    // A competing start under the now-open run answers the exclusive refusal instead: same code,
    // a different message and reason, and no second row.
    let competing = refused(
        fixture
            .handle
            .start_production_run(&start(
                "run.note.second",
                ProductionSources::Import(&imported),
                None,
            ))
            .await,
    );
    assert_eq!(competing.code, SpokeRejectCode::InvalidInput);
    assert_eq!(reason(&competing), Some(journal::RUN_IN_PROGRESS));
    assert!(
        competing
            .message
            .contains("another run of this methodology is unfinished"),
        "{} does not name the exclusive refusal",
        competing.message
    );
    assert_eq!(fixture.count("ingest_runs").await, 1);
}

/// The recovery refusal for a run this caller does not own is byte-equal to an unseen id, and a
/// v1 run id is not driven by the production contract.
#[tokio::test]
async fn recovery_answers_only_this_callers_production_runs() {
    let fixture = Fixture::open().await;
    let imported = fixture
        .import("batch.recover", &[source(DOC_B, "b.md")])
        .await;
    ok(fixture
        .handle
        .start_production_run(&start(
            "run.owned",
            ProductionSources::Import(&imported),
            None,
        ))
        .await);
    let peer = fixture.peer("caller_peer").await;
    let unseen = refused(peer.recover_production("run.never.seen").await);
    let foreign = refused(peer.recover_production("run.owned").await);
    // The same template over the caller's own input: only the id the peer asked for is echoed,
    // and nothing about the owner's run crosses the requester boundary.
    assert_eq!(
        foreign.message,
        "no ingest run run.owned in the admitted scope"
    );
    assert_eq!(
        unseen.message,
        "no ingest run run.never.seen in the admitted scope"
    );
    assert_eq!(foreign.code, SpokeRejectCode::NotFound);
    assert_eq!(unseen.code, SpokeRejectCode::NotFound);

    let manifest = json!({"methodology_version": "mindcore-source-memory-v1"});
    let digest = ok(jcs_sha256_hex(&manifest));
    ok(journal::start(
        &fixture.authority.connection,
        &fixture.mind,
        OWNER,
        "run.v1.direct",
        &manifest,
        &digest,
        Vec::new(),
    )
    .await);
    let legacy = refused(fixture.handle.recover_production("run.v1.direct").await);
    assert_eq!(legacy.code, SpokeRejectCode::InvalidInput);
}
