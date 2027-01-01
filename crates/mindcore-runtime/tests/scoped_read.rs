//! The SPOKE 0.20 standard view and hydration path over one session's `ScopedKnowledge`.
//!
//! Every standard identity is the v1 id `v1:<enc(scope)>:<enc(local)>`. The fixture drives the
//! production `MindKnowledgePort` over a real tenant authority database and a real bare document
//! repository: documents are published through the store, projected through the tenant walk, and
//! every standard read goes through `ScopedKnowledge` — the entry the served faces delegate to.
//! The Mind keeps its production `character` carrier; V1–V3/V22/V33 run on exactly that shape.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{json, Value};

use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::standard_id::encode as encode_id;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::knowledge::CanonicalCompiler;
use mindcore_runtime::spoke::carrier::{self, ViewLayer};
use mindcore_runtime::spoke::entry::catchup::catch_up_collection;
use mindcore_runtime::spoke::entry::receipt::Receipt;
use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{
    KnowledgeHydrationFace, KnowledgeViewFace, MindKnowledgePort, StandardKnowledgeSource,
};
use mindcore_runtime::{Mind, ScopedKnowledge, SessionNegotiation};
use mindcore_spi::knowledge::{Compiler, DocumentRef, DocumentStore, StageRequest};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind, CARRIER_ENTRY_ID};
use mindcore_sqlite::{
    bind_caller, write_entry, ConnectionHandle, MindStore, RoutedKnowledgeStore, TenantAuthorities,
};
use spoke_operations::{
    hydrate_knowledge, orchestrate_assemble_with_view, AssembleCapabilities, FindingPort,
    HostManifestPort, KnowledgeEntryPort, KnowledgeQueryPort, KnowledgeViewPort, RelationPort,
    RuleQueryPort, ScopeQueryPort, ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::data::knowledge_view::KnowledgeViewEntryLayersItem;
use spoke_schemas::{
    AssembleRequest, AssembleResponse, ExtensionKey, Finding, HostCapabilityManifest,
    HydrationHandle, KnowledgeEntry, KnowledgeViewLayer, KnowledgeViewRequest, Principal, Relation,
    Rule, Scope, TimelineEvent,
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

const THIRD_BODY: &str = "---\ncanonical_path: docs/third.md\nsummary: a third document\n---\n\n\
# Third\n\n## alpha {#alpha kind=policy}\n\nthird alpha text\n\n\
## beta {#beta kind=policy}\n\nthird beta text\n";

/// A gate-written document whose canonical path names its own entry id.
const GATE_BODY: &str = "---\ncanonical_path: docs/spec.third\nsummary: a gate document\n---\n\n\
# Third\n\n## alpha {#alpha kind=policy}\n\nthird alpha text\n";

/// The v1 id for one Mind and local id (the codec is the oracle).
fn v1(scope: &str, local: &str) -> String {
    encode_id(scope, local).expect("the fixture identity is encodable")
}

struct Harness {
    _dir: TempDir,
    connection: ConnectionHandle,
    mind_store: MindStore,
    store: Arc<GitDocumentStore>,
    port: Arc<MindKnowledgePort>,
    authorities: Arc<TenantAuthorities>,
    repos: Arc<TenantRepos>,
}

impl Harness {
    async fn open() -> Self {
        Self::open_with(BODY).await
    }

    async fn open_with(body: &str) -> Self {
        let harness = Self::open_empty().await;
        harness.publish_document(MIND, ENTRY, body).await;
        harness
    }

    /// One production-shaped Mind with its `character` carrier and a grant, no document.
    async fn open_empty() -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let authority = expect_ok(authorities.for_tenant(TENANT).await, "the tenant");
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let store = expect_ok(repos.for_tenant(TENANT).await, "the tenant repository");
        let mind_store = MindStore::from_tenant(
            &authority,
            mindcore_runtime::HostServices::single_threaded(),
        );
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let port = Arc::new(MindKnowledgePort::new(
            Arc::clone(&authorities),
            Arc::clone(&repos),
            routed.clone(),
            routed,
        ));
        let harness = Self {
            _dir: dir,
            connection: mind_store.connection(),
            mind_store,
            store,
            port,
            authorities,
            repos,
        };
        harness.create_mind(MIND).await;
        harness
    }

    async fn create_mind(&self, mind: &str) {
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the store's connection");
        let mut tx = lease.transaction().await.expect("begin");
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
        drop(lease);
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
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the store's connection"),
        )
        .await
        .expect("seed the grant");
    }

    /// One second production-shaped Mind with a published document.
    async fn seed_mind(&self, mind: &str, body: &str) {
        self.create_mind(mind).await;
        self.publish_document(mind, ENTRY, body).await;
    }

    /// Publish one document head only: no disclosure record, so the document is projected but
    /// not admitted as an L0 card.
    async fn publish_head_only(&self, mind: &str, entry_id: &str, body: &str) {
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
        self.project(&collection).await;
    }

    /// Project and refresh one collection after an out-of-band publish: the explicit recovery
    /// every read now expects instead of doing it itself.
    async fn project(&self, collection: &str) {
        expect_ok(
            catch_up_collection(&self.connection, self.store.as_ref(), collection).await,
            "the projection walk",
        );
        let connection = self.connection.clone();
        expect_ok(
            mindcore_runtime::spoke::entry::evidence::refresh(
                &self.connection,
                self.store.as_ref(),
                &[],
                |document, version| {
                    let connection = connection.clone();
                    let document = document.clone();
                    async move {
                        mindcore_runtime::spoke::entry::evidence::projected_shape(
                            &connection,
                            &document,
                            version,
                        )
                        .await
                    }
                },
            )
            .await,
            "the derived refresh",
        );
    }

    /// Publish and project one document, then write its disclosure record.
    async fn publish_document(&self, mind: &str, entry_id: &str, body: &str) {
        let collection = knowledge_collection_of(&MindId::new(mind));
        self.publish_head_only(mind, entry_id, body).await;
        let mut lease = self
            .connection
            .acquire()
            .await
            .expect("the store's connection");
        let mut tx = lease.transaction().await.expect("begin the row");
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
        drop(lease);
    }

    /// Publish and project one new revision of an existing document (the disclosure row stays).
    async fn publish_update(&self, mind: &str, entry_id: &str, body: &str, base: u64) {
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
                expected_base: Some(base),
                attempt: &attempt,
            })
            .await
            .expect("a staged update");
        self.store
            .publish(&attempt, &staged)
            .await
            .expect("a published update");
        self.project(&collection).await;
    }

    /// Seed one non-document collection row with a chosen local id.
    async fn seed_note(&self, mind: &str, entry_id: &str) {
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(knowledge_collection_of(&MindId::new(mind)))
        .bind(entry_id)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": entry_id,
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
        .execute(
            &mut *self
                .connection
                .acquire()
                .await
                .expect("the store's connection"),
        )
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

    /// The in-process facade over this harness's Mind, handed the harness's scoped entry.
    async fn mind(&self, scoped: Arc<ScopedKnowledge>) -> Mind {
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": { "mindcore": { "tenant": TENANT } }
        }))
        .expect("the tenant-bound principal");
        expect_ok(
            Mind::open_authenticated(&self.mind_store, principal, MIND, &self.repos).await,
            "the authenticated Mind",
        )
        .with_scoped_knowledge(scoped)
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
        .or_default()
        .insert(member.to_owned(), value);
    scope.extensions = Some(extensions);
    scope
}

