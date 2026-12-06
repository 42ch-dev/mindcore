//! The SPOKE 0.20 standard view and hydration path over one session's `ScopedKnowledge`.
//!
//! The fixture drives the production `MindKnowledgePort` over a real tenant authority database and
//! a real bare document repository: documents are published through the store, projected through
//! the tenant walk, and every standard read goes through `ScopedKnowledge` — the entry the served
//! `KnowledgeViewFace` / `KnowledgeHydrationFace` delegate to. The positive fixtures are the
//! controlled conformance shape (documents only); the Mind's `character` carrier row is removed so
//! V1's non-document rule can be observed separately, as `standard-cohort.md` §6 states it.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};
use sqlx::SqlitePool;
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_knowledge::CanonicalCompiler;
use mindcore_runtime::{ScopedKnowledge, SessionNegotiation};
use mindcore_spi::knowledge::{Compiler, DocumentRef, DocumentStore, StageRequest};
use mindcore_spoke::entry::catchup::catch_up_collection;
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::{
    KnowledgeHydrationFace, KnowledgeViewFace, MindKnowledgePort, StandardKnowledgeSource,
};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind, CARRIER_ENTRY_ID};
use mindcore_sqlite::{
    bind_caller, write_entry, MindStore, RoutedKnowledgeStore, TenantAuthorities,
};
use spoke_operations::{
    hydrate_knowledge, orchestrate_assemble_with_view, AssembleCapabilities, FindingPort,
    HostManifestPort, KnowledgeEntryPort, KnowledgeQueryPort, RelationPort, RuleQueryPort,
    ScopeQueryPort, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::data::assemble_packet::{AssembleEntry, AssembleEntryLayersItem};
use spoke_schemas::data::knowledge_view::KnowledgeViewEntryLayersItem;
use spoke_schemas::{
    AssembleRequest, ExtensionKey, Finding, HostCapabilityManifest, KnowledgeEntry,
    KnowledgeViewRequest, Principal, Relation, Rule, Scope, TimelineEvent,
};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const SECOND_MIND: &str = "spc_ash";
const OWNER: &str = "p_wren";
const ENTRY: &str = "spec.cohort";
const SESSION: &str = "1733020800000000000-1";
const NOW: &str = "2026-12-06T00:00:00.000Z";

const BODY: &str = "---\ncanonical_path: docs/cohort.md\nsummary: the cohort document\n---\n\n\
# Cohort\n\n## alpha {#alpha kind=policy}\n\nfirst alpha text\n\n\
## beta {#beta kind=policy}\n\nsecond beta text\n\n\
## gamma {#gamma kind=policy}\n\nthird gamma text\n";

const SECOND_BODY: &str =
    "---\ncanonical_path: docs/second.md\nsummary: the other Mind's cohort document\n---\n\n\
# Other\n\n## alpha {#alpha kind=policy}\n\nfirst other text\n\n\
## beta {#beta kind=policy}\n\nsecond other text\n\n\
## gamma {#gamma kind=policy}\n\nthird other text\n";

struct Harness {
    _dir: TempDir,
    pool: SqlitePool,
    store: Arc<GitDocumentStore>,
    port: Arc<MindKnowledgePort>,
}

impl Harness {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let authority = expect_ok(authorities.for_tenant(TENANT).await, "the tenant");
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = expect_ok(repos.for_tenant(TENANT).await, "the tenant repository");
        let mind_store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("a migrated store");
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let port = Arc::new(MindKnowledgePort::new(
            Arc::clone(&authorities),
            repos,
            routed.clone(),
            routed,
        ));
        let harness = Self {
            _dir: dir,
            pool: mind_store.pool(),
            store,
            port,
        };
        harness.seed_mind(MIND, BODY).await;
        harness
    }

    /// One controlled Mind: its registry row, a grant for the owner, the carrier row removed
    /// (the conformance fixture is documents-only), and one published document.
    async fn seed_mind(&self, mind: &str, body: &str) {
        let mut tx = self.pool.begin().await.expect("begin");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut tx,
                &CreateMind {
                    mind_id: Some(MindId::new(mind)),
                    display_name: None,
                    owner: CallerId::new(OWNER),
                },
            )
            .await,
            "the Mind registry row",
        );
        tx.commit().await.expect("commit the Mind");
        // The production Mind always carries a `character` row; the controlled conformance
        // fixture re-types it as the document-typed row it is for the documents-only shape, so
        // V1's non-document item can be seeded explicitly by its own test.
        sqlx::query(
            "UPDATE knowledge_entries SET payload = json_set(payload, '$.entry_type', 'spec') \
             WHERE collection = ? AND entry_id = ?",
        )
        .bind(knowledge_collection_of(&MindId::new(mind)))
        .bind(CARRIER_ENTRY_ID)
        .execute(&self.pool)
        .await
        .expect("re-type the controlled fixture's carrier row");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{mind}"))
        .bind(mind)
        .bind(OWNER)
        .bind(json!(["knowledge_read", "knowledge_write"]).to_string())
        .bind(NOW)
        .execute(&self.pool)
        .await
        .expect("seed the grant");
        self.publish_document(mind, ENTRY, body).await;
    }

    /// Publish and project one document, then write its disclosure record.
    async fn publish_document(&self, mind: &str, entry_id: &str, body: &str) {
        let collection = knowledge_collection_of(&MindId::new(mind));
        let document = DocumentRef {
            collection: collection.clone(),
            entry_id: entry_id.to_owned(),
        };
        let attempt = self.store.begin_attempt().await.expect("an attempt");
        let staged = self
            .store
            .stage(StageRequest {
                document: &document,
                path: &format!("docs/{entry_id}.md"),
                bytes: body.as_bytes(),
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged document");
        self.store
            .publish(&attempt, &staged)
            .await
            .expect("a published head");
        let mut tx = self.pool.begin().await.expect("begin the row");
        expect_ok(
            write_entry(
                &mut tx,
                &collection,
                KnowledgeEntry {
                    adoption_anchor: None,
                    body: Default::default(),
                    canonical_name: entry_id.try_into().expect("a non-empty canonical name"),
                    created_at: None,
                    disclosure: None,
                    entry_id: entry_id.to_owned(),
                    entry_type: "spec".to_owned(),
                    extensions: Default::default(),
                    modules: Default::default(),
                    owner: None,
                    revision: None,
                    schema_version: std::num::NonZeroU64::new(1).expect("non-zero schema"),
                    source_anchor: None,
                    status: "confirmed".to_owned(),
                    updated_at: None,
                },
                None,
            )
            .await,
            "the document's disclosure record",
        );
        tx.commit().await.expect("commit the row");
        expect_ok(
            catch_up_collection(&self.pool, self.store.as_ref(), &collection).await,
            "the projection walk",
        );
    }

    /// Seed one non-document collection row: the standard view cannot serve it (`V1`).
    async fn seed_note(&self) {
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(knowledge_collection_of(&MindId::new(MIND)))
        .bind("note.margin")
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": "note.margin",
                "entry_type": "note",
                "canonical_name": "a margin note",
                "status": "confirmed",
                "revision": 1,
                "body": { "summary": "not a document" },
                "extensions": {},
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&self.pool)
        .await
        .expect("seed the note");
    }

    fn scoped(&self) -> ScopedKnowledge {
        ScopedKnowledge::new(
            Arc::clone(&self.port),
            Arc::new(SessionNegotiation::new(Vec::new())),
        )
    }

    fn scope(&self, mind: &str) -> Scope {
        let mut scope: Scope =
            serde_json::from_value(json!({ "scope_id": mind })).expect("scope JSON");
        bind_caller(&mut scope, OWNER, TENANT, SESSION);
        scope
    }

    fn principal(&self) -> Principal {
        serde_json::from_value(json!({ "principal_id": OWNER, "extensions": {} }))
            .expect("principal JSON")
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly served {value:?}"),
        SpokeResult::Reject(reject) => reject,
    }
}

