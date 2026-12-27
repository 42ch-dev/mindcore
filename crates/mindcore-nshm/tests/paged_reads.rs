//! Paged reads through the Native Shell handle: a collection past its 512-row bound, the opaque
//! cursors that refuse instead of restarting, and the Memory pages beside them.
//!
//! Every journey seeds its rows through the ordinary `mindcore-runtime` facade, tears that
//! composition down, and then reads the same authority through the handle a host actually opens —
//! so a page proves the exported surface, not a private shortcut. A cursor minted in one client
//! session is continued in the next, which is what a host does between renders.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mindcore_nshm::{
    AssembleMindFrameInput, CandidateStatusKind, CandidatesListInput, CaptureWriteRequest,
    ContextPackView, EnsureSubjectInput, FrameEmbeddingIdentity, FrameRetrievalInput,
    FrameVectorQuery, GrantRevokeInput, KnowledgeEntryPageView, KnowledgeListPageOptions,
    KnowledgePutWriteRequest, KnowledgeReadPlan, MindHandle, MindcoreClient, OpenClientOptions,
    OpenModeKind, RecallContextInput, RecallInput, RecordsListInput, ReviewWriteRequest,
    VectorQueryInput,
};
use mindcore_runtime::minds::{self, CreateMind, ProfileInput};
use mindcore_runtime::{
    CallerId, HostServices, KnowledgeEntry, MemoryGrantsGrantRequest, MemoryGrantsRevokeRequest,
    MemoryRecordsCreateRequest, MemoryRecordsDeleteRequest, MemorySubjectsEnsureRequest, Mind,
    MindId, MindStore, SpokeResult, TenantAuthorities, TenantDb, TenantRepos, activation,
    journal_dir,
};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const READER: &str = "caller_two";
const SUBJECT: &str = "subject_one";
const MIND: &str = "mn_q06";
const OTHER: &str = "mn_other";
/// The rows past the bounded list's 512-entry contract.
const ROWS: u32 = 513;
/// The page this walk uses: not the maximum, so the bound itself is what ends the last page.
const PAGE: u32 = 200;
/// The subject's records: one page of two and a page of one.
const RECORDS: [&str; 3] = ["memory one", "memory two", "memory three"];

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// The code, message and details of one structured refusal.
fn refusal(error: JsError) -> (String, String, JsonValue) {
    let JsError::Fields(fields) = error else {
        panic!("expected a structured refusal, got {error:?}");
    };
    let mut code = None;
    let mut details = JsonValue::Null;
    for (name, value) in &fields.fields {
        match *name {
            "code" => code = value.as_str().map(str::to_owned),
            "details" => details = value.clone(),
            _ => {}
        }
    }
    (code.expect("a refusal code"), fields.message, details)
}

/// The refusal code one call answered.
fn code(error: JsError) -> String {
    refusal(error).0
}

/// One activated tenant's authority store, its repositories and its tenant connection: what a
/// seeding or mutating phase between two reads opens and closes.
struct Runtime {
    store: MindStore,
    tenant: Arc<TenantDb>,
    repos: Arc<TenantRepos>,
}

impl Runtime {
    async fn open(root: &Path) -> Self {
        let authorities = Arc::new(ok(TenantAuthorities::open(root.to_path_buf()).await));
        let tenant = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(activation::activate(&tenant.connection).await);
        let store = MindStore::from_tenant(&tenant, HostServices::single_threaded());
        Self {
            store,
            tenant,
            repos,
        }
    }

    async fn create_mind(&self, id: &str) -> String {
        let request = CreateMind {
            mind_id: Some(MindId::new(id)),
            display_name: None,
            owner: CallerId::new(OWNER),
        };
        let mind = ok(minds::create(&self.store, &request).await);
        mind.id.as_str().to_owned()
    }

    /// Releases every connection the phase opened, so the next client may claim the database.
    async fn close(self) {
        self.store.close().await;
        let _ = self.tenant.connection.close().await;
        drop(self.repos);
    }
}

/// One seeded authority root: the Minds it holds and the carrier row of the paged Mind.
struct Seeded {
    _dir: TempDir,
    root: PathBuf,
    mind: String,
    other: String,
    carrier: String,
}

impl Seeded {
    /// Every live row the paged Mind holds: the written rows and the carrier, in ascending order.
    fn expected(&self) -> Vec<String> {
        let mut ids: Vec<String> = (0..ROWS).map(|index| format!("ke_{index:04}")).collect();
        ids.push(self.carrier.clone());
        ids.sort();
        ids
    }

    /// Every row `recall_context` packs: the written rows, without the registered carrier.
    fn expected_recall(&self) -> Vec<String> {
        (0..ROWS).map(|index| format!("ke_{index:04}")).collect()
    }
}

/// One confirmed row with a source anchor, the shape a public fact put carries.
fn row(entry_id: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "character",
        "canonical_name": format!("row {entry_id}"),
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": {"mindcore": {}},
        },
    }))
    .expect("a valid knowledge row")
}

fn subject_ensure(space: &str) -> MemorySubjectsEnsureRequest {
    subject_ensure_for(space, SUBJECT)
}

fn subject_ensure_for(space: &str, subject: &str) -> MemorySubjectsEnsureRequest {
    serde_json::from_value(json!({ "space_id": space, "subject_id": subject }))
        .expect("an ensure request")
}

fn record_create(space: &str, key: &str, text: &str) -> MemoryRecordsCreateRequest {
    record_create_for(space, SUBJECT, key, text)
}

fn record_create_for(
    space: &str,
    subject: &str,
    key: &str,
    text: &str,
) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "subject_id": subject,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
    }))
    .expect("a record creation request")
}

/// One fact reference in the shape the settlement stores on a record.
fn fact(document: &str, start: u64, end: u64) -> JsonValue {
    json!({
        "documentId": document,
        "version": 1,
        "byteStart": start,
        "byteEnd": end,
        "digest": "a".repeat(64),
    })
}

/// One Knowledge row whose source anchor carries the settlement's reference set, or an older row
/// whose anchor carries none.
fn evidence_row(entry_id: &str, facts: Option<JsonValue>) -> KnowledgeEntry {
    let quote_span = match facts {
        Some(facts) => json!({
            "byte_start": 10,
            "byte_end": 30,
            "as_of": "10 月 22 日",
            "facts": facts,
            "prior": [],
        }),
        None => json!({}),
    };
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "fact",
        "canonical_name": format!("fact {entry_id}"),
        "status": "confirmed",
        "body": {"summary": "a settled claim"},
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": "docs/spec.d1",
            "span": {"start": 10, "end": 30},
            "extensions": {
                "archive": {"quote_span": {"as_of": "old", "facts": [fact("foreign", 1, 5)]}},
                "mindcore": {"quote_span": quote_span},
            },
        },
    }))
    .expect("a valid knowledge row")
}

fn evidence_record(
    space: &str,
    key: &str,
    text: &str,
    anchors: JsonValue,
) -> MemoryRecordsCreateRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": text },
        "scope": { "visibility": "shared" },
        "idempotency_key": key,
        "anchors": anchors,
    }))
    .expect("a record creation request")
}

/// One current-view judgment record under the given settlement metadata and citations.
fn judgment(
    carrier: &str,
    record_id: &str,
    target: &str,
    evidence: JsonValue,
    metadata: JsonValue,
    method: &str,
) -> JsonValue {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {"kind": "knowledge_entry", "namespace": "mindcore", "id": carrier},
        "target": {
            "carrier": {"kind": "knowledge_entry", "namespace": "mindcore", "id": carrier},
            "target_id": target,
            "kind": "proposition",
        },
        "assessor": {"kind": "principal", "namespace": "mindcore", "id": OWNER},
        "assessor_role": "holder_self_report",
        "basis": {"kind": "evidence", "evidence": evidence},
        "assessment_context": {"context_id": MIND},
        "assessed_at": "2026-11-20T09:00:00Z",
        "effective_at": "2026-11-20T09:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": method,
            "calibration": "uncalibrated",
        },
        "extensions": {"mindcore": metadata},
    })
}

/// The first textual member of that name anywhere in one answer.
fn find_text(value: &JsonValue, name: &str) -> Option<String> {
    match value {
        JsonValue::Object(members) => members
            .get(name)
            .and_then(JsonValue::as_str)
            .map(str::to_owned)
            .or_else(|| members.values().find_map(|value| find_text(value, name))),
        JsonValue::Array(items) => items.iter().find_map(|value| find_text(value, name)),
        _ => None,
    }
}

fn grant_request(space: &str, principal: &str, key: &str) -> MemoryGrantsGrantRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "principal_id": principal,
        "capabilities": ["knowledge_read"],
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("a grant issuance request")
}

fn grant_revoke(space: &str, grant_id: &str) -> MemoryGrantsRevokeRequest {
    serde_json::from_value(json!({
        "space_id": space,
        "grant_id": grant_id,
        "expected_revision": 1,
        "idempotency_key": "g-reader-revoke",
    }))
    .expect("a grant revocation request")
}

/// Issues one `knowledge_read` grant and answers its id.
async fn grant(mind: &Mind, space: &str, principal: &str, key: &str) -> String {
    let answer = serde_json::to_value(ok(mind
        .issue_grant(&grant_request(space, principal, key))
        .await))
    .expect("the grant answer prints");
    answer["result"]["grant_id"]
        .as_str()
        .expect("the grant answer names the grant")
        .to_owned()
}