fn ids(entries: &[spoke_schemas::KnowledgeViewEntry]) -> Vec<&str> {
    entries
        .iter()
        .map(|entry| entry.entry_id.as_str())
        .collect()
}

fn item<'a>(
    entries: &'a [spoke_schemas::KnowledgeViewEntry],
    entry_id: &str,
) -> &'a spoke_schemas::KnowledgeViewEntry {
    entries
        .iter()
        .find(|entry| entry.entry_id == entry_id)
        .unwrap_or_else(|| panic!("the item {entry_id}"))
}

fn assert_identity(reject: &SpokeReject, field: &str, reason: &str) {
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    let details = reject.details.as_ref().expect("the named refusal");
    assert_eq!(details["field"], json!(field), "{reject:?}");
    assert_eq!(details["reason"], json!(reason), "{reject:?}");
}

/// V1–V3/V22/V33: the standard list is the bare list's non-document rows plus one item per
/// document card, each under its v1 id and sorted by it; documents carry the outline and an entry
/// without sections carries an explicit empty one.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standard_view_serves_every_primary_collection_item() {
    let harness = Harness::open().await;
    let scoped = harness.scoped();
    let scope = harness.scope(MIND);
    let doc = v1(MIND, ENTRY);
    let carrier = v1(MIND, CARRIER_ENTRY_ID);

    let bare = expect_ok(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &scope).await,
        "the bare list",
    );
    let bare_ids: Vec<&str> = bare.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(
        bare_ids,
        vec![CARRIER_ENTRY_ID],
        "the bare list has no document"
    );

    let l0 = expect_ok(scoped.list(&scope, view(&["l0"])).await, "V1's l0 list");
    assert_eq!(ids(&l0), vec![carrier.as_str(), doc.as_str()]);
    for entry in &l0 {
        assert_eq!(entry.layers, vec![KnowledgeViewEntryLayersItem::L0]);
        assert!(entry.outline.is_none(), "l0 carries no outline");
    }
    assert_eq!(item(&l0, &carrier).entry_type, "character");

    let l1 = expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "V2's l0+l1 list",
    );
    assert_eq!(ids(&l1), vec![carrier.as_str(), doc.as_str()]);
    let document = item(&l1, &doc);
    assert_eq!(
        document.layers,
        vec![
            KnowledgeViewEntryLayersItem::L0,
            KnowledgeViewEntryLayersItem::L1
        ]
    );
    let outline = document.outline.as_ref().expect("the document outline");
    let sections = compiled_sections(BODY);
    assert_eq!(outline.len(), sections.len(), "one handle per section");
    for (handle, (section_id, text)) in outline.iter().zip(sections.iter()) {
        assert_eq!(handle.entry_id, doc);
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
            serde_json::to_value(digest.algorithm).expect("serializes"),
            json!("sha256")
        );
        assert_eq!(digest.value.as_str().len(), 64);
    }
    let carrier_item = item(&l1, &carrier);
    assert_eq!(
        carrier_item.layers,
        vec![
            KnowledgeViewEntryLayersItem::L0,
            KnowledgeViewEntryLayersItem::L1
        ]
    );
    assert_eq!(
        carrier_item.outline.as_ref().map(|outline| outline.len()),
        Some(0),
        "an entry without sections carries an explicit empty outline"
    );

    // V3: the get equals V2's item for the document.
    let served = expect_ok(scoped.view(&scope, &doc, view(&["l1"])).await, "V3's get");
    assert_eq!(
        serde_json::to_value(&served).expect("serializes"),
        serde_json::to_value(document).expect("serializes")
    );
    assert_eq!(served.entry_id, doc);

    // V22: the carrier's own get.
    let served = expect_ok(
        scoped.view(&scope, &carrier, view(&["l0", "l1"])).await,
        "V22's carrier get",
    );
    assert_eq!(served.entry_id, carrier);
    assert_eq!(served.entry_type, "character");
    assert_eq!(
        served.outline.as_ref().map(|outline| outline.len()),
        Some(0)
    );
}

/// V33: the merge order is the v1 id, ASCII ascending, over the note, the document and the
/// carrier; the bare list still has the note and the carrier only.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standard_list_is_sorted_by_v1_id() {
    let harness = Harness::open_empty().await;
    harness.seed_note(MIND, "a-note").await;
    harness.publish_document(MIND, "b-doc", THIRD_BODY).await;
    let scoped = harness.scoped();
    let scope = harness.scope(MIND);

    let bare = expect_ok(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &scope).await,
        "the bare list",
    );
    let bare_ids: Vec<&str> = bare.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert_eq!(bare_ids, vec!["a-note", CARRIER_ENTRY_ID]);

    let listed = expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "V33's standard list",
    );
    assert_eq!(
        ids(&listed),
        vec![
            v1(MIND, "a-note").as_str(),
            v1(MIND, "b-doc").as_str(),
            v1(MIND, CARRIER_ENTRY_ID).as_str(),
        ],
        "sorted by v1 id, ASCII ascending"
    );
}

/// Fix 2: an L0 request builds and publishes no L1 catalog. A later L1 request does, and its pin
/// answers the catalog port by re-reading the pinned document, never by retaining section text.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_l0_request_builds_no_catalog() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let doc = v1(MIND, ENTRY);
    let face = KnowledgeViewFace::new(scoped.clone());

    expect_ok(scoped.list(&scope, view(&["l0"])).await, "the l0 list");
    let reject = expect_reject(
        face.get_knowledge_view_section_catalog(&doc, 1).await,
        "an L0 request issues no catalog",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);

    expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "the l1 list",
    );
    let catalog = expect_ok(
        face.get_knowledge_view_section_catalog(&doc, 1).await,
        "the issued pin's catalog",
    );
    assert_eq!(catalog.sections.len(), compiled_sections(BODY).len());
}