fn view(layers: &[&str]) -> KnowledgeViewRequest {
    serde_json::from_value(json!({ "layers": layers })).expect("view JSON")
}

/// The document's sections as the compiler reads them: id and exact UTF-8 span text.
fn compiled_sections(body: &str) -> Vec<(String, String)> {
    let compilation = CanonicalCompiler
        .compile(body.as_bytes())
        .expect("the fixture document compiles");
    compilation
        .sections
        .iter()
        .map(|section| {
            (
                section.id.clone(),
                String::from_utf8(body.as_bytes()[section.span.clone()].to_vec())
                    .expect("the fixture sections are UTF-8"),
            )
        })
        .collect()
}

/// A bound scope carrying one `extensions.mindcore` member.
fn carrier_scope(scope: Scope, member: &str, value: Value) -> Scope {
    let mut scope = scope;
    let mut extensions = scope
        .extensions
        .take()
        .unwrap_or_else(|| HashMap::new().into());
    let namespace = ExtensionKey::try_from("mindcore").expect("the carrier namespace");
    extensions
        .0
        .entry(namespace)
        .or_insert_with(serde_json::Map::new)
        .insert(member.to_owned(), value);
    scope.extensions = Some(extensions);
    scope
}

/// V1: a collection item that is not a document refuses the standard list by name. The fixture's
/// carrier row is removed by `seed_mind`; this test seeds the one non-document the vector names.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_non_document_collection_item_refuses_the_standard_list() {
    let harness = Harness::open().await;
    harness.seed_note().await;
    let scoped = harness.scoped();
    let reject = expect_reject(
        scoped.list(&harness.scope(MIND), view(&["l0"])).await,
        "V1's non-document item",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject.details.expect("the named field")["field"],
        json!("knowledge_view")
    );
    let reject = expect_reject(
        scoped
            .view(&harness.scope(MIND), "note.margin", view(&["l0"]))
            .await,
        "the non-document item's own view",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
}

