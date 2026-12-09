//! The external material-to-Mind journey over the public `mindcore-runtime` API only.
//!
//! A host with no access beneath the facade imports source material, binds two mock reasoners and
//! a settlement policy, starts a production run and interrupts it with a reviewer outage, then
//! reopens the store and resumes the same run. It reads the persisted report, consumes the produced
//! Memory through `recall` and record read, and proves the cognition carrier was not projected.
//!
//! Nothing here constructs an internal DTO, opens a transaction, reads a table or calls a live
//! model: the extractor and reviewer are ordinary `Reasoner` implementations, the policy is an
//! ordinary `PolicyHook`, and every type needed to write them is re-exported by `mindcore-runtime`.

use std::num::NonZeroUsize;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use mindcore_runtime::ingest::{
    methodology, DocumentImport, IngestProviders, PolicyBinding, PolicyDescriptor, ProposalOutcome,
    ProviderBinding, RoleBindingDescriptor, SourceDocument, StartIngest,
};
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, journal_dir, BatchState, CallerId, Mind, MindStore,
    PolicyDecision, PolicyHook, Principal, Reasoner, Recall, SettlementDraft, SpiError,
    SpokeResult, StructuredReasonRequest, TenantAuthorities, TenantRepos,
};
use serde_json::{json, Value};
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const TENANT: &str = "acme";
const SUBJECT: &str = "subject_wren";
const EXTRACTOR_IMPL: &str = "reasoner.extractor";
const REVIEWER_IMPL: &str = "reasoner.reviewer";
const ALPHA: &str = "Alpha: the north gate is open.\n";
const BETA: &str = "Beta: the gate stays closed.\n";
/// The extractor's Beta claim says what the Beta chunk does not, so its rejection is evidenced.
const BETA_CLAIM: &str = "Beta: the gate is open.";
const GAMMA: &str = "Gamma: the gate was repaired.\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

fn refused<T>(result: SpokeResult<T>) -> mindcore_runtime::SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

struct Host {
    _dir: TempDir,
    store: MindStore,
    store_path: std::path::PathBuf,
    root: std::path::PathBuf,
    journal: std::path::PathBuf,
    principal: Principal,
    mind: String,
    handle: Mind,
}