/// Fix 2: a request whose projection fails after successful preparation publishes nothing from
/// it, and an older pin still hydrates its own pinned bytes. The broken document is a valid
/// published head whose empty section heading the standard projector refuses, so every catalog
/// was built before the failure.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_list_projection_publishes_nothing_and_keeps_old_pins() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let principal = harness.principal();
    let face = KnowledgeHydrationFace::new(scoped.clone());
    let catalog_face = KnowledgeViewFace::new(scoped.clone());
    let doc = v1(MIND, ENTRY);

    let first = expect_ok(
        scoped.view(&scope, &doc, view(&["l0", "l1"])).await,
        "the pinned v1 get",
    );
    let first_handle = first.outline.clone().expect("the v1 outline")[0].clone();

    // Two heads sort after the issued document and before the broken one: the valid `zy-valid`
    // is never issued before this list, so its absent key proves the whole list published
    // nothing even though its own projection succeeded.
    harness
        .publish_document(
            MIND,
            "zy-valid.doc",
            "---\ncanonical_path: docs/zy-valid.md\nsummary: a valid document\n---\n\n\
             # valid\n\n## alpha {#alpha kind=policy}\n\nvalid text\n",
        )
        .await;
    harness
        .publish_document(
            MIND,
            "zz-broken.doc",
            "---\ncanonical_path: docs/zz-broken.md\nsummary: the broken document\n---\n\n\
             # broken\n\n## {#blank kind=policy}\n\nbroken text\n",
        )
        .await;
    let valid = v1(MIND, "zy-valid.doc");
    let broken = v1(MIND, "zz-broken.doc");
    let reject = expect_reject(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "the list with one unprojectable document",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidPacketInput);
    let details = reject.details.expect("the projector's named field");
    assert_eq!(details["field"], json!("label"));

    // Nothing from the failed request was published: the previously unissued valid document and
    // the broken document both keep no pin.
    for entry in [&valid, &broken] {
        let reject = expect_reject(
            catalog_face
                .get_knowledge_view_section_catalog(entry, 1)
                .await,
            "the failed request's key",
        );
        assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
    }

    // The v1 pin still hydrates its pinned bytes.
    let served = expect_ok(
        hydrate_knowledge(
            &face,
            &principal,
            &scope,
            &json!({ "handles": [serde_json::to_value(&first_handle).expect("serializes")] }),
        )
        .await,
        "the old pin",
    );
    assert_eq!(served.spans.len(), 1);
    assert_eq!(served.spans[0].text, compiled_sections(BODY)[0].1);
}

/// Fix 2: the catalog port consumes each catalog it returns, so a completed request holds no
/// catalog text: after the last one the active slot is empty, and `finish_request` clears the
/// transient request a wire store call leaves behind (L0 included).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_catalog_port_consumes_catalogs_and_finish_request_clears_the_request() {
    let harness = Harness::open().await;
    let scope = harness.scope(MIND);
    let doc = v1(MIND, ENTRY);
    let carrier = v1(MIND, CARRIER_ENTRY_ID);

    // A single-entry get: the triggering catalog is consumed before the request is restored and
    // nothing remains active. A non-document entry has no pin, so a second ask cannot answer.
    let single = Arc::new(harness.scoped());
    single.begin_request();
    single.note_view_request();
    let served = expect_ok(
        single.get_scoped_knowledge_entry(&scope, &carrier).await,
        "the wire carrier get",
    );
    assert_eq!(served.entry_id, carrier);
    let catalog = expect_ok(
        single.issued_catalog(&carrier, 1).await,
        "the single get's catalog",
    );
    assert!(catalog.sections.is_empty());
    let reject = expect_reject(
        single.issued_catalog(&carrier, 1).await,
        "the consumed single-get catalog",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);

    // A multi-entry list: the document's catalog is built, published and consumed; the carrier's
    // still-unconsumed catalog stays until it is asked for, and the slot empties with the last
    // one. The document still answers afterwards by re-reading its compact pin.
    let list = Arc::new(harness.scoped());
    list.begin_request();
    list.note_view_request();
    let listed = expect_ok(
        list.list_scoped_knowledge_entries(&scope).await,
        "the wire l1 list",
    );
    assert!(listed.iter().any(|entry| entry.entry_id == doc));
    let sections = expect_ok(
        list.issued_catalog(&doc, 1).await,
        "the list's document catalog",
    );
    assert_eq!(sections.sections.len(), compiled_sections(BODY).len());
    let empty = expect_ok(
        list.issued_catalog(&carrier, 1).await,
        "the list's carrier catalog",
    );
    assert!(empty.sections.is_empty());
    let reject = expect_reject(
        list.issued_catalog(&carrier, 1).await,
        "the consumed list catalogs",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
    let rebuilt = expect_ok(
        list.issued_catalog(&doc, 1).await,
        "the compact pin's catalog",
    );
    assert_eq!(rebuilt.sections.len(), compiled_sections(BODY).len());

    // A wire L0 store call leaves a transient prepared request but builds and publishes nothing;
    // only the catalog port would build one. Finishing the request clears it, so the port has
    // neither a lazy entry nor a pin to answer with.
    let transient = harness.scoped();
    transient.begin_request();
    transient.note_view_request();
    expect_ok(
        transient.list_scoped_knowledge_entries(&scope).await,
        "the wire l0 list",
    );
    let lazily_built = expect_ok(
        transient.issued_catalog(&doc, 1).await,
        "the transient l0 request",
    );
    assert_eq!(lazily_built.sections.len(), compiled_sections(BODY).len());

    let finished = harness.scoped();
    finished.begin_request();
    finished.note_view_request();
    expect_ok(
        finished.list_scoped_knowledge_entries(&scope).await,
        "the wire l0 list",
    );
    finished.finish_request();
    let reject = expect_reject(
        finished.issued_catalog(&doc, 1).await,
        "the finished l0 request",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
}

/// Fix 2: an L1 list answers its catalog callbacks in the sorted answer order. A non-document
/// entry consumed before a deferred document must not discard the request, so a fresh session
/// serves every entry with no `KNOWLEDGE_ENTRY_NOT_FOUND`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_fresh_wire_list_serves_a_note_before_a_document_in_sorted_callback_order() {
    let harness = Harness::open_empty().await;
    harness.seed_note(MIND, "a-note").await;
    harness.publish_document(MIND, "b-doc", THIRD_BODY).await;
    let scope = harness.scope(MIND);
    let scoped = Arc::new(harness.scoped());
    scoped.begin_request();
    scoped.note_view_request();

    let listed = expect_ok(
        scoped.list_scoped_knowledge_entries(&scope).await,
        "the fresh wire l1 list",
    );
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        vec![
            v1(MIND, "a-note"),
            v1(MIND, "b-doc"),
            v1(MIND, CARRIER_ENTRY_ID),
        ],
        "the answer is sorted by v1 id"
    );

    // The responder asks for each entry's catalog in the answer's own order.
    for entry in &listed {
        let revision = entry.revision.expect("a pinned revision");
        let catalog = expect_ok(
            scoped.issued_catalog(&entry.entry_id, revision).await,
            "each sorted catalog callback",
        );
        if entry.entry_id == v1(MIND, "b-doc") {
            assert_eq!(
                catalog.sections.len(),
                compiled_sections(THIRD_BODY).len(),
                "the document callback still finds its deferred catalog"
            );
        } else {
            assert!(
                catalog.sections.is_empty(),
                "a non-document entry carries an empty catalog"
            );
        }
    }

    // Every entry was consumed, so the request is empty: the note has no pin, and the document
    // answers from its compact pin.
    let reject = expect_reject(
        scoped.issued_catalog(&v1(MIND, "a-note"), 1).await,
        "the consumed note catalog",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
    let rebuilt = expect_ok(
        scoped.issued_catalog(&v1(MIND, "b-doc"), 1).await,
        "the document's compact pin",
    );
    assert_eq!(rebuilt.sections.len(), compiled_sections(THIRD_BODY).len());
}