/// V1–V3: the standard view serves one document with pinned section handles per layer, and the
/// get equals the list item for the same document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standard_view_serves_documents_with_pinned_section_handles() {
    let harness = Harness::open().await;
    let scoped = harness.scoped();
    let scope = harness.scope(MIND);

    let l0 = expect_ok(scoped.list(&scope, view(&["l0"])).await, "the l0 list");
    assert_eq!(l0.len(), 1, "one document in the primary collection");
    assert_eq!(l0[0].entry_id, ENTRY);
    assert_eq!(
        l0[0].layers,
        vec![KnowledgeViewEntryLayersItem::L0],
        "l0 is the only carried layer"
    );
    assert!(l0[0].outline.is_none(), "l0 carries no outline");

    let l1 = expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "the l0+l1 list",
    );
    assert_eq!(l1.len(), 1);
    assert_eq!(
        l1[0].layers,
        vec![
            KnowledgeViewEntryLayersItem::L0,
            KnowledgeViewEntryLayersItem::L1
        ]
    );
    let outline = l1[0].outline.as_ref().expect("l1 carries the outline");
    let sections = compiled_sections(BODY);
    assert_eq!(outline.len(), sections.len(), "one handle per section");
    for (handle, (section_id, text)) in outline.iter().zip(sections.iter()) {
        assert_eq!(handle.section_id.as_str(), section_id.as_str());
        assert_eq!(
            handle.byte_size as usize,
            text.len(),
            "the handle's UTF-8 length"
        );
        let digest = handle
            .digest
            .as_ref()
            .expect("a standard handle carries a digest");
        assert_eq!(
            serde_json::to_value(&digest.algorithm).expect("serializes"),
            json!("sha256")
        );
        assert_eq!(
            digest.value.as_str().len(),
            64,
            "a lowercase sha256 hex value"
        );
    }

    let served = expect_ok(
        scoped.view(&scope, ENTRY, view(&["l1"])).await,
        "the l1 get",
    );
    assert_eq!(
        serde_json::to_value(&served).expect("serializes"),
        serde_json::to_value(&l1[0]).expect("serializes"),
        "V3's get equals V2's list item for the same document"
    );
}