/// Issues one grant whose capabilities the test chooses, and answers its id.
async fn grant_capabilities(
    mind: &Mind,
    space: &str,
    principal: &str,
    capabilities: &[&str],
    key: &str,
) -> String {
    let request: MemoryGrantsGrantRequest = serde_json::from_value(json!({
        "space_id": space,
        "principal_id": principal,
        "capabilities": capabilities,
        "context_ids": [],
        "shared_access": false,
        "idempotency_key": key,
    }))
    .expect("a grant issuance request");
    let answer = serde_json::to_value(ok(mind.issue_grant(&request).await))
        .expect("the grant answer prints");
    answer["result"]["grant_id"]
        .as_str()
        .expect("the grant answer names the grant")
        .to_owned()
}

/// Seeds the collection past the bound, the subject's records and the reader's grant, then
/// releases the database.
async fn seed() -> Seeded {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let runtime = Runtime::open(&root).await;
    let mind = ok(minds::create(
        &runtime.store,
        &CreateMind {
            mind_id: Some(MindId::new(MIND)),
            display_name: Some("Paged".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await)
    .id
    .as_str()
    .to_owned();
    let other = ok(minds::create(
        &runtime.store,
        &CreateMind {
            mind_id: Some(MindId::new(OTHER)),
            display_name: Some("Other".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await)
    .id
    .as_str()
    .to_owned();
    // A record write settles through the durable journal the host owns, as a served host has one.
    std::fs::create_dir_all(root.join("journal")).expect("the journal root the host owns");
    let owner = ok(Mind::open(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(mind.clone()),
    )
    .await)
    .with_journal_publisher(journal_dir(root.join("journal")));
    let carrier = owner.carrier_entry_id().to_owned();
    for index in 0..ROWS {
        ok(owner
            .knowledge_put(
                row(&format!("ke_{index:04}")),
                None,
                &format!("seed-{index:04}"),
            )
            .await);
    }
    ok(owner.ensure_subject(&subject_ensure(&mind)).await);
    for (index, text) in RECORDS.iter().enumerate() {
        ok(owner
            .create_record(&record_create(&mind, &format!("r-{index}"), text))
            .await);
    }
    grant(&owner, &mind, READER, "g-reader-1").await;
    runtime.close().await;
    Seeded {
        _dir: dir,
        root,
        mind,
        other,
        carrier,
    }
}

/// Writes one more row through the runtime, moving the collection's snapshot.
async fn write_late_row(seeded: &Seeded) {
    let runtime = Runtime::open(&seeded.root).await;
    let owner = ok(Mind::open(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(seeded.mind.clone()),
    )
    .await);
    ok(owner.knowledge_put(row("ke_late"), None, "seed-late").await);
    runtime.close().await;
}

/// Revokes the reader's grant and issues it again: the admission stays open while the set of
/// covering grants a cursor binds moves under it.
async fn move_reader_grant(seeded: &Seeded) {
    let runtime = Runtime::open(&seeded.root).await;
    let owner = ok(Mind::open(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(seeded.mind.clone()),
    )
    .await);
    let listed = serde_json::to_value(ok(owner
        .list_grants(
            &serde_json::from_value(json!({"space_id": seeded.mind, "principal_id": READER}))
                .expect("a grant list request"),
        )
        .await))
    .expect("the grant list answer prints");
    let grant_id = listed["grants"]
        .as_array()
        .expect("a grant page")
        .first()
        .and_then(|grant| grant["grant_id"].as_str())
        .expect("the reader's grant")
        .to_owned();
    ok(owner
        .revoke_grant(&grant_revoke(&seeded.mind, &grant_id))
        .await);
    grant(&owner, &seeded.mind, READER, "g-reader-2").await;
    runtime.close().await;
}

fn options(root: &Path, principal: &str) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: TENANT.to_owned(),
        principal_id: principal.to_owned(),
        journal_dir: None,
        adoption_route: None,
        mode: None,
    }
}

async fn client(root: &Path, principal: &str) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(options(root, principal))
            .await
            .expect("the client opens"),
    )
}

/// Ends one session the way a host does: the handle releases its Mind, then the client awaits its
/// workers' exit and releases the store's owner token, so the next client may claim the same root.
///
/// Dropping the Rust values is not enough: a Native Shell instance is disposed by the engine, and
/// a dropped client keeps the physical database claimed.
async fn close_session(handle: Instance<MindHandle>, client: Instance<MindcoreClient>) {
    handle.with_mut(|handle| handle.close());
    MindcoreClient::close(client)
        .await
        .expect("the client closes and releases its authority database");
}

async fn open_handle(client: &Instance<MindcoreClient>, mind: &str) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind(client.clone(), mind.to_owned())
            .await
            .expect("the Mind opens"),
    )
}

async fn page(
    handle: &Instance<MindHandle>,
    limit: u32,
    cursor: Option<&str>,
) -> Result<KnowledgeEntryPageView, JsError> {
    MindHandle::knowledge_list_page(
        handle.clone(),
        KnowledgeListPageOptions {
            limit,
            cursor: cursor.map(str::to_owned),
        },
    )
    .await
}

/// Every id one handle's page path visits, in answer order.
async fn walk(handle: &Instance<MindHandle>, limit: u32, pages: usize) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..pages {
        let answers = page(handle, limit, cursor.as_deref())
            .await
            .expect("the page reads");
        ids.extend(
            answers
                .entries
                .iter()
                .map(|entry| entry.entry_id.clone())
                .collect::<Vec<_>>(),
        );
        match answers.next_cursor {
            Some(next) => {
                assert!(
                    !answers.entries.is_empty(),
                    "a continued page is never empty"
                );
                assert_ne!(
                    cursor.as_deref(),
                    Some(next.as_str()),
                    "the cursor advances"
                );
                cursor = Some(next);
            }
            None => return ids,
        }
    }
    panic!("the walk did not end within its page bound");
}

/// One `kp1.` cursor with a bound digest replaced: well-formed, canonical, and naming another
/// read than the one it is used for.
fn mutated(cursor: &str, member: &str) -> String {
    let marker = format!("\"{member}\":\"");
    let start = cursor.find(&marker).expect("the cursor binds the member") + marker.len();
    let mut bytes = cursor.as_bytes().to_vec();
    bytes[start] = if bytes[start] == b'0' { b'1' } else { b'0' };
    String::from_utf8(bytes).expect("the cursor stays UTF-8")
}

#[tokio::test]
async fn carrier_append_accepts_a_json_round_trip_but_not_a_rewritten_judgment() {
    let dir = TempDir::new().expect("temporary root");
    let client = client(dir.path(), OWNER).await;
    MindcoreClient::create_mind(
        client.clone(),
        Some(mindcore_nshm::CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: None,
        }),
    )
    .await
    .expect("create Mind");
    let handle = open_handle(&client, MIND).await;
    let id = handle.with(|mind| mind.carrier_entry_id());
    let carrier = MindHandle::knowledge_get(handle.clone(), id.clone(), None)
        .await
        .expect("read initial carrier");
    let put = |key: &str, revision, records: JsonValue| {
        MindHandle::knowledge_put_carrier(
            handle.clone(),
            mindcore_nshm::KnowledgePutCarrierWriteRequest {
                idempotency_key: key.to_owned(),
                expected_base_revision: revision,
                entry: json!({
                    "schema_version": 1,
                    "entry_id": id,
                    "entry_type": carrier.entry_type,
                    "canonical_name": carrier.canonical_name,
                    "status": carrier.status,
                    "body": carrier.body,
                    "modules": {"cognition": {
                        "records": records, "world_facts": [], "extensions": {},
                    }},
                    "extensions": carrier.extensions,
                }),
            },
        )
    };
    let evidence = json!([{"kind": "memory_record", "namespace": "mindcore", "id": "rec_one"}]);
    let mut original = judgment(
        &id,
        "cog_first",
        "prop_first",
        evidence.clone(),
        json!({"run_id": "run.first", "batch": 0}),
        "ingest_judgment",
    );
    original["q"]["value"] = json!(1.0);
    put("first", carrier.revision, json!([original]))
        .await
        .expect("commit the production-shaped judgment");

    let base = MindHandle::knowledge_get(handle.clone(), id.clone(), None)
        .await
        .expect("read committed records");
    let mut records = base.modules["cognition"]["records"].clone();
    assert_eq!(records[0], original);
    // JSON.stringify emits the integral probability as 1 rather than 1.0.
    records[0]["q"]["value"] = json!(1);
    let next = judgment(
        &id,
        "cog_next",
        "prop_next",
        evidence,
        json!({}),
        "read_bound",
    );
    records.as_array_mut().expect("records").push(next.clone());
    for (key, path, value) in [
        ("probability", "/0/q/value", json!(0.9999999999999999)),
        ("citation", "/0/basis/evidence/0/id", json!("rec_other")),
        (
            "forged",
            "/0/extensions/mindcore",
            json!({"run_id": "run.first", "batch": 0, "extra": true}),
        ),
    ] {
        let mut changed = records.clone();
        *changed.pointer_mut(path).expect("existing field") = value;
        let error = put(key, base.revision, changed).await.expect_err(key);
        assert_eq!(code(error), "INVALID_INPUT", "{key}");
    }

    let updated = put("append", base.revision, records)
        .await
        .expect("append after the JSON round trip");
    let expected = json!([original, next]);
    assert_eq!(updated.entry.modules["cognition"]["records"], expected);
    let reread = MindHandle::knowledge_get(handle.clone(), id.clone(), None)
        .await
        .expect("read appended carrier");
    assert_eq!(
        reread.revision,
        Some(base.revision.expect("base revision") + 1)
    );
    assert_eq!(reread.modules["cognition"]["records"], expected);
    close_session(handle, client).await;
}