/// Fix 2: a later revision never replaces an old pin; both hydrate their own pinned bytes by
/// re-reading the pinned document.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_old_pin_hydrates_after_a_new_revision() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let principal = harness.principal();
    let face = KnowledgeHydrationFace::new(scoped.clone());
    let doc = v1(MIND, ENTRY);

    let first = expect_ok(
        scoped.view(&scope, &doc, view(&["l0", "l1"])).await,
        "the v1 get",
    );
    let first_handle = first.outline.clone().expect("the v1 outline")[1].clone();

    harness.publish_update(MIND, ENTRY, SECOND_BODY, 1).await;
    let second = expect_ok(
        scoped.view(&scope, &doc, view(&["l0", "l1"])).await,
        "the v2 get",
    );
    assert_eq!(second.revision, 2);
    let second_handle = second.outline.clone().expect("the v2 outline")[1].clone();

    for (handle, expected) in [
        (&first_handle, compiled_sections(BODY)[1].1.clone()),
        (&second_handle, compiled_sections(SECOND_BODY)[1].1.clone()),
    ] {
        let served = expect_ok(
            hydrate_knowledge(
                &face,
                &principal,
                &scope,
                &json!({ "handles": [serde_json::to_value(handle).expect("serializes")] }),
            )
            .await,
            "the pinned handle",
        );
        assert_eq!(served.spans.len(), 1);
        assert_eq!(served.spans[0].text, expected);
    }
}

/// Fix 2: over the per-session handle bound the whole L1 request refuses with the named budget
/// reason, publishes nothing and never evicts the old pins.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_issuance_budget_refuses_new_issuance_and_keeps_old_pins() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let principal = harness.principal();
    let face = KnowledgeHydrationFace::new(scoped.clone());
    let catalog_face = KnowledgeViewFace::new(scoped.clone());
    let doc = v1(MIND, ENTRY);

    let first = expect_ok(
        scoped.view(&scope, &doc, view(&["l0", "l1"])).await,
        "the baseline get",
    );
    let first_handle = first.outline.clone().expect("the baseline outline")[0].clone();

    // One document with more sections than the session's compact-handle bound.
    let mut body = String::from(
        "---\ncanonical_path: docs/huge.md\nsummary: the huge document\n---\n\n# Huge\n\n",
    );
    for index in 0..16_385 {
        body.push_str(&format!(
            "## s{index} {{#s{index} kind=policy}}\n\ntext {index}\n\n"
        ));
    }
    harness.publish_document(MIND, "huge.doc", &body).await;
    let huge = v1(MIND, "huge.doc");

    let reject = expect_reject(
        scoped.view(&scope, &huge, view(&["l0", "l1"])).await,
        "the over-budget get",
    );
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    let details = reject.details.expect("the named budget refusal");
    assert_eq!(details["field"], json!("knowledge_view"));
    assert_eq!(details["reason"], json!("SESSION_ISSUANCE_BUDGET"));

    // Nothing from the refused request was published, and the old pin is intact.
    let reject = expect_reject(
        catalog_face
            .get_knowledge_view_section_catalog(&huge, 1)
            .await,
        "the refused request's key",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
    let served = expect_ok(
        hydrate_knowledge(
            &face,
            &principal,
            &scope,
            &json!({ "handles": [serde_json::to_value(&first_handle).expect("serializes")] }),
        )
        .await,
        "the old pin after the budget refusal",
    );
    assert_eq!(served.spans.len(), 1);
    assert_eq!(served.spans[0].text, compiled_sections(BODY)[0].1);

    // L0 is unaffected: it issues no handles.
    expect_ok(scoped.list(&scope, view(&["l0"])).await, "the l0 list");
}

/// I1: a document with no admitted/disclosed card answers absent on every standard path, and
/// its file-backed data is never returned; a visible document in the same collection still
/// serves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_document_without_an_admitted_card_answers_absent() {
    let harness = Harness::open().await;
    harness
        .publish_head_only(MIND, "hidden.doc", THIRD_BODY)
        .await;
    let scoped = harness.scoped();
    let scope = harness.scope(MIND);
    let hidden = v1(MIND, "hidden.doc");

    let reject = expect_reject(
        scoped.view(&scope, &hidden, view(&["l0", "l1"])).await,
        "the hidden document get",
    );
    assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
    assert!(reject.details.is_none(), "{reject:?}");

    let listed = expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "the standard list",
    );
    assert!(!ids(&listed).contains(&hidden.as_str()));
    assert!(ids(&listed).contains(&v1(MIND, ENTRY).as_str()));
    assert!(ids(&listed).contains(&v1(MIND, CARRIER_ENTRY_ID).as_str()));

    // The visible document's own get still serves.
    let served = expect_ok(
        scoped
            .view(&scope, &v1(MIND, ENTRY), view(&["l0", "l1"]))
            .await,
        "the visible document get",
    );
    assert_eq!(served.entry_id, v1(MIND, ENTRY));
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

