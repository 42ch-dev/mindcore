//! The guided `docs/quickstart.md` step 8, step 9 and step 10 snippets, assembled in one scope and
//! executed in order.
//!
//! A tutorial's snippets are read as one program: the same `mind`, `created` and `record_id`
//! carry from block to block, and a repeated `use` in that one scope is a compile error. This test
//! is that assembly — one import list, the documented request shapes and order — so a snippet that
//! would not compile or whose order is refused fails here instead of at a reader's keyboard.

use std::num::NonZeroU32;
use std::sync::Arc;

use mindcore_runtime::ingest::{
    methodology, DocumentImport, IngestProviders, PolicyBinding, PolicyDescriptor, ProviderBinding,
    RoleBindingDescriptor, SourceDocument, StartIngest,
};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, journal_dir, AdoptionRoute, BatchState, CallerId, Capture,
    KnowledgeAdoptRequest, KnowledgeEntry, KnowledgeScope, MemoryCandidatesDismissRequest,
    MemoryCandidatesListRequest, MemoryRecordsCreateRequest, MemoryRecordsDeleteRequest,
    MemoryRecordsUpdateRequest, MemorySubjectsEnsureRequest, MemorySubjectsFenceRequest,
    MemorySubjectsGetRequest, Mind, MindStore, PolicyDecision, PolicyHook, Principal, Reasoner,
    SettlementDraft, SpiError, SpokeRejectCode, SpokeResult, StructuredReasonRequest,
    TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const SUBJECT: &str = "subj_wren";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

macro_rules! value_of {
    ($response:expr) => {
        serde_json::to_value($response).expect("the response serializes")
    };
}