/// V7: `l2` is hydration-only, refused by name after shape validity.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn l2_is_refused_as_an_unsupported_view_layer() {
    let harness = Harness::open().await;
    let scoped = harness.scoped();
    let reject = expect_reject(
        scoped.list(&harness.scope(MIND), view(&["l2"])).await,
        "an l2 view",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    let details = reject.details.expect("the named refusal");
    assert_eq!(details["reason"], json!("unsupported_view_layer"));
    assert_eq!(details["layer"], json!("l2"));
}

/// V4–V6 and the Task 1 issued-handle contract: an exact issued handle hydrates; an altered or
/// unissued handle is the standard's single generic absence; the bounds are the library's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hydration_serves_exact_issued_handles_and_omits_every_other() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let principal = harness.principal();
    let face = KnowledgeHydrationFace::new(scoped.clone());

    let view_entries = expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "the l1 list",
    );
    let handles = view_entries[0].outline.clone().expect("the outline");
    let section_two = handles[1].clone();
    let sections = compiled_sections(BODY);

    let served = expect_ok(
        hydrate_knowledge(
            &face,
            &principal,
            &scope,
            &json!({ "handles": [serde_json::to_value(&section_two).expect("serializes")] }),
        )
        .await,
        "V4's issued handle",
    );
    assert_eq!(served.spans.len(), 1);
    assert_eq!(served.spans[0].handle.entry_id, ENTRY);
    assert_eq!(
        served.spans[0].text, sections[1].1,
        "the pinned section text"
    );

    // Every altered member is a different handle, and no issued handle answers it.
    let mut altered = Vec::new();
    let mut label = section_two.clone();
    label.label = "tampered".try_into().expect("a non-empty label");
    altered.push(label);
    let mut size = section_two.clone();
    size.byte_size += 1;
    if let Some(range) = size.byte_range.as_mut() {
        range.end += 1;
    }
    altered.push(size);
    let mut range = section_two.clone();
    if let Some(range_value) = range.byte_range.as_mut() {
        range_value.start += 1;
        range_value.end += 1;
    }
    altered.push(range);
    let mut digest = section_two.clone();
    if let Some(digest_value) = digest.digest.as_mut() {
        digest_value.value = "0".repeat(64).try_into().expect("a sha256 value");
    }
    altered.push(digest);
    let mut absent = section_two.clone();
    absent.entry_id = "absent".to_owned();
    altered.push(absent);
    for handle in &altered {
        let served = expect_ok(
            hydrate_knowledge(
                &face,
                &principal,
                &scope,
                &json!({ "handles": [serde_json::to_value(handle).expect("serializes")] }),
            )
            .await,
            "V5's altered or unissued handle",
        );
        assert!(
            served.spans.is_empty(),
            "the standard's one generic absence: {handle:?}"
        );
    }

    for handles in [json!([]), json!((0..1001).map(|index| json!({"entry_id": format!("absent-{index}"), "revision": 1, "section_id": "alpha", "label": "alpha", "byte_size": 0})).collect::<Vec<_>>())] {
        let reject = expect_reject(
            hydrate_knowledge(&face, &principal, &scope, &json!({ "handles": handles })).await,
            "V6's handle bound",
        );
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            reject.details.expect("the named field")["field"],
            json!("handles")
        );
    }
}