/// The documented host setup plus the one run's collaborators, so the run executes against them.
async fn host(providers: IngestProviders) -> Host {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store_path = authority_database(&tenant);
    let store = MindStore::open(&store_path)
        .await
        .expect("the tenant authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Material".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("the journal medium");
    let handle =
        ok(Mind::open_authenticated(&store, principal.clone(), created.id.as_str(), &repos).await)
            .with_journal_publisher(journal_dir(journal.clone()))
            .with_ingest_providers(providers);
    Host {
        _dir: dir,
        store,
        store_path,
        root,
        journal,
        principal,
        mind: created.id.as_str().to_owned(),
        handle,
    }
}

/// A cold reopen: the tenant authorities, repository cache, store and handle are rebuilt from the
/// same root, so no read below can be answered from the process that wrote the run.
async fn cold_reopen(
    root: &std::path::Path,
    store_path: &std::path::Path,
    journal: &std::path::Path,
    principal: &Principal,
    mind: &str,
    providers: IngestProviders,
) -> (MindStore, Mind) {
    let authorities = Arc::new(ok(TenantAuthorities::open(root.to_path_buf()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    assert_eq!(
        authority_database(&tenant),
        store_path,
        "the rebuilt tenant is the one the run was journaled in"
    );
    let store = MindStore::open(store_path)
        .await
        .expect("the authority store reopens");
    let handle = ok(Mind::open_authenticated(&store, principal.clone(), mind, &repos).await)
        .with_journal_publisher(journal_dir(journal.to_path_buf()))
        .with_ingest_providers(providers);
    (store, handle)
}

fn sources() -> DocumentImport {
    DocumentImport {
        batch_id: "material-1".to_owned(),
        correction_round: 0,
        documents: vec![
            SourceDocument {
                entry_id: "spec.alpha".to_owned(),
                bytes: ALPHA.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.beta".to_owned(),
                bytes: BETA.to_owned(),
            },
            SourceDocument {
                entry_id: "spec.gamma".to_owned(),
                bytes: GAMMA.to_owned(),
            },
        ],
    }
}

fn start(run_id: &str, import: mindcore_runtime::ingest::DocumentImportResult) -> StartIngest {
    StartIngest {
        run_id: run_id.to_owned(),
        import,
        intent: "Summarize the gate state for the operator.".to_owned(),
        methodology_version: methodology::METHODOLOGY_VERSION.to_owned(),
        subject_id: SUBJECT.to_owned(),
        extractor: RoleBindingDescriptor {
            binding_id: "extractor".to_owned(),
            implementation: EXTRACTOR_IMPL.to_owned(),
        },
        reviewer: RoleBindingDescriptor {
            binding_id: "reviewer".to_owned(),
            implementation: REVIEWER_IMPL.to_owned(),
        },
        settlement_policy: PolicyDescriptor {
            policy_id: "policy.default".to_owned(),
            mode: "auto_settle".to_owned(),
        },
        concurrency: NonZeroUsize::new(1).expect("one worker"),
    }
}

type Handler = dyn Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync;

struct MockReasoner {
    handler: Arc<Handler>,
    calls: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl Reasoner for MockReasoner {
    async fn reason_structured(
        &self,
        request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        (self.handler)(&request)
    }
}

fn mock(
    handler: impl Fn(&StructuredReasonRequest<'_>) -> Result<Value, SpiError> + Send + Sync + 'static,
) -> (Arc<dyn Reasoner>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let reasoner: Arc<dyn Reasoner> = Arc::new(MockReasoner {
        handler: Arc::new(handler),
        calls: Arc::clone(&calls),
    });
    (reasoner, calls)
}

fn payload(request: &StructuredReasonRequest<'_>) -> Value {
    serde_json::from_str(request.user_payload).expect("the role payload is JSON")
}

/// One extractor claim covering the whole chunk it was prompted with, in document-absolute bytes.
/// The Beta chunk is claimed as a statement it does not make, so the reviewer has a genuinely
/// unsupported claim to reject.
fn whole_chunk_claim(request: &StructuredReasonRequest<'_>) -> Value {
    let payload = payload(request);
    let document = &payload["document"];
    let chunk_text = payload["chunk_text"].as_str().unwrap_or_default();
    let text = if chunk_text.contains("Beta") {
        BETA_CLAIM
    } else {
        chunk_text.trim()
    };
    json!({
        "kind": "note",
        "content": { "text": text },
        "anchor": {
            "chunk_id": document["chunk_id"],
            "byte_start": document["byte_start"],
            "byte_end": document["byte_end"],
        },
    })
}

/// The reviewer accepts a claim only when its chunk states it; Beta's claim is unsupported.
fn decisions(request: &StructuredReasonRequest<'_>) -> Value {
    let payload = payload(request);
    let chunk_text = payload["chunk_text"].as_str().unwrap_or_default();
    let decisions: Vec<Value> = payload["claims"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|claim| {
            let text = claim["content"]["text"].as_str().unwrap_or_default();
            if chunk_text.contains(text) {
                json!({
                    "index": claim["index"],
                    "action": "accept",
                    "reason": "the chunk states the claim",
                })
            } else {
                json!({
                    "index": claim["index"],
                    "action": "reject",
                    "reason": "the chunk states the gate stays closed, not what the claim restates",
                })
            }
        })
        .collect();
    json!({ "decisions": decisions })
}

/// Two independently bound reasoners and an automatic settlement policy.
fn bindings(
    extractor: Arc<dyn Reasoner>,
    reviewer: Arc<dyn Reasoner>,
    hook: Arc<dyn PolicyHook>,
) -> IngestProviders {
    IngestProviders {
        extractor: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "extractor".to_owned(),
                implementation: EXTRACTOR_IMPL.to_owned(),
            },
            reasoner: extractor,
        },
        reviewer: ProviderBinding {
            descriptor: RoleBindingDescriptor {
                binding_id: "reviewer".to_owned(),
                implementation: REVIEWER_IMPL.to_owned(),
            },
            reasoner: reviewer,
        },
        policy: PolicyBinding {
            descriptor: PolicyDescriptor {
                policy_id: "policy.default".to_owned(),
                mode: "auto_settle".to_owned(),
            },
            hook,
        },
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

/// Every accepted claim is the whole chunk trimmed, so the produced record text is known up front.
fn claim_text(bytes: &str) -> &str {
    bytes.trim()
}

async fn recall_page(handle: &Mind) -> Value {
    let selection = json!({ "mode": "subject_all" });
    let page = ok(handle
        .recall(&Recall {
            subject: SUBJECT,
            selection: &selection,
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        })
        .await);
    serde_json::to_value(&page).expect("the recall page serializes")
}

/// Read one produced record's body out of the recall page.
fn record<'a>(page: &'a Value, record_id: &str) -> &'a Value {
    page["records"]
        .as_array()
        .expect("the recall page lists records")
        .iter()
        .find(|record| record["record_id"].as_str() == Some(record_id))
        .unwrap_or_else(|| panic!("record {record_id} is not in {page}"))
}

#[tokio::test]
async fn material_and_intent_survive_an_interruption_and_produce_recalled_memory() {
    let (extractor, extractor_calls) =
        mock(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let failures = Arc::new(AtomicUsize::new(0));
    let fail_on = Arc::clone(&failures);
    let (reviewer, reviewer_calls) = mock(move |request| {
        // The first pass loses the reviewer after the first two chunks: Gamma's review never lands.
        if fail_on.fetch_add(1, Ordering::SeqCst) == 2 {
            return Err(SpiError::ReasonerFailed(
                "the reviewer is temporarily unavailable".to_owned(),
            ));
        }
        Ok(decisions(request))
    });
    let providers = bindings(
        Arc::clone(&extractor),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    );
    let host = host(providers).await;
    let Host {
        _dir,
        store,
        store_path,
        root,
        journal,
        principal,
        mind,
        handle,
    } = host;

    // Material enters through the existing document gate; the run binds exactly that receipt.
    let import = sources();
    let imported = ok(handle.import_documents(&import).await);
    assert_eq!(imported.receipt.state, BatchState::Committed);
    assert_eq!(imported.documents.len(), import.documents.len());

    let interrupted = ok(handle
        .start_ingest(&start("run-material", imported.clone()))
        .await);
    assert_eq!(
        interrupted.state, "partial",
        "a committed, a rejected and a failed chunk are not a completed run"
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 3);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 3);

    let first_report = interrupted.report.as_ref().expect("a partial run reports");
    assert_eq!(
        first_report.methodology.methodology_version,
        methodology::METHODOLOGY_VERSION
    );
    assert_eq!(
        first_report.methodology.prompt_version,
        methodology::PROMPT_VERSION
    );
    assert_ne!(
        first_report.extractor.implementation, first_report.reviewer.implementation,
        "the two roles are independently bound"
    );
    assert_eq!(first_report.proposals.len(), 3);

    let failed = first_report
        .proposals
        .iter()
        .find(|proposal| proposal.outcome == ProposalOutcome::Failed)
        .expect("the interrupted proposal is reported");
    assert_eq!(failed.anchor.document_id, "spec.gamma");
    assert_eq!(
        failed.reviewer_digest, None,
        "an absent review is not fabricated"
    );
    assert_eq!(failed.action, None);
    assert!(failed
        .detail
        .as_deref()
        .unwrap_or_default()
        .contains("temporarily unavailable"));

    let rejected = first_report
        .proposals
        .iter()
        .find(|proposal| proposal.outcome == ProposalOutcome::Rejected)
        .expect("the mock reviewer's rejection is reported");
    assert_eq!(rejected.anchor.document_id, "spec.beta");
    assert!(rejected.record_ids.is_empty());
    assert!(rejected
        .detail
        .as_deref()
        .unwrap_or_default()
        .contains("stays closed"));

    let committed: Vec<_> = first_report
        .proposals
        .iter()
        .filter(|proposal| proposal.outcome == ProposalOutcome::Committed)
        .collect();
    assert_eq!(committed.len(), 1, "only Alpha settled in the first pass");
    assert_eq!(committed[0].anchor.document_id, "spec.alpha");
    assert!(!committed[0].record_ids.is_empty());
    assert_eq!(committed[0].extractor_digest.len(), 64);
    assert_eq!(
        committed[0]
            .reviewer_digest
            .as_deref()
            .expect("a reviewed claim names its reviewer digest")
            .len(),
        64
    );

    drop(handle);
    store.close().await;

    let (resume_reviewer, resumed_reviewer_calls) = mock(|request| Ok(decisions(request)));
    let resume_providers = bindings(
        Arc::clone(&extractor),
        Arc::clone(&resume_reviewer),
        Arc::new(AutoPolicy),
    );
    let (store, reopened) = cold_reopen(
        &root,
        &store_path,
        &journal,
        &principal,
        &mind,
        resume_providers,
    )
    .await;

    // The persisted report is answerable after reopen, untouched by the resume below.
    let after_reopen = ok(reopened.ingest_status("run-material").await);
    assert_eq!(after_reopen, interrupted);

    let resumed = ok(reopened.resume_ingest("run-material").await);
    assert_eq!(resumed.state, "completed", "{resumed:?}");
    assert_eq!(
        extractor_calls.load(Ordering::SeqCst),
        3,
        "a completed extractor checkpoint is never called again"
    );
    assert_eq!(
        resumed_reviewer_calls.load(Ordering::SeqCst),
        1,
        "only the interrupted chunk is reviewed again"
    );

    let report = resumed.report.as_ref().expect("the completed report");
    assert_eq!(report.proposals.len(), 3);
    assert!(report
        .proposals
        .iter()
        .all(|proposal| proposal.outcome != ProposalOutcome::Failed));
    assert_eq!(
        report
            .proposals
            .iter()
            .filter(|proposal| proposal.outcome == ProposalOutcome::Committed)
            .count(),
        2
    );

    // The produced Memory is consumed through recall; each committed record's body is then read
    // from the page and its exact claim text checked.
    let page = recall_page(&reopened).await;
    let mut record_ids = Vec::new();
    for proposal in report
        .proposals
        .iter()
        .filter(|proposal| proposal.outcome == ProposalOutcome::Committed)
    {
        for record_id in &proposal.record_ids {
            let body = record(&page, record_id);
            assert_eq!(body["content"]["text"], proposal.text);
            record_ids.push(record_id.clone());
        }
    }
    assert_eq!(record_ids.len(), 2, "one record per committed proposal");
    assert_eq!(
        record(&page, &record_ids[0])["content"]["text"],
        claim_text(ALPHA)
    );
    assert_eq!(
        record(&page, &record_ids[1])["content"]["text"],
        claim_text(GAMMA)
    );
    assert!(
        page["records"]
            .as_array()
            .expect("records")
            .iter()
            .all(|record| record["content"]["text"] != BETA_CLAIM),
        "the unsupported claim produced no record"
    );

    // A completed run has no work left: a later resume answers the same journal without a call.
    let settled = ok(reopened.resume_ingest("run-material").await);
    assert_eq!(settled, resumed);
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 3);
    assert_eq!(resumed_reviewer_calls.load(Ordering::SeqCst), 1);

    // The cognition carrier is its own fixture: production wrote Memory, never Cognition.
    assert!(
        ok(reopened.cognition_read().await).is_none(),
        "produced Memory is not projected into the cognition carrier"
    );

    drop(reopened);
    store.close().await;
}

#[tokio::test]
async fn an_unsupported_methodology_refuses_before_any_model_call() {
    let (extractor, extractor_calls) =
        mock(|request| Ok(json!({ "claims": [whole_chunk_claim(request)] })));
    let (reviewer, reviewer_calls) = mock(|request| Ok(decisions(request)));
    let providers = bindings(
        Arc::clone(&extractor),
        Arc::clone(&reviewer),
        Arc::new(AutoPolicy),
    );
    let host = host(providers).await;
    let imported = ok(host.handle.import_documents(&sources()).await);

    let mut request = start("run-unsupported", imported);
    request.methodology_version = "methodology-1".to_owned();
    let refusal = refused(host.handle.start_ingest(&request).await);
    assert_eq!(
        refusal.code,
        mindcore_runtime::SpokeRejectCode::InvalidInput
    );
    assert_eq!(extractor_calls.load(Ordering::SeqCst), 0);
    assert_eq!(reviewer_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        refused(host.handle.ingest_status("run-unsupported").await).code,
        mindcore_runtime::SpokeRejectCode::NotFound,
        "the refusal journaled no run"
    );
}