#[tokio::test]
async fn the_documented_step_9_sequence_runs_as_assembled() {
    let dir = TempDir::new().expect("temporary root");
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("the authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let mind = ok(Mind::open(
        &store,
        &CallerId::new(OWNER),
        &mindcore_runtime::MindId::new(created.id.as_str().to_string()),
    )
    .await)
    .with_journal_publisher(journal_dir(dir.path().join("journal")));

    // Step 3's shape: the subject the rest of the page writes under.
    let subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    ok(mind.ensure_subject(&subject).await);

    // Step 4's product: a record at revision 1, which is what step 9 corrects and tombstones.
    let record_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate is shut after dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "quickstart-record",
    }))
    .expect("a record creation request");
    let record = value_of!(&ok(mind.create_record(&record_create).await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    // Step 8's shape: its own second Mind in a second store, under the `ingest_*` names the page
    // uses. Building it must not disturb the step 2 handle or its bindings, which step 9 resumes.
    let ingest_store_path = dir.path().join("ingest.db");
    let (ingest_created, ingest_store) = {
        let ingest_store = MindStore::open(&ingest_store_path)
            .await
            .expect("the step 8 authority store");
        let ingest_created = ok(minds::create(
            &ingest_store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Wren".to_string()),
                owner: CallerId::new(OWNER),
            },
        )
        .await);
        (ingest_created, ingest_store)
    };
    assert_ne!(
        ingest_created.id.as_str(),
        created.id.as_str(),
        "step 8's Mind is its own; the step 1 id names nothing in its store"
    );
    let ingest_mind = ok(Mind::open(
        &ingest_store,
        &CallerId::new(OWNER),
        &mindcore_runtime::MindId::new(ingest_created.id.as_str().to_string()),
    )
    .await)
    .with_journal_publisher(journal_dir(dir.path().join("journal")));
    // The documented ingest section is create-only: its own subject and record are its own.
    let ingest_subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": ingest_created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    ok(ingest_mind.ensure_subject(&ingest_subject).await);
    // Step 1's id is not this store's: the step 2 handle's request naming it refuses.
    let foreign: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": ingest_created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    match mind.ensure_subject(&foreign).await {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::InvalidInput,
            "the step 2 handle refuses a space_id naming another Mind: {reject:?}"
        ),
        SpokeResult::Ok(_) => panic!("the step 2 handle accepted step 8's Mind id"),
    }
    ingest_store.close().await;

    // Step 9, first block: capture a pending candidate and dismiss it under its revision. The
    // step 2 `mind`, `created` and `record_id` are still the live bindings.
    let other_text = "the lamp was lit at dusk";
    let other = json!({ "text": other_text });
    let other_anchor = json!({
        "mindcore": { "source_id": "docs/north-lamp", "quote_span": { "start": 0, "end": other_text.len() } },
    });
    let pending = ok(mind
        .capture(&Capture {
            subject: SUBJECT,
            context: None,
            content: &other,
            occurred_at: None,
            kind_hint: None,
            idempotency_key: "cap-north-lamp",
            extensions: Some(&other_anchor),
        })
        .await);
    let other_candidate = value_of!(&pending)["result"]["candidate_ids"][0]
        .as_str()
        .expect("the capture stages one candidate")
        .to_string();
    let dismiss: MemoryCandidatesDismissRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "candidate_id": other_candidate,
        "expected_revision": 1,
        "idempotency_key": "dismiss-north-lamp",
    }))
    .expect("a dismissal request");
    ok(mind.dismiss_candidate(&dismiss).await);

    // The prose's claim about the two listings, checked against the same store.
    let all: MemoryCandidatesListRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("a candidate list request");
    let all = value_of!(&ok(mind.list_candidates(&all).await));
    assert_eq!(
        all["candidates"]
            .as_array()
            .expect("a candidate page")
            .len(),
        1,
        "the default list keeps the consumed candidate"
    );
    assert_eq!(all["candidates"][0]["status"], "consumed");
    let only_pending: MemoryCandidatesListRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "status": "pending",
    }))
    .expect("a pending candidate list request");
    let only_pending = value_of!(&ok(mind.list_candidates(&only_pending).await));
    assert_eq!(
        only_pending["candidates"]
            .as_array()
            .expect("a candidate page")
            .len(),
        0,
        "the pending filter hides the consumed candidate"
    );

    // Step 9, second block: fence, then unfence on the revision the fence answered.
    let fence: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "action": "fence",
        "target": { "type": "subject" },
        "expected_revision": 1,
        "idempotency_key": "fence-subj-wren",
    }))
    .expect("a fence request");
    let fenced = value_of!(&ok(mind.fence_subject(&fence).await));
    assert_eq!(fenced["result"]["status"], "fenced");
    // The documented `expected_revision: 2` for the unfence is what the fence answered.
    assert_eq!(fenced["result"]["revision"], 2);

    let unfence: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "action": "unfence",
        "target": { "type": "subject" },
        "expected_revision": 2,
        "idempotency_key": "unfence-subj-wren",
    }))
    .expect("an unfence request");
    let unfenced = value_of!(&ok(mind.fence_subject(&unfence).await));
    assert_eq!(unfenced["result"]["status"], "active");

    let read: MemorySubjectsGetRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("a subject read request");
    let read = value_of!(&ok(mind.get_subject(&read).await));
    assert_eq!(read["subject"]["status"], "active");

    // Step 9, third block: on the now-active subject the correction and tombstone both run.
    let correct: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "record_id": record_id,
        "content": { "text": "the north gate was shut before dusk" },
        "expected_revision": 1,
        "idempotency_key": "correct-north-gate",
    }))
    .expect("a correction request");
    let corrected = value_of!(&ok(mind.update_record(&correct).await));
    assert_eq!(corrected["result"]["revision"], 2);

    let tombstone: MemoryRecordsDeleteRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "record_id": record_id,
        "expected_revision": 2,
        "idempotency_key": "delete-north-gate",
    }))
    .expect("a deletion request");
    let tombstone = value_of!(&ok(mind.delete_record(&tombstone).await));
    assert_eq!(tombstone["result"]["tombstoned"], true);

    store.close().await;
}

/// The same correction under the fence the page used to leave standing: the write gate refuses it,
/// which is why the documented sequence needs the unfence block before it.
#[tokio::test]
async fn a_record_correction_under_a_fenced_subject_is_refused() {
    let dir = TempDir::new().expect("temporary root");
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("the authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let mind = ok(Mind::open(
        &store,
        &CallerId::new(OWNER),
        &mindcore_runtime::MindId::new(created.id.as_str().to_string()),
    )
    .await)
    .with_journal_publisher(journal_dir(dir.path().join("journal")));
    let subject: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    ok(mind.ensure_subject(&subject).await);
    let record_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate is shut after dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "quickstart-record",
    }))
    .expect("a record creation request");
    let record = value_of!(&ok(mind.create_record(&record_create).await));
    let record_id = record["result"]["record_id"]
        .as_str()
        .expect("a record id")
        .to_string();

    let fence: MemorySubjectsFenceRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "action": "fence",
        "target": { "type": "subject" },
        "expected_revision": 1,
        "idempotency_key": "fence-subj-wren",
    }))
    .expect("a fence request");
    ok(mind.fence_subject(&fence).await);

    let correct: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "record_id": record_id,
        "content": { "text": "the north gate was shut before dusk" },
        "expected_revision": 1,
        "idempotency_key": "correct-north-gate",
    }))
    .expect("a correction request");
    match mind.update_record(&correct).await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::SubjectFenced),
        SpokeResult::Ok(_) => panic!("a fenced subject must refuse the correction"),
    }

    store.close().await;
}