/// Critical 4: the same id and revision in two Minds issue different exact handles, and each
/// handle hydrates its own Mind's bytes; neither overwrites or misroutes the other.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn issued_handles_are_keyed_by_mind_and_never_cross_minds() {
    let harness = Harness::open().await;
    harness.seed_mind(SECOND_MIND, SECOND_BODY).await;
    let scoped = Arc::new(harness.scoped());
    let first_scope = harness.scope(MIND);
    let second_scope = harness.scope(SECOND_MIND);
    let principal = harness.principal();

    let first = expect_ok(
        scoped.list(&first_scope, view(&["l0", "l1"])).await,
        "the first Mind's l1 list",
    );
    let second = expect_ok(
        scoped.list(&second_scope, view(&["l0", "l1"])).await,
        "the second Mind's l1 list",
    );
    let first_handles = first[0].outline.clone().expect("the first outline");
    let second_handles = second[0].outline.clone().expect("the second outline");
    assert_eq!(
        first_handles[1].section_id, second_handles[1].section_id,
        "the fixture pins the same section id in both documents"
    );
    assert_ne!(
        serde_json::to_value(&first_handles[1].digest).expect("serializes"),
        serde_json::to_value(&second_handles[1].digest).expect("serializes"),
        "the two documents' bytes differ, so their handles differ"
    );

    let face = KnowledgeHydrationFace::new(scoped.clone());
    for (handle, expected) in [
        (&first_handles[1], compiled_sections(BODY)[1].1.clone()),
        (
            &second_handles[1],
            compiled_sections(SECOND_BODY)[1].1.clone(),
        ),
    ] {
        let served = expect_ok(
            hydrate_knowledge(
                &face,
                &principal,
                &first_scope,
                &json!({ "handles": [serde_json::to_value(handle).expect("serializes")] }),
            )
            .await,
            "the Mind-keyed issued handle",
        );
        assert_eq!(served.spans.len(), 1, "each Mind's exact handle is its own");
        assert_eq!(served.spans[0].text, expected);
    }
}

/// V19–V20 and old-client preservation: a marked standard request retires the primary carriers
/// and refuses a mixed one; the same spellings keep the `1a036ae` answer without the demand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standard_view_retires_the_primary_carriers_and_refuses_mixing() {
    let harness = Harness::open().await;
    let scoped = harness.scoped();
    let view_levels = carrier_scope(harness.scope(MIND), "view_levels", json!(["l0"]));

    // V19: a standard demand plus the primary extension spelling.
    scoped.note_view_request();
    let reject = expect_reject(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &view_levels).await,
        "V19's retired carrier",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert_eq!(
        reject.details.expect("the named refusal")["reason"],
        json!("VIEW_CARRIER_RETIRED")
    );

    // V20: the standard list request mixed with a collection-qualified extension read.
    let mixed = carrier_scope(
        harness.scope(MIND),
        "document_ref",
        json!({ "collection": knowledge_collection_of(&MindId::new(MIND)), "entry_id": ENTRY }),
    );
    scoped.note_view_request();
    let reject = expect_reject(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &mixed).await,
        "V20's mixed request",
    );
    assert_eq!(
        reject.details.expect("the named refusal")["reason"],
        json!("MEMBER_UNSUPPORTED")
    );

    // The old-client spelling without a standard demand keeps the extension answer.
    let listed = expect_ok(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &view_levels).await,
        "an old client's hinted list",
    );
    assert!(!listed.is_empty(), "the old-client path still serves");
    let qualified = expect_ok(
        ScopedKnowledgePort::get_scoped_knowledge_entry(&scoped, &mixed, ENTRY).await,
        "an old client's collection-qualified get",
    );
    assert_eq!(qualified.entry_id, ENTRY);
}