#[tokio::test]
async fn settlement_evidence_is_projected_and_an_older_record_reads_null() {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let runtime = Runtime::open(&root).await;
    let mind = runtime.create_mind(MIND).await;
    std::fs::create_dir_all(root.join("journal")).expect("the journal root the host owns");
    let owner = ok(Mind::open(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(mind.clone()),
    )
    .await)
    .with_journal_publisher(journal_dir(root.join("journal")));
    let facts = json!([fact("spec.d1", 10, 30), fact("spec.d1", 40, 60)]);
    let mut no_summary = evidence_row("ke_no_summary", Some(facts.clone()));
    no_summary.body.summary = None;
    ok(owner
        .knowledge_put(no_summary, None, "seed-no-summary")
        .await);
    let mut blank_summary = evidence_row("ke_blank_summary", Some(facts.clone()));
    blank_summary.body.summary = Some("  ".to_owned());
    ok(owner
        .knowledge_put(blank_summary, None, "seed-blank-summary")
        .await);
    ok(owner
        .knowledge_put(
            evidence_row("ke_evidence", Some(facts.clone())),
            None,
            "seed-evidence",
        )
        .await);
    ok(owner
        .knowledge_put(evidence_row("ke_older", None), None, "seed-older")
        .await);
    ok(owner.ensure_subject(&subject_ensure(&mind)).await);
    let anchor = json!({
        "schema_version": 1,
        "source_id": "spec.d1",
        "span": {"start": 70, "end": 90},
        "extensions": {"mindcore": {"quote_span": {
            "byte_start": 70,
            "byte_end": 90,
            "as_of": "10 月 22 日",
            "facts": [fact("spec.d1", 70, 90), fact("spec.d1", 61, 66)],
        }}},
    });
    let created = ok(owner
        .create_record(&evidence_record(
            &mind,
            "r-evidence",
            "a settled item",
            json!([anchor]),
        ))
        .await);
    let created = serde_json::to_value(&created).expect("the record answer prints");
    let memory_id = find_text(&created, "record_id").expect("the record id");
    let legacy = json!({
        "schema_version": 1,
        "source_id": "legacy",
        "span": {"start": 1, "end": 5},
        "extensions": {},
    });
    ok(owner
        .create_record(&evidence_record(
            &mind,
            "r-older",
            "an older item",
            json!([legacy, anchor]),
        ))
        .await);
    let mut deleted_anchor = anchor;
    deleted_anchor["source_id"] = json!("spec.deleted");
    deleted_anchor["extensions"]["mindcore"]["quote_span"]["facts"] =
        json!([fact("spec.deleted", 70, 90)]);
    let deleted = ok(owner
        .create_record(&evidence_record(
            &mind,
            "r-deleted",
            "a deleted item",
            json!([deleted_anchor]),
        ))
        .await);
    let deleted_id = find_text(&json!(deleted), "record_id").expect("the record id");
    let delete: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
        "space_id": mind,
        "record_id": deleted_id,
        "expected_revision": 1,
        "idempotency_key": "delete-evidence",
    }))
    .expect("a record deletion request");
    ok(owner.delete_record(&delete).await);
    // The deleted citation remains on the judgment but must contribute no facts.
    let carrier = ok(owner.knowledge_get(owner.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier holds a revision");
    let carrier_id = carrier.entry_id.clone();
    let mut carrier_json = serde_json::to_value(&carrier).expect("the carrier prints");
    carrier_json["modules"]["cognition"] = json!({
        "records": [
            judgment(
                &carrier_id,
                "cog_perspective",
                "prop_gate",
                json!([
                    {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_evidence"},
                    {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_no_summary"},
                    {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_blank_summary"},
                    {"kind": "memory_record", "namespace": "mindcore", "id": memory_id},
                    {"kind": "memory_record", "namespace": "mindcore", "id": deleted_id},
                    {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_evidence"},
                    {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_missing"},
                    {"kind": "memory_record", "namespace": "mindcore", "id": "rec_missing"},
                ]),
                json!({
                    "run_id": "run-evidence",
                    "batch": 0,
                    "as_of": "10 月 22 日",
                    "statement": "the station recorded the trees",
                    "as_of_span": {
                        "document_id": "spec.d1",
                        "version": 1,
                        "digest": "a".repeat(64),
                        "byte_start": 900,
                        "byte_end": 940,
                    },
                }),
                "ingest_judgment",
            ),
            judgment(
                &carrier_id,
                "cog_older",
                "prop_old",
                json!([
                    {"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_evidence"},
                ]),
                json!({}),
                "two_witness_reports",
            ),
        ],
        "world_facts": [],
        "extensions": {},
    });
    let entry: KnowledgeEntry = serde_json::from_value(carrier_json).expect("the carrier entry");
    ok(owner
        .knowledge_put_carrier(entry, Some(revision), "carrier-evidence")
        .await);
    runtime.close().await;

    let client = client(&root, OWNER).await;
    let handle = open_handle(&client, &mind).await;

    // One entry crosses its settlement references, and the same row on a page does too.
    let entry = MindHandle::knowledge_get(handle.clone(), "ke_evidence".to_owned(), None)
        .await
        .expect("the settled row reads");
    let evidence = entry.evidence.expect("the settlement references cross");
    assert_eq!(evidence.len(), 2);
    assert_eq!(evidence[0].document_id, "spec.d1");
    assert_eq!(evidence[0].version, 1);
    assert_eq!((evidence[0].byte_start, evidence[0].byte_end), (10, 30));
    assert_eq!(evidence[1].byte_start, 40);
    assert_eq!(evidence[0].digest, "a".repeat(64));
    let first_page = page(&handle, 10, None).await.expect("the page reads");
    let paged = first_page
        .entries
        .iter()
        .find(|entry| entry.entry_id == "ke_evidence")
        .expect("the settled row is on the page");
    assert_eq!(
        paged.evidence.as_ref().map(Vec::len),
        Some(2),
        "the page carries the same projection"
    );
    for id in ["ke_no_summary", "ke_blank_summary"] {
        let entry = MindHandle::knowledge_get(handle.clone(), id.to_owned(), None)
            .await
            .expect("the summary-less settled row reads");
        let evidence = entry
            .evidence
            .expect("the anchor alone carries the evidence");
        assert_eq!(evidence.len(), 2, "{id}");
        assert_eq!((evidence[0].byte_start, evidence[0].byte_end), (10, 30));
        assert_eq!(evidence[1].byte_start, 40);
        let summary = entry
            .body
            .get("summary")
            .and_then(JsonValue::as_str)
            .map(str::trim);
        assert_eq!(
            summary,
            if id == "ke_no_summary" {
                None
            } else {
                Some("")
            }
        );
        let summary_page = page(&handle, 10, None).await.expect("the page reads");
        let paged = summary_page
            .entries
            .iter()
            .find(|entry| entry.entry_id == id)
            .expect("the summary-less settled row is on the page");
        assert_eq!(paged.evidence.as_ref().map(Vec::len), Some(2), "{id}");
    }

    // An entry settled before the reference-set contract answers null, not an empty set.
    let older = MindHandle::knowledge_get(handle.clone(), "ke_older".to_owned(), None)
        .await
        .expect("the older row reads");
    assert!(older.evidence.is_none(), "no stored reference set");

    // The perspective judgment's evidence is the fact set of the items it cites, deduplicated and
    // resolved through this caller's own reads; the date span stays where settlement wrote it.
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read answers")
        .expect("the carrier holds judgments");
    let current = cognition
        .records
        .iter()
        .find(|record| record["record_id"] == "cog_perspective")
        .expect("the perspective judgment is current");
    let evidence = current["evidence"]
        .as_array()
        .expect("the judgment carries its supporting facts");
    assert_eq!(
        evidence,
        &[
            fact("spec.d1", 10, 30),
            fact("spec.d1", 40, 60),
            fact("spec.d1", 70, 90),
            fact("spec.d1", 61, 66),
        ],
        "keep first citation order and every fact in settlement order"
    );
    assert_eq!(
        current["extensions"]["mindcore"]["as_of_span"]["byte_start"],
        json!(900),
        "the date stays where settlement wrote it"
    );
    assert_eq!(
        current["basis"]["evidence"].as_array().map(Vec::len),
        Some(8),
        "the citations themselves stay visible, present or not"
    );
    let older = cognition
        .records
        .iter()
        .find(|record| record["record_id"] == "cog_older")
        .expect("the older belief is current too");
    assert!(
        older["evidence"].is_null(),
        "a record without settlement metadata answers null and borrows nothing"
    );

    // An authorized audit list retains provenance but must not revive deleted evidence.
    let records = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: Some(true),
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("the records list answers");
    let with_facts = records
        .records
        .iter()
        .find(|record| {
            record.content.get("text").and_then(JsonValue::as_str) == Some("a settled item")
        })
        .expect("the settled record is listed");
    let refs = with_facts
        .evidence
        .as_ref()
        .expect("the complete capture set");
    assert_eq!(refs.len(), 2);
    assert_eq!((refs[0].byte_start, refs[1].byte_start), (70, 61));
    let deleted = records
        .records
        .iter()
        .find(|record| record.record_id == deleted_id)
        .expect("the owner sees the tombstone");
    assert!(deleted.tombstone.is_some());
    assert!(deleted.evidence.is_none());
    let audit = &deleted.provenance["anchors"][0];
    assert_eq!(audit["source_id"], deleted_anchor["source_id"]);
    assert_eq!(audit["extensions"], deleted_anchor["extensions"]);
    assert_eq!(audit["span"]["start"].as_f64(), Some(70.0));
    assert_eq!(audit["span"]["end"].as_f64(), Some(90.0));
    let older_record = records
        .records
        .iter()
        .find(|record| {
            record.content.get("text").and_then(JsonValue::as_str) == Some("an older item")
        })
        .expect("the older record is listed");
    assert!(
        older_record.evidence.is_none(),
        "a later anchor cannot substitute for the legacy first anchor"
    );

    close_session(handle, client).await;
}

#[tokio::test]
async fn the_profile_subject_selector_reads_the_saved_definition_subject() {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let runtime = Runtime::open(&root).await;
    let mind = runtime.create_mind(MIND).await;
    let other = runtime.create_mind(OTHER).await;
    std::fs::create_dir_all(root.join("journal")).expect("the journal root the host owns");
    let owner = ok(Mind::open(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(mind.clone()),
    )
    .await)
    .with_journal_publisher(journal_dir(root.join("journal")));
    let profile = ok(minds::save_profile(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(mind.clone()),
        &ProfileInput {
            name: "白湖科考站".to_owned(),
            tags: vec![],
            description: None,
            aliases: vec![],
        },
    )
    .await);
    let subject = profile.subject_id.clone();
    ok(owner
        .ensure_subject(&subject_ensure_for(&mind, &subject))
        .await);
    ok(owner
        .ensure_subject(&subject_ensure_for(&mind, OWNER))
        .await);
    ok(owner
        .create_record(&record_create_for(
            &mind,
            &subject,
            "r-profile-1",
            "the entity's first memory",
        ))
        .await);
    ok(owner
        .create_record(&record_create_for(
            &mind,
            &subject,
            "r-profile-2",
            "the entity's second memory",
        ))
        .await);
    ok(owner
        .create_record(&record_create_for(
            &mind,
            OWNER,
            "r-caller",
            "the caller's own memory",
        ))
        .await);
    grant_capabilities(&owner, &mind, READER, &["recall"], "g-reader-profile").await;
    runtime.close().await;

    let client = client(&root, OWNER).await;
    let handle = open_handle(&client, &mind).await;
    let page = |profile_subject: Option<bool>,
                subject_id: Option<&str>,
                limit: Option<u32>,
                cursor: Option<String>| {
        MindHandle::records_list(
            handle.clone(),
            RecordsListInput {
                subject_id: subject_id.map(str::to_owned),
                profile_subject,
                scope: None,
                include_tombstoned: None,
                limit,
                cursor,
            },
        )
    };

    // The caller default stays the authenticated principal.
    let own = page(None, None, None, None)
        .await
        .expect("the default page reads");
    assert_eq!(own.records.len(), 1);
    assert_eq!(
        own.records[0].content["text"],
        json!("the caller's own memory")
    );

    // The selected profile subject answers only the definition's primary subject.
    let selected = page(Some(true), None, None, None)
        .await
        .expect("the profile page reads");
    assert_eq!(selected.records.len(), 2);
    assert!(
        selected
            .records
            .iter()
            .all(|record| record.subject_id == subject)
    );
    assert!(
        selected
            .records
            .iter()
            .all(|record| record.content["text"] != json!("the caller's own memory"))
    );

    // The two selectors are exclusive.
    let (code, _, details) = refusal(
        page(Some(true), Some(OWNER), None, None)
            .await
            .expect_err("both selectors are refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "SUBJECT_SELECTION_INVALID");

    // A Mind without a definition answers PROFILE_ABSENT, never an empty page.
    let undefined = open_handle(&client, &other).await;
    let (code, _, details) = refusal(
        MindHandle::records_list(
            undefined,
            RecordsListInput {
                subject_id: None,
                profile_subject: Some(true),
                scope: None,
                include_tombstoned: None,
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect_err("no definition is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PROFILE_ABSENT");

    // A cursor minted for the profile subject never continues the caller-default subject.
    let cursor = page(Some(true), None, Some(1), None)
        .await
        .expect("the first profile page reads")
        .next_cursor
        .expect("the profile page continues");
    let (code, _, _) = refusal(
        page(None, None, Some(1), Some(cursor))
            .await
            .expect_err("a cross-subject cursor is refused"),
    );
    assert_eq!(code, "CURSOR_INVALID");

    // Another principal reads the profile subject through its own authorized profile read.
    let reader = Instance::new(
        MindcoreClient::open_mind_as(client.clone(), mind.clone(), READER.to_owned())
            .await
            .expect("the reader opens"),
    );
    let readable = MindHandle::records_list(
        reader.clone(),
        RecordsListInput {
            subject_id: None,
            profile_subject: Some(true),
            scope: None,
            include_tombstoned: None,
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("the reader's profile page reads");
    assert_eq!(readable.records.len(), 2);

    // Revoking that grant closes the profile read, and the refusal is not an empty page.
    let listed = MindHandle::list_grants(handle.clone(), None)
        .await
        .expect("the owner lists grants");
    let row = listed
        .grants
        .iter()
        .find(|grant| grant.principal_id == READER)
        .expect("the reader grant is listed");
    MindHandle::revoke_grant(
        handle.clone(),
        GrantRevokeInput {
            grant_id: row.grant_id.clone(),
            expected_revision: row.revision,
            idempotency_key: "g-reader-profile-revoke".to_owned(),
        },
    )
    .await
    .expect("the owner revokes the reader grant");
    let (code, _, _) = refusal(
        MindHandle::records_list(
            reader,
            RecordsListInput {
                subject_id: None,
                profile_subject: Some(true),
                scope: None,
                include_tombstoned: None,
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect_err("a revoked reader cannot resolve the profile"),
    );
    assert_eq!(code, "NOT_FOUND");

    close_session(handle, client).await;
}

#[tokio::test]
async fn every_authorized_append_is_retained_and_the_current_selection_is_separate() {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let runtime = Runtime::open(&root).await;
    let mind = runtime.create_mind(MIND).await;
    let owner = ok(Mind::open(
        &runtime.store,
        &CallerId::new(OWNER),
        &MindId::new(mind.clone()),
    )
    .await);
    ok(owner
        .knowledge_put(
            evidence_row("ke_old", Some(json!([fact("spec.d1", 100, 120)]))),
            None,
            "seed-old",
        )
        .await);
    ok(owner
        .knowledge_put(
            evidence_row("ke_new", Some(json!([fact("spec.d2", 200, 220)]))),
            None,
            "seed-new",
        )
        .await);
    let carrier = ok(owner.knowledge_get(owner.carrier_entry_id(), None).await);
    let revision = carrier.revision.expect("the carrier holds a revision");
    let carrier_id = carrier.entry_id.clone();
    let mut carrier_json = serde_json::to_value(&carrier).expect("the carrier prints");
    carrier_json["modules"]["cognition"] = json!({
        "records": [
            judgment(
                &carrier_id,
                "cog_old",
                "prop_nets",
                json!([{"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_old"}]),
                json!({
                    "run_id": "run-old",
                    "batch": 0,
                    "as_of": "10 月 22 日",
                    "statement": "the nets stayed out",
                    "as_of_span": {
                        "document_id": "spec.d1",
                        "version": 1,
                        "digest": "a".repeat(64),
                        "byte_start": 900,
                        "byte_end": 940,
                    },
                }),
                "ingest_judgment",
            ),
            judgment(
                &carrier_id,
                "cog_new",
                "prop_nets",
                json!([{"kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_new"}]),
                json!({
                    "run_id": "run-new",
                    "batch": 0,
                    "as_of": "11 月 21 日",
                    "statement": "the nets came in",
                    "as_of_span": {
                        "document_id": "spec.d2",
                        "version": 1,
                        "digest": "b".repeat(64),
                        "byte_start": 950,
                        "byte_end": 990,
                    },
                    "supersedes": "cog_old",
                }),
                "ingest_judgment",
            ),
        ],
        "world_facts": [],
        "extensions": {},
    });
    let entry: KnowledgeEntry = serde_json::from_value(carrier_json).expect("the carrier entry");
    ok(owner
        .knowledge_put_carrier(entry, Some(revision), "carrier-supersession")
        .await);
    runtime.close().await;

    let client = client(&root, OWNER).await;
    let handle = open_handle(&client, &mind).await;
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("the cognition read answers")
        .expect("the carrier holds judgments");

    // Every authorized append is retained, each with the public evidence of the item it cites.
    let old = cognition
        .records
        .iter()
        .find(|record| record["record_id"] == "cog_old")
        .expect("the superseded judgment is still a record");
    let new = cognition
        .records
        .iter()
        .find(|record| record["record_id"] == "cog_new")
        .expect("the superseding judgment is a record");
    let old_evidence = old["evidence"]
        .as_array()
        .expect("the old judgment carries its facts");
    let new_evidence = new["evidence"]
        .as_array()
        .expect("the new judgment carries its facts");
    assert_eq!(old_evidence[0]["byteStart"], json!(100));
    assert_eq!(new_evidence[0]["byteStart"], json!(200));
    assert_ne!(
        old_evidence, new_evidence,
        "the two views cite different facts"
    );

    // The current selection is the separate mind state: the target's assessment chain keeps the
    // append order, so the last assessment is the current judgment whose evidence is `cog_new`.
    let assessments: Vec<&JsonValue> = cognition.mind_state["cognition"]["items"]
        .as_array()
        .expect("the mind state carries its items")
        .iter()
        .flat_map(|item| item["assessments"].as_array().into_iter().flatten())
        .collect();
    assert_eq!(
        assessments.len(),
        2,
        "the current selection retains the chain of assessments"
    );
    assert_eq!(
        assessments[1]["extensions"]["mindcore"]["run_id"],
        json!("run-new"),
        "the last assessment is the current judgment"
    );
    assert_eq!(
        assessments[1]["extensions"]["mindcore"]["statement"],
        json!("the nets came in")
    );
    assert_eq!(
        assessments[0]["extensions"]["mindcore"]["run_id"],
        json!("run-old"),
        "the earlier judgment stays in the chain"
    );

    close_session(handle, client).await;
}

#[tokio::test]
async fn every_knowledge_row_past_the_collection_bound_is_paged_exactly_once() {
    let seeded = seed().await;
    let client = client(&seeded.root, OWNER).await;
    let handle = open_handle(&client, &seeded.mind).await;

    assert_eq!(
        walk(&handle, PAGE, 4).await,
        seeded.expected(),
        "every live row exactly once, in ascending id order"
    );

    // One entry reads as its stored fields, and an id the collection does not hold refuses.
    let entry = MindHandle::knowledge_get(handle.clone(), "ke_0000".to_owned(), None)
        .await
        .expect("the written row reads");
    assert_eq!(entry.entry_id, "ke_0000");
    assert_eq!(entry.canonical_name, "row ke_0000");
    assert_eq!(entry.entry_type, "character");
    assert_eq!(entry.status, "confirmed");
    assert_eq!(entry.revision, Some(1));
    assert_eq!(
        entry
            .source_anchor
            .as_ref()
            .and_then(|anchor| anchor.get("source_id")),
        Some(&JsonValue::String("docs/ke_0000".to_owned())),
        "the stored anchor crosses untouched"
    );
    assert_eq!(
        code(
            MindHandle::knowledge_get(handle.clone(), "ke_missing".to_owned(), None)
                .await
                .expect_err("an absent entry is refused")
        ),
        "KNOWLEDGE_ENTRY_NOT_FOUND"
    );

    // A Mind that has judged nothing answers no cognition rather than an empty record.
    assert!(
        MindHandle::cognition_read(handle.clone())
            .await
            .expect("the cognition read answers")
            .is_none()
    );

    // The page bound is the collection's, not the caller's: outside `1..=512` is its own refusal.
    for limit in [0, 513] {
        let refused = refusal(
            page(&handle, limit, None)
                .await
                .expect_err("the limit is refused"),
        );
        assert_eq!(refused.0, "INVALID_INPUT", "limit {limit}: {}", refused.1);
        assert!(
            refused.1.contains("512"),
            "the refusal names the bound: {}",
            refused.1
        );
    }

    // A cursor outside the grammar is the authority's own refusal.
    assert_eq!(
        code(
            page(&handle, PAGE, Some("kp1.not-json"))
                .await
                .expect_err("a malformed cursor is refused")
        ),
        "CURSOR_INVALID"
    );

    // A cursor names the Mind that minted it.
    let cursor = page(&handle, 2, None)
        .await
        .expect("the first page reads")
        .next_cursor
        .expect("the read continues");
    let other = open_handle(&client, &seeded.other).await;
    assert_eq!(
        code(
            page(&other, 2, Some(&cursor))
                .await
                .expect_err("another Mind cannot continue this page")
        ),
        "CURSOR_INVALID"
    );
}

#[tokio::test]
async fn a_cursor_moves_with_its_caller_its_predicate_and_its_grants() {
    let seeded = seed().await;

    // A cursor minted before the collection moved.
    let owner_client = client(&seeded.root, OWNER).await;
    let owner = open_handle(&owner_client, &seeded.mind).await;
    let stale = page(&owner, 2, None)
        .await
        .expect("the first page reads")
        .next_cursor
        .expect("the read continues");
    close_session(owner, owner_client).await;

    write_late_row(&seeded).await;

    // The same caller continues after a row arrived: the snapshot moved, so the cursor refuses
    // rather than skipping the row it never saw.
    let owner_client = client(&seeded.root, OWNER).await;
    let owner = open_handle(&owner_client, &seeded.mind).await;
    assert_eq!(
        code(
            page(&owner, 2, Some(&stale))
                .await
                .expect_err("a moved snapshot refuses the cursor")
        ),
        "CURSOR_INVALID"
    );

    // A cursor whose bound predicate is not this read's refuses on that binding alone.
    let fresh = page(&owner, 2, None)
        .await
        .expect("a fresh page reads")
        .next_cursor
        .expect("the read continues");
    assert_eq!(
        code(
            page(&owner, 2, Some(&mutated(&fresh, "predicate_digest")))
                .await
                .expect_err("a changed predicate refuses the cursor")
        ),
        "CURSOR_INVALID"
    );
    close_session(owner, owner_client).await;

    // Another admitted caller cannot continue this caller's page, and mints its own.
    let reader_client = client(&seeded.root, READER).await;
    let reader = open_handle(&reader_client, &seeded.mind).await;
    assert_eq!(
        code(
            page(&reader, 2, Some(&fresh))
                .await
                .expect_err("another caller cannot continue this page")
        ),
        "CURSOR_INVALID"
    );
    let reader_cursor = page(&reader, 2, None)
        .await
        .expect("the reader's first page reads")
        .next_cursor
        .expect("the reader's read continues");
    close_session(reader, reader_client).await;

    // The reader keeps read admission while the covering grant it was admitted under is replaced.
    move_reader_grant(&seeded).await;

    let reader_client = client(&seeded.root, READER).await;
    let reader = open_handle(&reader_client, &seeded.mind).await;
    assert_eq!(
        code(
            page(&reader, 2, Some(&reader_cursor))
                .await
                .expect_err("a moved grant set refuses the cursor")
        ),
        "CURSOR_INVALID",
        "a replaced covering grant moves the snapshot the cursor binds"
    );
    close_session(reader, reader_client).await;
}

/// One context-pack request over the seeded subject, with the plan the caller plans.
fn pack_input(
    max_tokens: u32,
    knowledge: Option<KnowledgeReadPlan>,
    knowledge_reserve: Option<u32>,
) -> RecallContextInput {
    RecallContextInput {
        recall: RecallInput {
            subject: SUBJECT.to_owned(),
            selection: json!({"mode": "subject_all"}),
            max_items: 1,
            max_bytes: None,
            query: None,
            cursor: None,
        },
        max_tokens,
        knowledge,
        knowledge_reserve,
    }
}

/// The ids one pack carries, in pack order.
fn packed(pack: &ContextPackView) -> Vec<String> {
    pack.knowledge
        .iter()
        .map(|entry| entry.entry_id.clone())
        .collect()
}

/// The context pack reads the whole collection past the list bound: a 513-row Mind packs without
/// `COLLECTION_OVER_CAPACITY`, deterministically, and continues the `kp1.` cursor a
/// `knowledgeListPage` minted until the snapshot moves.
#[tokio::test]
async fn a_context_pack_serves_every_row_past_the_bound_and_follows_its_cursor() {
    let seeded = seed().await;
    let owner_client = client(&seeded.root, OWNER).await;
    let handle = open_handle(&owner_client, &seeded.mind).await;

    // No plan: the whole collection, page by page, under a budget that fits all of it.
    let pack = MindHandle::recall_context(handle.clone(), pack_input(200_000, None, None))
        .await
        .expect("a collection past the bound packs without refusing");
    assert_eq!(
        packed(&pack),
        seeded.expected_recall(),
        "every admitted row except the registered carrier exactly once, in entry-id order"
    );
    assert_eq!(pack.records.len(), 1, "the Memory page takes its own bound");
    assert!(pack.tokens_used > 0, "the pack reports what it charged");

    let again = MindHandle::recall_context(handle.clone(), pack_input(200_000, None, None))
        .await
        .expect("the same read packs the same way");
    assert_eq!(packed(&again), packed(&pack), "the pack is deterministic");
    assert_eq!(again.tokens_used, pack.tokens_used);

    // A page's own cursor continues the pack, from the row it named.
    let first = page(&handle, 2, None).await.expect("the first page reads");
    let after = first
        .entries
        .last()
        .expect("a first page row")
        .entry_id
        .clone();
    let cursor = first.next_cursor.clone().expect("the read continues");
    let continued = MindHandle::recall_context(
        handle.clone(),
        pack_input(
            200_000,
            Some(KnowledgeReadPlan {
                page_size: Some(2),
                cursor: Some(cursor.clone()),
            }),
            None,
        ),
    )
    .await
    .expect("the cursor continues the pack");
    assert_eq!(
        packed(&continued),
        seeded
            .expected_recall()
            .into_iter()
            .filter(|entry_id| entry_id > &after)
            .collect::<Vec<_>>(),
        "the pack starts after the row the cursor named"
    );

    // The plan's own bounds are the collection's.
    for (max_tokens, page_size) in [(0u32, None), (200_000, Some(0u32)), (200_000, Some(513u32))] {
        let refused = refusal(
            MindHandle::recall_context(
                handle.clone(),
                pack_input(
                    max_tokens,
                    page_size.map(|page_size| KnowledgeReadPlan {
                        page_size: Some(page_size),
                        cursor: None,
                    }),
                    None,
                ),
            )
            .await
            .expect_err("the plan bound is refused"),
        );
        assert_eq!(
            refused.0, "INVALID_INPUT",
            "maxTokens {max_tokens}, pageSize {page_size:?}: {}",
            refused.1
        );
    }

    // A malformed cursor, and a cursor whose binding was replaced, are the authority's refusal.
    for refused in [
        KnowledgeReadPlan {
            page_size: Some(2),
            cursor: Some("kp1.not-json".to_owned()),
        },
        KnowledgeReadPlan {
            page_size: Some(2),
            cursor: Some(mutated(&cursor, "predicate_digest")),
        },
    ] {
        assert_eq!(
            code(
                MindHandle::recall_context(
                    handle.clone(),
                    pack_input(200_000, Some(refused), None),
                )
                .await
                .expect_err("a foreign cursor is refused")
            ),
            "CURSOR_INVALID"
        );
    }

    // A row written between the two reads moves the snapshot the cursor binds.
    close_session(handle, owner_client).await;
    write_late_row(&seeded).await;
    let owner_client = client(&seeded.root, OWNER).await;
    let handle = open_handle(&owner_client, &seeded.mind).await;
    assert_eq!(
        code(
            MindHandle::recall_context(
                handle.clone(),
                pack_input(
                    200_000,
                    Some(KnowledgeReadPlan {
                        page_size: Some(2),
                        cursor: Some(cursor),
                    }),
                    None,
                ),
            )
            .await
            .expect_err("a moved snapshot refuses the cursor")
        ),
        "CURSOR_INVALID",
        "a moved snapshot refuses the cursor instead of restarting or skipping"
    );
}

/// The texts one page answered, as the records carry them.
fn texts(records: &[mindcore_nshm::MemoryRecordView]) -> Vec<String> {
    records
        .iter()
        .map(|record| {
            record.content["text"]
                .as_str()
                .expect("a record carries its text")
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn memory_pages_walk_every_record_once() {
    let seeded = seed().await;
    let client = client(&seeded.root, OWNER).await;
    let handle = open_handle(&client, &seeded.mind).await;

    let mut seen: Vec<String> = Vec::new();
    let mut cursor: Option<String> = None;
    for step in 0..2 {
        let answers = MindHandle::recall(
            handle.clone(),
            RecallInput {
                subject: SUBJECT.to_owned(),
                selection: json!({"mode": "subject_all"}),
                max_items: 2,
                max_bytes: None,
                query: None,
                cursor: cursor.clone(),
            },
        )
        .await
        .expect("the recall page reads");
        let answered = texts(&answers.records);
        seen.extend(answered.clone());
        if step == 0 {
            assert_eq!(answered.len(), 2, "the page takes its own bound");
            assert!(answers.truncated, "the budget cut the authorized set");
            cursor = Some(answers.next_cursor.expect("the recall continues"));
        } else {
            assert_eq!(answered.len(), 1, "the last page takes what is left");
            assert!(!answers.truncated, "the last page is the whole remainder");
            assert!(answers.next_cursor.is_none(), "the recall ends");
        }
    }
    seen.sort();
    assert_eq!(
        seen,
        ["memory one", "memory three", "memory two"],
        "every record exactly once"
    );

    // A record page carries the stored record's typed fields beside its bags.
    let listed = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: Some(2),
            cursor: None,
        },
    )
    .await
    .expect("the record list reads");
    assert_eq!(listed.records.len(), 2, "the page takes its own bound");
    for record in &listed.records {
        assert_eq!(record.space_id, seeded.mind);
        assert_eq!(record.subject_id, SUBJECT);
        assert_eq!(record.kind, "fact");
        assert_eq!(record.revision, 1);
        assert!(record.tombstone.is_none(), "a live record has no tombstone");
        assert!(!record.created_at.is_empty());
    }
    let mut seen = texts(&listed.records);
    let next = listed.next_cursor.expect("the list continues");
    let rest = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: Some(2),
            cursor: Some(next),
        },
    )
    .await
    .expect("the next record page reads");
    assert!(rest.next_cursor.is_none(), "the list ends");
    seen.extend(texts(&rest.records));
    seen.sort();
    assert_eq!(
        seen,
        ["memory one", "memory three", "memory two"],
        "every record exactly once"
    );

    // An absent subject names the handle's own principal, which holds no record here.
    let own = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: None,
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("the principal's own list reads");
    assert!(own.records.is_empty(), "the caller holds no record");

    // Both Memory reads keep the authority's own page bound — `MemoryAdapter`'s 100, never the
    // Knowledge collection's 512 — and the same cursor refusal.
    let wide = MindHandle::recall(
        handle.clone(),
        RecallInput {
            subject: SUBJECT.to_owned(),
            selection: json!({"mode": "subject_all"}),
            max_items: 100,
            max_bytes: None,
            query: None,
            cursor: None,
        },
    )
    .await
    .expect("the authority's whole page bound is served");
    assert_eq!(
        wide.records.len(),
        RECORDS.len(),
        "every record fits its page"
    );
    let wide = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: Some(100),
            cursor: None,
        },
    )
    .await
    .expect("the authority's whole page bound is served");
    assert_eq!(
        wide.records.len(),
        RECORDS.len(),
        "every record fits its page"
    );
    for max_items in [0, 101] {
        let refused = refusal(
            MindHandle::recall(
                handle.clone(),
                RecallInput {
                    subject: SUBJECT.to_owned(),
                    selection: json!({"mode": "subject_all"}),
                    max_items,
                    max_bytes: None,
                    query: None,
                    cursor: None,
                },
            )
            .await
            .expect_err("the recall bound is refused"),
        );
        assert_eq!(refused.0, "INVALID_INPUT", "maxItems {max_items}");
        assert!(refused.1.contains("100"), "{}", refused.1);
    }
    for limit in [0, 101] {
        assert_eq!(
            code(
                MindHandle::records_list(
                    handle.clone(),
                    RecordsListInput {
                        subject_id: Some(SUBJECT.to_owned()),
                        profile_subject: None,
                        scope: None,
                        include_tombstoned: None,
                        limit: Some(limit),
                        cursor: None,
                    },
                )
                .await
                .expect_err("the list bound is refused")
            ),
            "INVALID_INPUT",
            "limit {limit}"
        );
    }
    assert_eq!(
        code(
            MindHandle::recall(
                handle.clone(),
                RecallInput {
                    subject: SUBJECT.to_owned(),
                    selection: json!({"mode": "subject_all"}),
                    max_items: 2,
                    max_bytes: None,
                    query: None,
                    cursor: Some("not-a-cursor".to_owned()),
                },
            )
            .await
            .expect_err("a foreign recall cursor is refused")
        ),
        "CURSOR_INVALID"
    );
    assert_eq!(
        code(
            MindHandle::records_list(
                handle.clone(),
                RecordsListInput {
                    subject_id: Some(SUBJECT.to_owned()),
                    profile_subject: None,
                    scope: None,
                    include_tombstoned: None,
                    limit: None,
                    cursor: Some("not-a-cursor".to_owned()),
                },
            )
            .await
            .expect_err("a foreign list cursor is refused")
        ),
        "CURSOR_INVALID"
    );
}

#[tokio::test]
async fn recall_context_50_50_default_and_explicit_knowledge_reserve() {
    let dir = TempDir::new().expect("a temporary authority root");
    let root = dir.path().join("authority");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("create journal dir");
    let owner_client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: Some(journal.display().to_string()),
            adoption_route: None,
            mode: None,
        })
        .await
        .expect("the client opens"),
    );
    let mind = MindcoreClient::create_mind(owner_client.clone(), None)
        .await
        .expect("create mind");
    let handle = open_handle(&owner_client, &mind.id).await;

    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("ensure subject");

    // Seed 13 knowledge entries (~200B body note each) and 8 verbose memory records (~1200B each).
    for i in 0..13 {
        MindHandle::knowledge_put(
            handle.clone(),
            KnowledgePutWriteRequest {
                idempotency_key: format!("kr-ke-{i:02}"),
                entry: json!({
                    "schema_version": 1,
                    "entry_id": format!("ke_{i:02}"),
                    "entry_type": "character",
                    "canonical_name": format!("Entry {i:02}"),
                    "status": "confirmed",
                    "body": { "summary": "k".repeat(200) },
                    "extensions": { "mindcore": { "tag": format!("k{i:02}") } },
                    "source_anchor": {
                        "schema_version": 1,
                        "source_id": format!("docs/ke_{i:02}"),
                        "extensions": { "mindcore": {} },
                    },
                }),
                expected_base_revision: None,
            },
        )
        .await
        .expect("put knowledge entry");
    }

    for i in 0..8 {
        let text = format!("memory-{i:02} {}", "m".repeat(1200));
        let captured = MindHandle::capture(
            handle.clone(),
            CaptureWriteRequest {
                idempotency_key: format!("kr-mem-{i:02}"),
                subject: SUBJECT.to_owned(),
                text: text.clone(),
                context: None,
                kind_hint: Some("fact".to_owned()),
                extensions: Some(json!({
                    "custom": { "idx": i },
                    "mindcore": {
                        "source_id": format!("docs/kr-mem-{i:02}"),
                        "quote_span": { "start": 0, "end": text.len() },
                    }
                })),
            },
        )
        .await
        .expect("capture memory");
        MindHandle::review(
            handle.clone(),
            ReviewWriteRequest {
                idempotency_key: format!("kr-rev-{i:02}"),
                candidate_id: captured.candidate_ids[0].clone(),
                decision: json!({ "action": "promote" }),
            },
        )
        .await
        .expect("promote memory");
    }

    let recall_req = RecallInput {
        subject: SUBJECT.to_owned(),
        selection: json!({"mode": "subject_all"}),
        max_items: 8,
        max_bytes: None,
        query: None,
        cursor: None,
    };

    // Default 50/50 split at 8192B: neither knowledge nor verbose memory starves.
    let default_pack = MindHandle::recall_context(
        handle.clone(),
        RecallContextInput {
            recall: recall_req.clone(),
            max_tokens: 8192,
            knowledge: None,
            knowledge_reserve: None,
        },
    )
    .await
    .expect("default 50/50 recall_context");
    assert!(
        !default_pack.knowledge.is_empty(),
        "knowledge must not be starved under default 50/50 split"
    );
    assert!(
        !default_pack.records.is_empty(),
        "records must also be packed under default 50/50 split"
    );
    assert!(default_pack.tokens_used <= 8192);
    for entry in &default_pack.knowledge {
        if entry.entry_id != mind.carrier_entry_id {
            assert!(entry.extensions["mindcore"]["tag"].is_string());
        }
    }
    for record in &default_pack.records {
        assert!(record.extensions["custom"]["idx"].is_number());
    }

    // Explicit `knowledgeReserve: 8192` guarantees the whole budget to Knowledge first.
    let knowledge_first = MindHandle::recall_context(
        handle.clone(),
        RecallContextInput {
            recall: recall_req.clone(),
            max_tokens: 8192,
            knowledge: None,
            knowledge_reserve: Some(8192),
        },
    )
    .await
    .expect("knowledgeReserve=8192 recall_context");
    let seeded_ids: Vec<&str> = knowledge_first
        .knowledge
        .iter()
        .filter(|entry| entry.entry_id != mind.carrier_entry_id)
        .map(|entry| entry.entry_id.as_str())
        .collect();
    assert_eq!(
        seeded_ids.len(),
        13,
        "all 13 seeded knowledge entries fit when reserved the full 8192B budget, got: {seeded_ids:?}"
    );
    assert!(knowledge_first.tokens_used <= 8192);
    assert!(
        knowledge_first.records.len() <= default_pack.records.len(),
        "reserving full budget for knowledge must not pack more records than 50/50"
    );

    // Explicit `knowledgeReserve: 0` gives Memory priority, then spills leftover to Knowledge.
    let memory_first = MindHandle::recall_context(
        handle.clone(),
        RecallContextInput {
            recall: recall_req,
            max_tokens: 8192,
            knowledge: None,
            knowledge_reserve: Some(0),
        },
    )
    .await
    .expect("knowledgeReserve=0 recall_context");
    assert!(
        memory_first.records.len() >= default_pack.records.len(),
        "knowledgeReserve=0 lets verbose memory claim at least as many records as 50/50"
    );
    assert!(memory_first.tokens_used <= 8192);

    close_session(handle, owner_client).await;
}

#[tokio::test]
async fn list_candidates_paginates_filters_enforces_grants_and_works_read_only() {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    let journal = root.join("journal");
    std::fs::create_dir_all(&journal).expect("journal dir");
    let owner_client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: Some(journal.display().to_string()),
            adoption_route: None,
            mode: Some(OpenModeKind::ReadWrite),
        })
        .await
        .expect("owner opens"),
    );
    let mind = MindcoreClient::create_mind(
        owner_client.clone(),
        Some(mindcore_nshm::CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: Some("Candidates".to_owned()),
        }),
    )
    .await
    .expect("mind created");
    let handle = open_handle(&owner_client, &mind.id).await;
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("ensure subject");

    // Empty result before any capture.
    let empty = MindHandle::list_candidates(
        handle.clone(),
        CandidatesListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            status: None,
            limit: Some(10),
            cursor: None,
        },
    )
    .await
    .expect("empty candidate list");
    assert!(empty.candidates.is_empty());
    assert!(empty.next_cursor.is_none());

    // Bounds checks: 0 and 101 refuse INVALID_INPUT.
    for bad in [0, 101] {
        let (err_code, _, details) = refusal(
            MindHandle::list_candidates(
                handle.clone(),
                CandidatesListInput {
                    subject_id: Some(SUBJECT.to_owned()),
                    profile_subject: None,
                    status: None,
                    limit: Some(bad),
                    cursor: None,
                },
            )
            .await
            .expect_err("out-of-range limit must refuse"),
        );
        assert_eq!(err_code, "INVALID_INPUT");
        assert_eq!(details["reason"], "PAGE_LIMIT_INVALID");
    }

    // Mutually exclusive subject selection and absent profile refuse cleanly.
    let (err_code, _, details) = refusal(
        MindHandle::list_candidates(
            handle.clone(),
            CandidatesListInput {
                subject_id: Some(SUBJECT.to_owned()),
                profile_subject: Some(true),
                status: None,
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect_err("exclusive subject selection refuses"),
    );
    assert_eq!(err_code, "INVALID_INPUT");
    assert_eq!(details["reason"], "SUBJECT_SELECTION_INVALID");
    let (err_code, _, details) = refusal(
        MindHandle::list_candidates(
            handle.clone(),
            CandidatesListInput {
                subject_id: None,
                profile_subject: Some(true),
                status: None,
                limit: None,
                cursor: None,
            },
        )
        .await
        .expect_err("absent profile refuses"),
    );
    assert_eq!(err_code, "INVALID_INPUT");
    assert_eq!(details["reason"], "PROFILE_ABSENT");

    // Capture three candidates, review one into consumed.
    let mut captured = Vec::new();
    for (idx, text) in ["cand one", "cand two", "cand three"].iter().enumerate() {
        let key = format!("cap-cand-{idx}");
        let res = MindHandle::capture(
            handle.clone(),
            CaptureWriteRequest {
                idempotency_key: key.clone(),
                subject: SUBJECT.to_owned(),
                text: (*text).to_owned(),
                context: None,
                kind_hint: None,
                extensions: Some(json!({
                    "mindcore": {
                        "source_id": format!("docs/{key}"),
                        "quote_span": { "start": 0, "end": text.len() },
                    }
                })),
            },
        )
        .await
        .expect("capture");
        captured.push(res.candidate_ids[0].clone());
    }
    MindHandle::review(
        handle.clone(),
        ReviewWriteRequest {
            idempotency_key: "rev-cand-0".to_owned(),
            candidate_id: captured[0].clone(),
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("review");

    // Status filters separate pending and consumed.
    let pending = MindHandle::list_candidates(
        handle.clone(),
        CandidatesListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            status: Some(CandidateStatusKind::Pending),
            limit: Some(10),
            cursor: None,
        },
    )
    .await
    .expect("pending list");
    assert_eq!(pending.candidates.len(), 2);
    assert!(
        pending
            .candidates
            .iter()
            .all(|c| c.status == CandidateStatusKind::Pending && c.consumed_by.is_none())
    );
    let consumed = MindHandle::list_candidates(
        handle.clone(),
        CandidatesListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            status: Some(CandidateStatusKind::Consumed),
            limit: Some(10),
            cursor: None,
        },
    )
    .await
    .expect("consumed list");
    assert_eq!(consumed.candidates.len(), 1);
    assert_eq!(consumed.candidates[0].candidate_id, captured[0]);
    assert!(consumed.candidates[0].consumed_by.is_some());

    // Bounded pagination with limit=1 yields every candidate across 3 pages.
    let mut seen = Vec::new();
    let mut cursor = None;
    let mut pages = 0;
    loop {
        let page = MindHandle::list_candidates(
            handle.clone(),
            CandidatesListInput {
                subject_id: Some(SUBJECT.to_owned()),
                profile_subject: None,
                status: None,
                limit: Some(1),
                cursor,
            },
        )
        .await
        .expect("paged candidate list");
        pages += 1;
        assert_eq!(page.candidates.len(), 1);
        seen.push(page.candidates[0].candidate_id.clone());
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    assert_eq!(pages, 3);
    seen.sort();
    captured.sort();
    assert_eq!(seen, captured);

    // Live grant enforcement: read-only cell without `review` refuses NOT_AUTHORIZED; granting
    // `review` admits it, revoking `review` refuses the already-open handle.
    let read_only_grant = MindHandle::issue_grant(
        handle.clone(),
        mindcore_nshm::GrantIssueInput {
            idempotency_key: "grant-cand-read-only".to_owned(),
            principal_id: READER.to_owned(),
            capabilities: vec!["knowledge_read".to_owned()],
            context_ids: None,
            shared_access: Some(false),
            subject_id: None,
            expires_at: None,
        },
    )
    .await
    .expect("issue knowledge_read grant");
    assert!(!read_only_grant.grant_id.is_empty());

    let reader_handle = Instance::new(
        MindcoreClient::open_mind_as(owner_client.clone(), mind.id.clone(), READER.to_owned())
            .await
            .expect("reader opens"),
    );
    assert_eq!(
        code(
            MindHandle::list_candidates(
                reader_handle.clone(),
                CandidatesListInput {
                    subject_id: Some(SUBJECT.to_owned()),
                    profile_subject: None,
                    status: None,
                    limit: Some(10),
                    cursor: None,
                },
            )
            .await
            .expect_err("without review grant must refuse"),
        ),
        "NOT_AUTHORIZED"
    );

    let review_grant = MindHandle::issue_grant(
        handle.clone(),
        mindcore_nshm::GrantIssueInput {
            idempotency_key: "grant-cand-review".to_owned(),
            principal_id: READER.to_owned(),
            capabilities: vec!["review".to_owned()],
            context_ids: None,
            shared_access: Some(true),
            subject_id: None,
            expires_at: None,
        },
    )
    .await
    .expect("issue review grant");
    let reader_page = MindHandle::list_candidates(
        reader_handle.clone(),
        CandidatesListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            status: Some(CandidateStatusKind::Pending),
            limit: Some(10),
            cursor: None,
        },
    )
    .await
    .expect("with review grant succeeds");
    assert_eq!(reader_page.candidates.len(), 2);

    MindHandle::revoke_grant(
        handle.clone(),
        GrantRevokeInput {
            idempotency_key: "revoke-cand-review".to_owned(),
            grant_id: review_grant.grant_id,
            expected_revision: 1,
        },
    )
    .await
    .expect("revoke review grant");
    assert_eq!(
        code(
            MindHandle::list_candidates(
                reader_handle.clone(),
                CandidatesListInput {
                    subject_id: Some(SUBJECT.to_owned()),
                    profile_subject: None,
                    status: None,
                    limit: Some(10),
                    cursor: None,
                },
            )
            .await
            .expect_err("revoked review grant refuses immediately"),
        ),
        "NOT_AUTHORIZED"
    );

    reader_handle.with_mut(|h| h.close());
    close_session(handle, owner_client).await;

    // Reopen strictly read_only: listCandidates stays available.
    let ro_client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: Some(OpenModeKind::ReadOnly),
        })
        .await
        .expect("read_only client opens"),
    );
    let ro_handle = open_handle(&ro_client, &mind.id).await;
    let ro_page = MindHandle::list_candidates(
        ro_handle.clone(),
        CandidatesListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            status: Some(CandidateStatusKind::Pending),
            limit: Some(10),
            cursor: None,
        },
    )
    .await
    .expect("read_only listCandidates succeeds");
    assert_eq!(ro_page.candidates.len(), 2);
    close_session(ro_handle, ro_client).await;
}

#[tokio::test]
async fn assemble_mind_frame_is_deterministic_preserves_reserve_provenance_and_refuses_invalid() {
    let dir = TempDir::new().expect("temp dir");
    let root = dir.path().join("authority");
    let journal = root.join("journal");
    std::fs::create_dir_all(&journal).expect("journal dir");
    let owner_client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: Some(journal.display().to_string()),
            adoption_route: None,
            mode: Some(OpenModeKind::ReadWrite),
        })
        .await
        .expect("owner opens"),
    );
    let mind = MindcoreClient::create_mind(
        owner_client.clone(),
        Some(mindcore_nshm::CreateMindOptions {
            mind_id: Some(MIND.to_owned()),
            display_name: Some("Frame".to_owned()),
        }),
    )
    .await
    .expect("mind created");
    let handle = open_handle(&owner_client, &mind.id).await;
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("ensure subject");

    let text = "always preserve source provenance in frames";
    let cap = MindHandle::capture(
        handle.clone(),
        CaptureWriteRequest {
            idempotency_key: "cap-frame-1".to_owned(),
            subject: SUBJECT.to_owned(),
            text: text.to_owned(),
            context: None,
            kind_hint: None,
            extensions: Some(json!({
                "mindcore": {
                    "source_id": "docs/frame-1",
                    "quote_span": { "start": 0, "end": text.len() },
                }
            })),
        },
    )
    .await
    .expect("capture");
    let rev = MindHandle::review(
        handle.clone(),
        ReviewWriteRequest {
            idempotency_key: "rev-frame-1".to_owned(),
            candidate_id: cap.candidate_ids[0].clone(),
            decision: json!({ "action": "promote" }),
        },
    )
    .await
    .expect("review");
    let record_id = rev.record_ids[0].clone();

    let make_input = |budget: u32, watermark: Option<JsonValue>, host_ext: Option<JsonValue>| {
        AssembleMindFrameInput {
            recall: RecallInput {
                subject: SUBJECT.to_owned(),
                selection: json!({ "mode": "subject_all" }),
                max_items: 10,
                max_bytes: None,
                query: None,
                cursor: None,
            },
            counterparty_id: "counterparty_one".to_owned(),
            scene_ctx: "scene context".to_owned(),
            retrieval: FrameRetrievalInput {
                text: "provenance".to_owned(),
                query: None,
                query_vector: None,
                k: 10,
                per_document_cap: 5,
            },
            budget,
            min_reserve: Some(256),
            now: "2026-12-26T12:00:00Z".to_owned(),
            host_ext,
            watermark,
        }
    };

    let first = MindHandle::assemble_mind_frame(
        handle.clone(),
        make_input(4096, None, Some(json!({ "correlation_id": "corr-1" }))),
    )
    .await
    .expect("first frame");
    let second = MindHandle::assemble_mind_frame(
        handle.clone(),
        make_input(4096, None, Some(json!({ "correlation_id": "corr-1" }))),
    )
    .await
    .expect("second frame");

    assert_eq!(first.m0, second.m0);
    assert_eq!(first.m1, second.m1);
    assert_eq!(first.m1_proc, second.m1_proc);
    assert_eq!(first.m2, second.m2);
    assert_eq!(first.m_delta, "scene context");
    assert_eq!(first.host_ext_keys, vec!["correlation_id".to_owned()]);
    assert_eq!(first.completeness_flags.token_meter.total, 4096);
    assert_eq!(first.completeness_flags.token_meter.min_reserve, 256);
    assert_eq!(first.watermark, second.watermark);
    // The unanchored memory record is explicitly reported (never silently dropped) and tracked
    // in the frame watermark.
    assert!(
        first.completeness_flags.unanchored.contains(&record_id),
        "expected unanchored memory record {record_id} in {:?}",
        first.completeness_flags.unanchored
    );
    assert!(
        first.watermark["memory_snapshot"]
            .as_array()
            .is_some_and(|rows| rows.iter().any(|pair| pair[0] == record_id)),
        "expected record {record_id} in watermark.memory_snapshot: {}",
        first.watermark
    );

    // Budget accounting reflects `min_reserve` even when no hard rules are admitted.
    let smaller = MindHandle::assemble_mind_frame(handle.clone(), make_input(512, None, None))
        .await
        .expect("smaller budget frame");
    assert_eq!(smaller.completeness_flags.token_meter.total, 512);
    assert_eq!(smaller.completeness_flags.token_meter.min_reserve, 256);

    // Re-presenting the identical watermark succeeds.
    let replayed = MindHandle::assemble_mind_frame(
        handle.clone(),
        make_input(4096, Some(first.watermark.clone()), None),
    )
    .await
    .expect("matching watermark succeeds");
    assert_eq!(replayed.watermark, first.watermark);

    // Decision-bearing host_ext key is refused.
    let (err_code, _, _) = refusal(
        MindHandle::assemble_mind_frame(
            handle.clone(),
            make_input(4096, None, Some(json!({ "override_policy": true }))),
        )
        .await
        .expect_err("decision-bearing host_ext must refuse"),
    );
    assert_eq!(err_code, "INVALID_INPUT");

    // Mutated watermark refuses.
    let mut stale = first.watermark.clone();
    stale["knowledge_rev"] = json!(999_999);
    assert!(
        MindHandle::assemble_mind_frame(handle.clone(), make_input(4096, Some(stale), None))
            .await
            .is_err(),
        "stale watermark must refuse"
    );

    // A valid queryVector reaches the frame session's VectorQuery path and assembles.
    let mut with_query_vector = make_input(4096, None, None);
    with_query_vector.retrieval.query_vector = Some(VectorQueryInput {
        vector: vec![0.5, 0.25],
        identity: FrameEmbeddingIdentity {
            provider_id: "provider_a".to_owned(),
            model_id: "model_a".to_owned(),
            model_version: "v1".to_owned(),
            dim: 2,
        },
    });
    let vector_frame = MindHandle::assemble_mind_frame(handle.clone(), with_query_vector)
        .await
        .expect("queryVector assembles");
    assert_eq!(vector_frame.completeness_flags.token_meter.total, 4096);

    // Supplying both query and queryVector refuses rather than silently preferring one.
    let mut conflicting = make_input(4096, None, None);
    conflicting.retrieval.query = Some(FrameVectorQuery {
        vector: vec![0.5],
        identity: FrameEmbeddingIdentity {
            provider_id: "provider_a".to_owned(),
            model_id: "model_a".to_owned(),
            model_version: "v1".to_owned(),
            dim: 1,
        },
    });
    conflicting.retrieval.query_vector = Some(VectorQueryInput {
        vector: vec![0.5, 0.25],
        identity: FrameEmbeddingIdentity {
            provider_id: "provider_a".to_owned(),
            model_id: "model_a".to_owned(),
            model_version: "v1".to_owned(),
            dim: 2,
        },
    });
    let (err_code, _, details) = refusal(
        MindHandle::assemble_mind_frame(handle.clone(), conflicting)
            .await
            .expect_err("both queries must refuse"),
    );
    assert_eq!(err_code, "INVALID_INPUT");
    assert_eq!(details["reason"], "VECTOR_QUERY_CONFLICT");

    // Non-finite vector query refuses before calling the runtime.
    let mut bad_vec = make_input(4096, None, None);
    bad_vec.retrieval.query = Some(FrameVectorQuery {
        vector: vec![f64::NAN],
        identity: FrameEmbeddingIdentity {
            provider_id: "p".to_owned(),
            model_id: "m".to_owned(),
            model_version: "1".to_owned(),
            dim: 1,
        },
    });
    let (err_code, _, details) = refusal(
        MindHandle::assemble_mind_frame(handle.clone(), bad_vec)
            .await
            .expect_err("non-finite vector must refuse"),
    );
    assert_eq!(err_code, "INVALID_INPUT");
    assert_eq!(details["reason"], "VECTOR_QUERY_INVALID");

    // Invalid timestamp refuses.
    let mut bad_now = make_input(4096, None, None);
    bad_now.now = "not-a-timestamp".to_owned();
    assert_eq!(
        code(
            MindHandle::assemble_mind_frame(handle.clone(), bad_now)
                .await
                .expect_err("invalid now must refuse"),
        ),
        "INVALID_INPUT"
    );

    // Closed handle refuses cleanly.
    handle.with_mut(|h| h.close());
    let (err_code, _, details) = refusal(
        MindHandle::assemble_mind_frame(handle.clone(), make_input(4096, None, None))
            .await
            .expect_err("closed handle must refuse"),
    );
    assert_eq!(err_code, "INVALID_INPUT");
    assert_eq!(details["reason"], "HANDLE_CLOSED");

    MindcoreClient::close(owner_client)
        .await
        .expect("owner closes");

    // Reopen strictly read_only: assembleMindFrame remains available.
    let ro_client = Instance::new(
        MindcoreClient::open(OpenClientOptions {
            authority_root: root.display().to_string(),
            tenant: TENANT.to_owned(),
            principal_id: OWNER.to_owned(),
            journal_dir: None,
            adoption_route: None,
            mode: Some(OpenModeKind::ReadOnly),
        })
        .await
        .expect("read_only client opens"),
    );
    let ro_handle = open_handle(&ro_client, &mind.id).await;
    let ro_frame = MindHandle::assemble_mind_frame(ro_handle.clone(), make_input(4096, None, None))
        .await
        .expect("read_only assembleMindFrame succeeds");
    assert_eq!(ro_frame.m_delta, "scene context");
    assert_eq!(ro_frame.completeness_flags.token_meter.min_reserve, 256);
    assert_eq!(ro_frame.m1, first.m1);
    assert_eq!(ro_frame.m2, first.m2);
    close_session(ro_handle, ro_client).await;
}