/// The step 8 composition built beside the step 1–2 bindings in one scope: its own authority
/// cache, tenant, repositories, principal, store and journal root under `ingest_*` names, then its
/// own Mind. The import commits, and the run refuses before any model call until a publisher is
/// bound — then it executes and completes.
struct Extractor;

#[async_trait::async_trait]
impl Reasoner for Extractor {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let payload: Value =
            serde_json::from_str(request.user_payload).expect("the role payload is JSON");
        let document = &payload["document"];
        let text = payload["chunk_text"].as_str().unwrap_or_default().trim();
        if text.is_empty() {
            // The documented bytes leave a blank line; a chunk with nothing to claim claims
            // nothing rather than an empty claim the reviewer must refuse.
            return Ok(json!({ "claims": [] }));
        }
        Ok(json!({
            "claims": [{
                "kind": "note",
                "content": { "text": text },
                "anchor": {
                    "chunk_id": document["chunk_id"],
                    "byte_start": document["byte_start"],
                    "byte_end": document["byte_end"],
                },
            }],
        }))
    }
}

struct Reviewer;

#[async_trait::async_trait]
impl Reasoner for Reviewer {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        let payload: Value =
            serde_json::from_str(request.user_payload).expect("the role payload is JSON");
        let decisions: Vec<Value> = payload["claims"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|claim| {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "the chunk states the claim",
                })
            })
            .collect();
        Ok(json!({ "decisions": decisions }))
    }
}

struct AutoPolicy;

#[async_trait::async_trait]
impl PolicyHook for AutoPolicy {
    async fn evaluate_settlement(
        &self,
        _draft: SettlementDraft<'_>,
    ) -> Result<PolicyDecision, SpiError> {
        Ok(PolicyDecision::AutoSettle)
    }
}

fn ingest_providers() -> IngestProviders {
    IngestProviders {
        extractor: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "extractor".to_owned(),
                implementation: "reasoner.a".to_owned(),
            },
            reasoner: Arc::new(Extractor),
        },
        reviewer: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "reviewer".to_owned(),
                implementation: "reasoner.b".to_owned(),
            },
            reasoner: Arc::new(Reviewer),
        },
        policy: PolicyBinding {
            descriptor: PolicyDescriptor {
                policy_id: "policy.default".to_owned(),
                mode: "auto_settle".to_owned(),
            },
            hook: Arc::new(AutoPolicy),
        },
    }
}