/// V4–V6 and the issued-handle contract: an exact issued v1 handle hydrates; an altered or
/// unissued handle is the standard's single generic absence; the bounds are the library's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hydration_serves_exact_issued_handles_and_omits_every_other() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let principal = harness.principal();
    let face = KnowledgeHydrationFace::new(scoped.clone());
    let doc = v1(MIND, ENTRY);

    let view_entries = expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "the l1 list",
    );
    let document = item(&view_entries, &doc);
    let handles = document.outline.clone().expect("the outline");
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
    assert_eq!(served.spans[0].handle.entry_id, doc);
    assert_eq!(
        served.spans[0].text, sections[1].1,
        "the pinned section text"
    );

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
    absent.entry_id = v1(MIND, "absent");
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

    for handles in [json!([]), json!((0..1001).map(|index| json!({"entry_id": v1(MIND, &format!("absent-{index}")), "revision": 1, "section_id": "alpha", "label": "alpha", "byte_size": 0})).collect::<Vec<_>>())] {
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

/// V23–V24: the same local id and revision in two Minds issue distinct v1 ids, and both get and
/// list succeed in one session; each handle hydrates its own Mind's bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_minds_with_the_same_local_id_serve_distinct_views() {
    let harness = Harness::open().await;
    harness.seed_mind(SECOND_MIND, SECOND_BODY).await;
    let scoped = Arc::new(harness.scoped());
    let first_scope = harness.scope(MIND);
    let second_scope = harness.scope(SECOND_MIND);
    let principal = harness.principal();
    let first_id = v1(MIND, ENTRY);
    let second_id = v1(SECOND_MIND, ENTRY);

    let first = expect_ok(
        scoped
            .view(&first_scope, &first_id, view(&["l0", "l1"]))
            .await,
        "V23's first get",
    );
    let second = expect_ok(
        scoped
            .view(&second_scope, &second_id, view(&["l0", "l1"]))
            .await,
        "V23's second get",
    );
    assert_eq!(first.entry_id, first_id);
    assert_eq!(second.entry_id, second_id);
    let first_handles = first.outline.clone().expect("the first outline");
    let second_handles = second.outline.clone().expect("the second outline");
    assert_eq!(first_handles[1].section_id, second_handles[1].section_id);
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
        assert_eq!(served.spans.len(), 1);
        assert_eq!(served.spans[0].text, expected);
    }

    // WP2-QC-03: a facade sharing this table hydrates only its opened Mind's pins. The
    // session-wide face above still hydrates both Minds' handles.
    let mind = harness.mind(Arc::clone(&scoped)).await;
    let local = expect_ok(
        mind.knowledge_hydrate(vec![first_handles[1].clone()]).await,
        "the facade's local pin",
    );
    assert_eq!(local.spans.len(), 1);
    assert_eq!(local.spans[0].text, compiled_sections(BODY)[1].1);
    let sibling = expect_ok(
        mind.knowledge_hydrate(vec![second_handles[1].clone()])
            .await,
        "the facade's sibling pin",
    );
    assert!(
        sibling.spans.is_empty(),
        "a facade bound to MIND does not hydrate SECOND_MIND's pin"
    );

    // V24: both lists, every id under its own Mind's v1 prefix, carriers included.
    let first_list = expect_ok(
        scoped.list(&first_scope, view(&["l0", "l1"])).await,
        "V24's first list",
    );
    let second_list = expect_ok(
        scoped.list(&second_scope, view(&["l0", "l1"])).await,
        "V24's second list",
    );
    for entry in &first_list {
        assert!(entry
            .entry_id
            .starts_with(&format!("v1:{}:", encode_scope(MIND))));
    }
    for entry in &second_list {
        assert!(entry
            .entry_id
            .starts_with(&format!("v1:{}:", encode_scope(SECOND_MIND))));
    }
    assert!(ids(&first_list).contains(&v1(MIND, CARRIER_ENTRY_ID).as_str()));
    assert!(ids(&second_list).contains(&v1(SECOND_MIND, CARRIER_ENTRY_ID).as_str()));
}

fn encode_scope(scope: &str) -> String {
    // The encoded scope component of a v1 id for this fixture (ASCII ids).
    v1(scope, "x")
        .strip_prefix("v1:")
        .and_then(|rest| rest.split(':').next())
        .expect("the encoded scope component")
        .to_owned()
}

/// V26–V28: a standard get decodes before authorization and refuses bare, malformed and
/// cross-Mind ids by name, with no entry.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standard_get_refuses_non_canonical_or_cross_mind_ids() {
    let harness = Harness::open().await;
    harness.seed_mind(SECOND_MIND, SECOND_BODY).await;
    let scoped = harness.scoped();
    let scope = harness.scope(MIND);
    let request = view(&["l0"]);

    let long_entry = format!("v1:m:{}", "a".repeat(65));
    for entry_id in [
        "v1::d",
        "v1:m:",
        "v1:m:d:extra",
        "v1:M:d",
        "v1:m:d%6fc",
        "v1:m:d%2f",
        "v1:m:d%",
        "v1:m:d%zz",
        "v1:m:%FF",
        long_entry.as_str(),
    ] {
        let reject = expect_reject(
            scoped.view(&scope, entry_id, request.clone()).await,
            "V26's malformed id",
        );
        assert_identity(&reject, "entry_id", "ENTRY_ID_MALFORMED");
    }
    for entry_id in ["d", "v2:m:d"] {
        let reject = expect_reject(
            scoped.view(&scope, entry_id, request.clone()).await,
            "V27's bare id",
        );
        assert_identity(&reject, "entry_id", "ENTRY_ID_BARE");
    }
    let reject = expect_reject(
        scoped.view(&scope, &v1(SECOND_MIND, ENTRY), request).await,
        "V28's cross-Mind id",
    );
    assert_identity(&reject, "entry_id", "ENTRY_ID_SCOPE_MISMATCH");
}

/// V31: a hydrate handle with a bare or malformed entry id rejects the whole request by name.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hydration_refuses_bare_or_malformed_handle_ids() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    let principal = harness.principal();
    let face = KnowledgeHydrationFace::new(scoped);

    for (entry_id, reason) in [("d", "ENTRY_ID_BARE"), ("v1::x", "ENTRY_ID_MALFORMED")] {
        let reject = expect_reject(
            hydrate_knowledge(
                &face,
                &principal,
                &scope,
                &json!({ "handles": [{
                    "entry_id": entry_id,
                    "revision": 1,
                    "section_id": "alpha",
                    "label": "alpha",
                    "byte_size": 5,
                }] }),
            )
            .await,
            "V31's handle id",
        );
        assert_identity(&reject, "handles.entry_id", reason);
    }
}

/// V32: a 65-byte Mind id keeps its standard list; a 256-byte Mind id and a 65-byte local id
/// refuse it as unencodable; the bare list is unchanged in every case.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_wire_bounds_refuse_only_the_unencodable_list() {
    let long_mind = "s".repeat(65);
    let overlong_mind = "s".repeat(256);
    let long_local = "l".repeat(65);
    let harness = Harness::open().await;
    harness.create_mind(&long_mind).await;
    harness.create_mind(&overlong_mind).await;
    harness.seed_note(MIND, &long_local).await;
    let scoped = harness.scoped();

    let long_scope = harness.scope(&long_mind);
    let listed = expect_ok(
        scoped.list(&long_scope, view(&["l0"])).await,
        "V32's 65-byte Mind list",
    );
    let prefix = format!("v1:{}:", encode_scope(&long_mind));
    assert!(listed
        .iter()
        .all(|entry| entry.entry_id.starts_with(&prefix)));

    let overlong_scope = harness.scope(&overlong_mind);
    let reject = expect_reject(
        scoped.list(&overlong_scope, view(&["l0"])).await,
        "V32's 256-byte Mind list",
    );
    assert_identity(&reject, "entry_id", "ENTRY_ID_UNENCODABLE");
    // The bare list is unchanged: a collection past the 64-byte storage ref bound keeps the
    // store's own answer, exactly as at 1a036ae.
    let bare = expect_reject(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &overlong_scope).await,
        "V32's 256-byte Mind bare list",
    );
    assert_eq!(bare.code, SpokeRejectCode::InternalError);

    let reject = expect_reject(
        scoped.list(&harness.scope(MIND), view(&["l0"])).await,
        "V32's 65-byte local id list",
    );
    assert_identity(&reject, "entry_id", "ENTRY_ID_UNENCODABLE");
    let bare = expect_ok(
        ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &harness.scope(MIND)).await,
        "V32's 65-byte local id bare list",
    );
    let bare_ids: Vec<&str> = bare.iter().map(|entry| entry.entry_id.as_str()).collect();
    assert!(bare_ids.contains(&long_local.as_str()));
    assert!(bare_ids.contains(&CARRIER_ENTRY_ID));
}