/// V21: the standard assemble packet is proven with a test-only minimal baseline port over the
/// issued catalog; the runtime never composes or serves that baseline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standard_assemble_packet_is_proven_without_a_served_baseline() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "issue the view catalog",
    );
    let baseline = MinimalBaseline {
        entry: KnowledgeEntry {
            adoption_anchor: None,
            body: spoke_schemas::knowledge_entry::KnowledgeEntryBody {
                summary: Some("the cohort document".to_owned()),
                tags: Vec::new(),
                ..Default::default()
            },
            canonical_name: "docs/cohort.md"
                .try_into()
                .expect("a non-empty canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: ENTRY.to_owned(),
            entry_type: "spec".to_owned(),
            extensions: Default::default(),
            modules: Default::default(),
            owner: None,
            revision: Some(1),
            schema_version: std::num::NonZeroU64::new(1).expect("non-zero schema"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        },
    };
    let face = KnowledgeViewFace::new(scoped.clone());
    let request: AssembleRequest = serde_json::from_value(json!({
        "scope": { "scope_id": MIND },
        "knowledge_view": { "layers": ["l0", "l1"] },
    }))
    .expect("assemble request JSON");

    let served = expect_ok(
        orchestrate_assemble_with_view(
            &baseline,
            &face,
            request,
            AssembleCapabilities {
                exclude_injected: false,
                knowledge_view: true,
            },
            None,
        )
        .await,
        "the standard assemble packet",
    );
    let packet = match served {
        spoke_schemas::AssembleResponse::Variant0 { packet, .. } => packet,
        other => panic!("the assemble answered an error: {other:?}"),
    };
    let assembled = packet
        .entries
        .iter()
        .find(|candidate| candidate.entry_id.as_str() == ENTRY)
        .expect("the document reaches the packet");
    // Decode the served entry as the schema's shared `AssembleEntry`, not the response's
    // generated duplicate, so the assertion pins the generated type the contract names.
    let decoded: AssembleEntry =
        serde_json::from_value(serde_json::to_value(assembled).expect("serializes"))
            .expect("the packet entry decodes as AssembleEntry");
    assert_eq!(
        decoded.layers,
        Some(vec![
            AssembleEntryLayersItem::L0,
            AssembleEntryLayersItem::L1
        ]),
        "the packet entry carries both standard layers"
    );
    assert_eq!(
        decoded.outline.as_ref().map(|outline| outline.len()),
        Some(compiled_sections(BODY).len()),
        "the packet entry carries one handle per section"
    );
    assert_eq!(decoded.revision, Some(1), "the pinned revision");
    assert_eq!(
        decoded.summary.as_deref(),
        Some("the cohort document"),
        "the card's summary"
    );
}

/// A minimal baseline port for V21: only the two reads assemble uses, and every other family
/// refuses. Test-only; the runtime never composes or advertises `spoke-baseline`.
struct MinimalBaseline {
    entry: KnowledgeEntry,
}

fn unserved<T>(method: &str) -> SpokeResult<T> {
    spoke_operations::spoke_reject(
        SpokeRejectCode::CapabilityPortMissing,
        format!("the minimal baseline serves no {method}"),
        None,
    )
}

#[async_trait]
impl KnowledgeEntryPort for MinimalBaseline {
    async fn get_knowledge_entry(&self, entry_id: &str) -> SpokeResult<KnowledgeEntry> {
        if entry_id == self.entry.entry_id {
            SpokeResult::Ok(self.entry.clone())
        } else {
            unserved("entry")
        }
    }

    async fn put_knowledge_entry(
        &self,
        _entry: KnowledgeEntry,
        _expected_base_revision: Option<u64>,
    ) -> SpokeResult<KnowledgeEntry> {
        unserved("entry put")
    }
}

#[async_trait]
impl KnowledgeQueryPort for MinimalBaseline {
    async fn list_knowledge_entries(&self, _scope: &Scope) -> SpokeResult<Vec<KnowledgeEntry>> {
        SpokeResult::Ok(vec![self.entry.clone()])
    }
}

#[async_trait]
impl ScopeQueryPort for MinimalBaseline {
    async fn list_timeline_events(&self, _scope: &Scope) -> SpokeResult<Vec<TimelineEvent>> {
        SpokeResult::Ok(Vec::new())
    }
}

#[async_trait]
impl RelationPort for MinimalBaseline {
    async fn get_relation(&self, _relation_id: &str) -> SpokeResult<Relation> {
        unserved("relation")
    }

    async fn put_relation(
        &self,
        _relation: Relation,
        _expected_base_revision: Option<u64>,
    ) -> SpokeResult<Relation> {
        unserved("relation put")
    }
}

#[async_trait]
impl FindingPort for MinimalBaseline {
    async fn put_findings(&self, _findings: Vec<Finding>) -> SpokeResult<Vec<Finding>> {
        unserved("findings")
    }
}

#[async_trait]
impl RuleQueryPort for MinimalBaseline {
    async fn list_rules(&self, _rule_refs: &[String]) -> SpokeResult<Vec<Rule>> {
        unserved("rules")
    }
}

#[async_trait]
impl HostManifestPort for MinimalBaseline {
    async fn get_host_capability_manifest(&self) -> SpokeResult<HostCapabilityManifest> {
        unserved("manifest")
    }

    async fn list_peer_host_capability_manifests(
        &self,
    ) -> SpokeResult<Vec<HostCapabilityManifest>> {
        unserved("peer manifests")
    }
}