#[tokio::test]
async fn the_documented_step_8_composition_runs_beside_step_1_and_2() {
    let dir = TempDir::new().expect("temporary root");

    // Steps 1–2 exactly as the page binds them.
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant("acme").await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant("acme").await);
    ok(activation::activate(&tenant.pool).await);
    let store = MindStore::open(&authority_database(&tenant))
        .await
        .expect("the tenant authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": "acme"}},
    }))
    .expect("the host principal");
    let mind = ok(Mind::open_authenticated(&store, principal, created.id.as_str(), &repos).await)
        .with_journal_publisher(journal_dir(dir.path().join("journal")));

    // Step 8: its own composition under its own names, in the same scope.
    let ingest_authorities =
        Arc::new(ok(TenantAuthorities::open(dir.path().join("tenants")).await));
    let ingest_tenant = ok(ingest_authorities.for_tenant("acme").await);
    let ingest_repos = Arc::new(TenantRepos::new(Arc::clone(&ingest_authorities)));
    ok(ingest_repos.for_tenant("acme").await);
    ok(activation::activate(&ingest_tenant.pool).await);
    let ingest_store = MindStore::open(&authority_database(&ingest_tenant))
        .await
        .expect("the tenant authority store");
    let ingest_created = ok(minds::create(
        &ingest_store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let ingest_principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": "acme"}},
    }))
    .expect("the host principal");
    let ingest_mind = ok(Mind::open_authenticated(
        &ingest_store,
        ingest_principal.clone(),
        ingest_created.id.as_str(),
        &ingest_repos,
    )
    .await);
    assert_ne!(
        ingest_created.id.as_str(),
        created.id.as_str(),
        "step 8's Mind is its own, and both ids are live in one scope"
    );

    let import = DocumentImport {
        batch_id: "source-1".to_owned(),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: "spec.notes".to_owned(),
            bytes: "# Notes\n\n- one\n- two\n".to_owned(),
        }],
    };
    let imported = ok(ingest_mind.import_documents(&import).await);
    assert_eq!(imported.receipt.state, BatchState::Committed);
    let start = StartIngest {
        run_id: "run-1".to_owned(),
        import: imported.clone(),
        intent: "Summarize the corpus.".to_owned(),
        methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
        subject_id: "subject_wren".to_owned(),
        extractor: RoleBindingDescriptor {
            binding_id: "extractor".to_owned(),
            implementation: "reasoner.a".to_owned(),
        },
        reviewer: RoleBindingDescriptor {
            binding_id: "reviewer".to_owned(),
            implementation: "reasoner.b".to_owned(),
        },
        settlement_policy: PolicyDescriptor {
            policy_id: "policy.default".to_owned(),
            mode: "auto_settle".to_owned(),
        },
        concurrency: std::num::NonZeroUsize::new(2).expect("two workers"),
    };

    // Providers alone are not enough: without the publisher the run is journaled and then
    // refused before the first model call, which is why the page binds it before starting.
    let unbound = ok(Mind::open_authenticated(
        &ingest_store,
        ingest_principal,
        ingest_created.id.as_str(),
        &ingest_repos,
    )
    .await)
    .with_ingest_providers(ingest_providers());
    match unbound.start_ingest(&start).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert!(
                reject.message.contains("journal publisher"),
                "the refusal names the missing publisher: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("a handle without a publisher must refuse the run"),
    }
    assert_eq!(ok(unbound.ingest_status("run-1").await).state, "declared");

    // With the publisher bound before starting, the same call executes and completes.
    std::fs::create_dir_all(dir.path().join("ingest-journal")).expect("the journal root");
    let ingest_mind = ingest_mind
        .with_journal_publisher(journal_dir(dir.path().join("ingest-journal")))
        .with_ingest_providers(ingest_providers());
    let started = ok(ingest_mind.start_ingest(&start).await);
    assert_eq!(started.state, "completed", "{started:?}");
    let report = started.report.as_ref().expect("a completed run reports");
    assert_eq!(report.proposals.len(), 3, "{report:#?}");
    assert!(report
        .proposals
        .iter()
        .all(|proposal| proposal.record_ids.len() == 1));

    // The step 2 handle is untouched by step 8 and still names its own Mind only.
    let foreign: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": ingest_created.id.as_str(),
        "subject_id": SUBJECT,
    }))
    .expect("an ensure request");
    match mind.ensure_subject(&foreign).await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InvalidInput),
        SpokeResult::Ok(_) => panic!("the step 2 handle accepted step 8's Mind id"),
    }

    ingest_store.close().await;
    store.close().await;
}