/// V30: two independent runtimes with the same Mind id answer their own bytes under the same v1
/// id; M25 claims no cross-runtime uniqueness.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn two_runtimes_with_the_same_mind_id_are_independent() {
    let first = Harness::open_with(BODY).await;
    let second = Harness::open_with(THIRD_BODY).await;
    let first_scope = first.scope(MIND);
    let second_scope = second.scope(MIND);
    let identity = v1(MIND, ENTRY);
    let first_view = expect_ok(
        first
            .scoped()
            .view(&first_scope, &identity, view(&["l1"]))
            .await,
        "the first runtime's view",
    );
    let second_view = expect_ok(
        second
            .scoped()
            .view(&second_scope, &identity, view(&["l1"]))
            .await,
        "the second runtime's view",
    );
    assert_eq!(first_view.entry_id, identity);
    assert_eq!(second_view.entry_id, identity);
    let first_summary = first_view.summary.clone();
    let second_summary = second_view.summary.clone();
    assert_ne!(
        first_summary, second_summary,
        "each runtime answers its own bytes"
    );
}

/// V19–V20 and old-client preservation: a marked standard request retires the primary carriers
/// and refuses a mixed one; the same spellings keep the `1a036ae` answer without the demand.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_standard_view_retires_the_primary_carriers_and_refuses_mixing() {
    let harness = Harness::open().await;
    let scoped = harness.scoped();
    let view_levels = carrier_scope(harness.scope(MIND), "view_levels", json!(["l0"]));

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

    // A present empty retired member is still the retired primary spelling on both standard
    // operations, even though it carries no layer or handle.
    for member in ["view_levels", "span_handles"] {
        let empty = carrier_scope(harness.scope(MIND), member, json!([]));
        scoped.note_view_request();
        let reject = expect_reject(
            ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, &empty).await,
            "a standard list with an empty retired member",
        );
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{member}");
        assert_eq!(
            reject.details.expect("the named refusal")["reason"],
            json!("VIEW_CARRIER_RETIRED"),
            "{member}"
        );
        scoped.note_view_request();
        let reject = expect_reject(
            ScopedKnowledgePort::get_scoped_knowledge_entry(&scoped, &empty, ENTRY).await,
            "a standard get with an empty retired member",
        );
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{member}");
        assert_eq!(
            reject.details.expect("the named refusal")["reason"],
            json!("VIEW_CARRIER_RETIRED"),
            "{member}"
        );
    }
}

/// I-000269: the direct host `ScopedKnowledge::view`/`list` and the wire port methods share one
/// `view_request_refusal` gate, so both refuse a retired or mixed carrier scope identically.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn direct_host_and_wire_standard_views_refuse_the_same_carriers() {
    let harness = Harness::open().await;
    let scoped = harness.scoped();
    let scope = harness.scope(MIND);
    let retired = carrier_scope(scope.clone(), "view_levels", json!(["l0"]));
    let mixed = carrier_scope(
        scope,
        "document_ref",
        json!({ "collection": knowledge_collection_of(&MindId::new(MIND)), "entry_id": ENTRY }),
    );
    for (label, carrier) in [("retired", &retired), ("mixed", &mixed)] {
        let direct_list = expect_reject(
            scoped.list(carrier, view(&["l0"])).await,
            &format!("direct {label} list"),
        );
        scoped.note_view_request();
        let wire_list = expect_reject(
            ScopedKnowledgePort::list_scoped_knowledge_entries(&scoped, carrier).await,
            &format!("wire {label} list"),
        );
        assert_eq!(
            direct_list, wire_list,
            "{label}: direct and wire list refusals agree"
        );

        let entry_id = v1(MIND, ENTRY);
        let direct_view = expect_reject(
            scoped.view(carrier, &entry_id, view(&["l0"])).await,
            &format!("direct {label} view"),
        );
        scoped.note_view_request();
        let wire_view = expect_reject(
            ScopedKnowledgePort::get_scoped_knowledge_entry(&scoped, carrier, ENTRY).await,
            &format!("wire {label} view"),
        );
        assert_eq!(
            direct_view, wire_view,
            "{label}: direct and wire view refusals agree"
        );
    }
}

/// The committed `1a036ae`-cohort fixtures: the same convention the signed loopback reads.
const M25_CONFORMANCE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/tests/fixtures/m25/conformance"
);
/// V21's golden: one `AssembleResponse` success packet from the standard path.
const V21_GOLDEN: &str = "v21-standard-assemble-packet.json";

fn m25_golden(name: &str) -> Vec<u8> {
    std::fs::read(std::path::Path::new(M25_CONFORMANCE).join(name))
        .unwrap_or_else(|error| panic!("read the {name} fixture: {error}"))
}

/// The recorded packet with the one member every assemble mints replaced, so a live response is
/// comparable with the golden. Nothing else is normalized.
fn masked_packet(response: &AssembleResponse) -> Value {
    let mut value = serde_json::to_value(response).expect("the assemble response serializes");
    let path = if value.get("packet").is_some_and(Value::is_object) {
        "/packet"
    } else {
        ""
    };
    let Some(packet) = value.pointer_mut(path).and_then(Value::as_object_mut) else {
        panic!("the assemble packet is an object");
    };
    assert!(
        packet.contains_key("packet_id"),
        "the assemble packet names itself"
    );
    packet.insert("packet_id".to_owned(), json!("<minted>"));
    value
}

/// V21: the standard assemble packet is proven with a test-only minimal baseline port over the
/// issued catalog; the runtime never composes or serves that baseline, and the served packet is
/// the committed `AssembleResponse` golden modulo its minted packet id.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_standard_assemble_packet_is_proven_without_a_served_baseline() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let scope = harness.scope(MIND);
    expect_ok(
        scoped.list(&scope, view(&["l0", "l1"])).await,
        "issue the view catalog",
    );
    let identity = v1(MIND, ENTRY);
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
            entry_id: identity.clone(),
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
    let packet = match &served {
        AssembleResponse::Variant0 { packet, .. } => packet,
        other => panic!("the assemble answered an error: {other:?}"),
    };
    let assembled = packet
        .entries
        .iter()
        .find(|candidate| candidate.entry_id.as_str() == identity)
        .expect("the document reaches the packet");
    assert_eq!(
        serde_json::to_value(&assembled.layers).expect("serializes"),
        json!(["l0", "l1"]),
        "V21: the packet entry carries both layers"
    );
    assert_eq!(
        assembled.outline.as_ref().map(|outline| outline.len()),
        Some(compiled_sections(BODY).len())
    );
    assert_eq!(assembled.revision, Some(1));
    assert_eq!(assembled.summary.as_deref(), Some("the cohort document"));

    let golden: AssembleResponse =
        serde_json::from_slice(&m25_golden(V21_GOLDEN)).expect("V21's golden decodes");
    assert_eq!(
        masked_packet(&served),
        masked_packet(&golden),
        "V21: the served packet is the committed golden"
    );
}