/// One ordinary knowledge row: the shape step 10's bulk writes put.
fn knowledge_row(entry_id: &str) -> KnowledgeEntry {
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

/// The documented step 8 then step 10 snippets in one scope and in order: step 8's import, the
/// route on the same handle, the host's shared source row, the adoption, the document write, the
/// admitted search and the keyset walk. The step 1–2 composition is rebuilt here because the step 9
/// test's bare store cannot adopt or write a document.
#[tokio::test]
async fn the_documented_step_10_sequence_runs_as_assembled() {
    let dir = TempDir::new().expect("temporary root");
    std::fs::create_dir_all(dir.path().join("journal")).expect("the journal root");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant("acme").await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant("acme").await);
    ok(activation::activate(&tenant.pool).await);
    let store = MindStore::open(&authority_database(&tenant))
        .await
        .expect("the tenant authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Wren".to_string()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": "acme"}},
    }))
    .expect("the host principal");

    // Steps 1–2's handle, with step 8's journal publisher bound before any run.
    let mind = ok(Mind::open_authenticated(&store, principal, created.id.as_str(), &repos).await)
        .with_journal_publisher(journal_dir(dir.path().join("journal")));

    // Step 8 on this same handle: its create-only import occupies `spec.notes`.
    let import = DocumentImport {
        batch_id: "source-1".to_owned(),
        correction_round: 0,
        documents: vec![SourceDocument {
            entry_id: "spec.notes".to_owned(),
            bytes: "# Notes\n\n- one\n- two\n".to_owned(),
        }],
    };
    let imported = ok(mind.import_documents(&import).await);
    assert_eq!(imported.receipt.state, BatchState::Committed);

    // Step 10, route block: the host binds the shared source on the same handle.
    let mind = mind.with_adoption_route(AdoptionRoute {
        scope_id: "spc_shared".to_owned(),
        source: KnowledgeScope::new("shared"),
    });

    // Step 10, setup block: the shared row is the host's, written on the source collection.
    let shared: KnowledgeEntry = serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": "ke_shared",
        "entry_type": "character",
        "canonical_name": "row ke_shared",
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": "docs/ke_shared",
            "extensions": {"mindcore": {}},
        },
    }))
    .expect("a shared source row");
    ok(store
        .knowledge(KnowledgeScope::new("shared"))
        .write_carrier_entry(shared, None)
        .await);

    // Step 10, adopt block: the route copies the source into the opened Mind.
    let adoption: KnowledgeAdoptRequest = serde_json::from_value(json!({
        "source_scope_id": "spc_shared",
        "source_entry_id": "ke_shared",
        "source_revision": 1,
        "destination_scope_id": created.id.as_str(),
        "idempotency_key": "ke_shared-1",
    }))
    .expect("an adoption request");
    let adopted = value_of!(&ok(mind.adopt(&adoption).await));
    assert_eq!(adopted["outcome"], "adopted");
    assert_eq!(
        adopted["entry"]["adoption_anchor"]["source_scope_id"],
        "spc_shared"
    );

    // Step 10, document block: a distinct id, since step 8's `spec.notes` is occupied.
    let document = SourceDocument {
        entry_id: "spec.knowledge-note".to_owned(),
        bytes: "Silver birch bark under snow\n".to_owned(),
    };
    let written = value_of!(&ok(mind.write_document(&document, None, "req-1").await));
    assert_eq!(written["entry_id"], "spec.knowledge-note");
    assert_eq!(
        ok(mind.read_document("spec.notes", 1).await).bytes,
        "# Notes\n\n- one\n- two\n",
        "step 8's document keeps its bytes"
    );

    // Step 10, search block: the admitted search ranks the document the handle wrote.
    assert!(
        ok(mind.search("birch", 10).await)
            .iter()
            .any(|hit| hit.handle.document.entry_id == "spec.knowledge-note"),
        "the documented search reaches the document"
    );

    // The documented walk is for a collection past 512 live entries, so seed the 513 ordinary
    // rows it walks before paging.
    for index in 0..513u32 {
        ok(mind
            .knowledge_put(knowledge_row(&format!("ke_{index:04}")), None)
            .await);
    }
    let mut cursor: Option<String> = None;
    let mut ids = Vec::new();
    // 515 rows at 200 a page: four pages, and a stalled walk fails here rather than hanging.
    let mut ended = false;
    for _ in 0..4 {
        let page = ok(mind
            .knowledge_list_page(NonZeroU32::new(200).expect("page limit"), cursor.as_deref())
            .await);
        ids.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
        match page.next_cursor {
            Some(next) => {
                assert!(!page.entries.is_empty(), "a continued page is never empty");
                assert_ne!(
                    cursor.as_deref(),
                    Some(next.as_str()),
                    "the cursor advances"
                );
                cursor = Some(next);
            }
            None => {
                ended = true;
                break;
            }
        }
    }
    assert!(ended, "the walk ends within its page bound");
    assert_eq!(
        ids.len(),
        515,
        "513 ordinary rows, the carrier and the adopted copy"
    );
    let mut ascending = ids.clone();
    ascending.sort();
    ascending.dedup();
    assert_eq!(ascending, ids, "ascending ids, each exactly once");

    store.close().await;
}