/// V21 as generated DTOs: the committed golden's bytes decode with the pinned types, its
/// `AssembleEntry` members are verified, and it re-encodes byte for byte.
#[test]
fn assemble_packet_golden_round_trips_through_generated_types() {
    let bytes = m25_golden(V21_GOLDEN);
    let response: AssembleResponse =
        serde_json::from_slice(&bytes).expect("V21's golden decodes as AssembleResponse");
    let packet = match &response {
        AssembleResponse::Variant0 { packet, extensions } => {
            assert!(extensions.is_none(), "V21: the bare success packet");
            packet
        }
        other => panic!("V21's golden is a success packet: {other:?}"),
    };
    assert!(!packet.packet_id.is_empty(), "the packet names itself");
    let document = packet
        .entries
        .iter()
        .find(|entry| entry.entry_id == v1(MIND, ENTRY))
        .expect("the document reaches the golden packet");
    assert_eq!(
        serde_json::to_value(&document.layers).expect("serializes"),
        json!(["l0", "l1"]),
        "V21: the golden entry carries both layers"
    );
    assert_eq!(
        document.outline.as_ref().map(|outline| outline.len()),
        Some(compiled_sections(BODY).len())
    );
    assert_eq!(document.revision, Some(1));
    assert_eq!(document.summary.as_deref(), Some("the cohort document"));
    assert_eq!(
        serde_json::to_vec(&response).expect("V21 re-encodes"),
        bytes,
        "V21's golden re-encodes byte for byte"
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

/// The document entry a gate put submits: the write address rides in the `mindcore` namespace.
fn gate_document_entry(entry_id: &str, request_id: &str, document: Option<&str>) -> KnowledgeEntry {
    let mut host = serde_json::Map::new();
    host.insert("request_id".to_owned(), json!(request_id));
    if let Some(document) = document {
        host.insert("document".to_owned(), json!(document));
    }
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "spec",
        "canonical_name": entry_id,
        "status": "confirmed",
        "body": {},
        "extensions": { "mindcore": Value::Object(host) },
    }))
    .expect("the document entry matches the schema")
}

fn assert_not_authorized<T: std::fmt::Debug>(result: SpokeResult<T>) {
    match result {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
            assert!(
                reject.details.is_none(),
                "the fixed refusal carries no details"
            );
        }
        SpokeResult::Ok(value) => panic!("an unauthenticated Mind served {value:?}"),
    }
}

/// The eight facade methods run on the Mind the handle opened: view, list and hydration of the
/// standard face, then the retained container, history, delete and receipt, each delegating to
/// the same `ScopedKnowledge` entry the SPOKE tool handler calls. A handle opened without an
/// authenticated composition answers the fixed `NOT_AUTHORIZED` before any read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_mind_facade_serves_the_scoped_surface_from_its_own_scope() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let mind = harness.mind(Arc::clone(&scoped)).await;
    let doc = v1(MIND, ENTRY);
    let sections = compiled_sections(BODY);

    let view = expect_ok(
        mind.knowledge_view(&doc, vec![KnowledgeViewLayer::L0, KnowledgeViewLayer::L1])
            .await,
        "the facade standard view",
    );
    assert_eq!(view.entry_id, doc);
    let outline = view.outline.expect("the l1 outline");
    assert_eq!(outline.len(), sections.len(), "one handle per section");

    let hydrated = expect_ok(
        mind.knowledge_hydrate(outline).await,
        "the facade hydration",
    );
    assert_eq!(hydrated.spans.len(), sections.len());
    for (span, (_, text)) in hydrated.spans.iter().zip(sections.iter()) {
        assert_eq!(&span.text, text, "the pinned section text");
    }

    let listed = expect_ok(
        mind.knowledge_view_list(vec![KnowledgeViewLayer::L0]).await,
        "the facade standard list",
    );
    assert_eq!(
        ids(&listed),
        vec![v1(MIND, CARRIER_ENTRY_ID).as_str(), doc.as_str()]
    );

    let container = expect_ok(
        mind.knowledge_container_view(None, "docs", vec![ViewLayer::L0, ViewLayer::L1], None)
            .await,
        "the facade container view",
    );
    assert_eq!(container.card.canonical_path, "docs");
    assert!(
        container
            .children
            .iter()
            .any(|child| child.canonical_path == "docs/cohort.md"),
        "the document is a child of its container"
    );
    assert!(!container.truncated, "the fixture fits the L1 budget");

    let collection = knowledge_collection_of(&MindId::new(MIND));
    let document = DocumentRef {
        collection: collection.clone(),
        entry_id: ENTRY.to_owned(),
    };
    let history = expect_ok(
        mind.knowledge_history_get(&document, 1).await,
        "the facade history read",
    );
    assert_eq!(history["revision"], json!(1));
    assert_eq!(history["entity_id"], json!(ENTRY));
    assert!(
        history["bytes"]
            .as_str()
            .expect("the replayed bytes")
            .contains("first alpha text"),
        "the first version's bytes"
    );

    expect_ok(
        mindcore_runtime::spoke::entry::activation::activate(&harness.connection).await,
        "the tenant's knowledge claims",
    );
    let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&harness.authorities)));
    let gate_port = MindKnowledgePort::new(
        Arc::clone(&harness.authorities),
        Arc::clone(&harness.repos),
        Arc::new(SplitKnowledgePort::new(
            Arc::clone(&harness.authorities),
            routed.clone(),
            Arc::clone(&harness.repos),
        )),
        routed,
    );
    expect_ok(
        gate_port
            .put_scoped_knowledge_entry(
                &harness.scope(MIND),
                gate_document_entry("spec.third", "gate-create", Some(GATE_BODY)),
                None,
            )
            .await,
        "a document put through the write gate",
    );
    let third = DocumentRef {
        collection,
        entry_id: "spec.third".to_owned(),
    };
    let deleted = expect_ok(
        mind.knowledge_delete_document(&third, "facade-delete")
            .await,
        "the facade delete",
    );
    let tombstone = deleted.to_value();
    assert_eq!(tombstone["status"], json!("deleted"));
    assert_eq!(tombstone["entry_id"], json!("spec.third"));

    let receipt = expect_ok(
        mind.knowledge_write_receipt("facade-delete", None).await,
        "the facade receipt",
    );
    assert!(
        matches!(receipt.receipt, Receipt::Committed(_)),
        "the delete's receipt is committed"
    );
}

/// The combined invalid request keeps the original empty-path refusal on every entry: the wire
/// helper, the typed shared method and the facade must not let the layer check run first.
#[tokio::test]
async fn an_empty_container_path_precedes_layer_validation() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let mind = harness.mind(Arc::clone(&scoped)).await;
    let scope = harness.scope(MIND);

    let wire = expect_reject(
        carrier::read_container_view(&harness.port, &scope, None, "", &["l2".to_owned()], None)
            .await,
        "the wire container read",
    );
    let typed = expect_reject(
        scoped
            .container(&scope, None, "", &[ViewLayer::L2], None)
            .await,
        "the typed container read",
    );
    let facade = expect_reject(
        mind.knowledge_container_view(None, "", vec![ViewLayer::L2], None)
            .await,
        "the facade container read",
    );
    for reject in [wire, typed, facade] {
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            reject.message,
            "read_container_view requires a container path"
        );
        assert!(
            reject.details.is_none(),
            "the empty-path refusal carries no details"
        );
    }
}

#[tokio::test]
async fn an_unauthenticated_mind_refuses_every_facade_method_without_details() {
    let harness = Harness::open_empty().await;
    let caller = CallerId::new(OWNER);
    let mind = expect_ok(
        Mind::open(&harness.mind_store, &caller, &MindId::new(MIND)).await,
        "the registry handle",
    );
    let document = DocumentRef {
        collection: knowledge_collection_of(&MindId::new(MIND)),
        entry_id: ENTRY.to_owned(),
    };

    assert_not_authorized(
        mind.knowledge_view(&v1(MIND, ENTRY), vec![KnowledgeViewLayer::L0])
            .await,
    );
    assert_not_authorized(mind.knowledge_view_list(vec![KnowledgeViewLayer::L0]).await);
    assert_not_authorized(mind.knowledge_hydrate(Vec::new()).await);
    assert_not_authorized(
        mind.knowledge_container_view(None, "docs", vec![ViewLayer::L0], None)
            .await,
    );
    assert_not_authorized(mind.knowledge_history_get(&document, 1).await);
    assert_not_authorized(mind.knowledge_delete_document(&document, "r1").await);
    assert_not_authorized(mind.knowledge_write_receipt("r1", None).await);
    assert_not_authorized(mind.assemble_frame(json!({})).await);
}

/// WP2-QC-02: an opened handle runs the live Mind admission before it interprets a v1 id. With a
/// live grant a bare id keeps its identity refusal; after the last grant is revoked the same
/// request answers the fixed target-free `NOT_AUTHORIZED`, with no details.
#[tokio::test]
async fn an_opened_mind_keeps_live_admission_before_identity_checks() {
    let harness = Harness::open().await;
    let scoped = Arc::new(harness.scoped());
    let mind = harness.mind(Arc::clone(&scoped)).await;
    let bare = "not-a-v1-id";
    let malformed = "v1::x";

    // Live-grant control: admission passes and the identity refusal still runs.
    let control = expect_reject(
        mind.knowledge_view(bare, vec![KnowledgeViewLayer::L0])
            .await,
        "the live-grant bare id",
    );
    assert_identity(&control, "entry_id", "ENTRY_ID_BARE");

    // The receipt lookups share the same live admission: they answer while the grant lives.
    assert!(
        expect_ok(
            mind.memory_write_receipt("knowledge.put", "never-seen")
                .await,
            "the live memory receipt",
        )
        .is_none(),
        "a key the owner never used has no memory receipt"
    );
    expect_ok(
        mind.knowledge_write_receipt("never-seen", None).await,
        "the live knowledge receipt",
    );
    expect_ok(
        mind.document_write_receipt("never-seen", None).await,
        "the live document receipt",
    );

    sqlx::query("UPDATE memory_grants SET revoked_at = ? WHERE space_id = ?")
        .bind(NOW)
        .bind(MIND)
        .execute(
            &mut *harness
                .connection
                .acquire()
                .await
                .expect("the store's connection"),
        )
        .await
        .expect("revoke the grants");

    for entry_id in [bare, malformed] {
        let refused = expect_reject(
            mind.knowledge_view(entry_id, vec![KnowledgeViewLayer::L0])
                .await,
            "the revoked bare or malformed id",
        );
        assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
        assert!(
            refused.details.is_none(),
            "the admission refusal names nothing"
        );
    }
    let listed = expect_reject(
        mind.knowledge_view_list(vec![KnowledgeViewLayer::L0]).await,
        "the revoked list",
    );
    assert_eq!(listed.code, SpokeRejectCode::NotAuthorized);
    assert!(listed.details.is_none());

    // Every receipt lookup re-reads the live grants and refuses before reading any row.
    for (label, reject) in [
        (
            "memory",
            expect_reject(
                mind.memory_write_receipt("knowledge.put", "never-seen")
                    .await,
                "the revoked memory receipt",
            ),
        ),
        (
            "knowledge",
            expect_reject(
                mind.knowledge_write_receipt("never-seen", None).await,
                "the revoked knowledge receipt",
            ),
        ),
        (
            "document",
            expect_reject(
                mind.document_write_receipt("never-seen", None).await,
                "the revoked document receipt",
            ),
        ),
    ] {
        assert_eq!(
            reject.code,
            SpokeRejectCode::NotAuthorized,
            "the {label} receipt"
        );
        assert!(
            reject.details.is_none(),
            "the {label} refusal names nothing"
        );
    }

    let handle: HydrationHandle = serde_json::from_value(json!({
        "entry_id": "not-a-v1-id", "revision": 1, "section_id": "alpha",
        "label": "alpha", "byte_size": 0
    }))
    .expect("a hydration handle");
    let hydrated = expect_reject(
        mind.knowledge_hydrate(vec![handle]).await,
        "the revoked hydration",
    );
    assert_eq!(hydrated.code, SpokeRejectCode::NotAuthorized);
    assert!(hydrated.details.is_none());
}

/// WP2-QC-08: one selection rule under the wire and typed inputs: empty, `l2`, first-seen dedup
/// and the first invalid token in request order.
#[test]
fn container_selection_is_one_rule_for_wire_and_typed_inputs() {
    let wire = |layers: &[&str]| {
        let layers: Vec<String> = layers.iter().map(|layer| (*layer).to_owned()).collect();
        carrier::container_layers(&layers)
    };
    assert_eq!(
        wire(&[]).expect_err("empty selection").message,
        "the request names no view layer"
    );
    assert_eq!(
        wire(&["l1", "l0", "l1"]).expect("first-seen dedup"),
        vec![ViewLayer::L1, ViewLayer::L0]
    );
    assert_eq!(
        wire(&["l2"]).expect_err("l2").message,
        "a container view serves l0 and l1 only; l2 is a document section"
    );
    assert_eq!(
        wire(&["bogus", "l2"])
            .expect_err("first invalid token")
            .message,
        "the host serves l0, l1 and l2, not bogus"
    );
    assert_eq!(
        wire(&["l2", "bogus"])
            .expect_err("l2 before the invalid token")
            .message,
        "a container view serves l0 and l1 only; l2 is a document section"
    );

    assert!(carrier::container_selection(&[]).is_err());
    assert_eq!(
        carrier::container_selection(&[ViewLayer::L1, ViewLayer::L0, ViewLayer::L1])
            .expect("first-seen dedup"),
        vec![ViewLayer::L1, ViewLayer::L0]
    );
    assert!(carrier::container_selection(&[ViewLayer::L2]).is_err());
}
