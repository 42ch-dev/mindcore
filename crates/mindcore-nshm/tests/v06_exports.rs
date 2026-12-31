//! Additive v0.6 Native Shell exports: search, vector backfill, Write Lint precheck and
//! controlled cognition append, driven through the real authenticated client and a temporary
//! authority root.

use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;

use mindcore_nshm::{
    AssembleMindFrameInput, ChannelReadinessKind, CognitionAppendInput, CreateMindOptions,
    DocumentWriteRequest, EnsureSubjectInput, FrameEmbeddingIdentity, FrameRetrievalInput,
    FrameVectorQuery, GrantIssueInput, KnowledgeListPageOptions, KnowledgePutWriteRequest,
    MindHandle, MindcoreClient, OpenClientOptions, OpenModeKind, RecallInput, RecordsListInput,
    WriteLintInput, WriteLintKind, WriteOperationKind, WriteReceiptQuery, WriteReceiptState,
};
use mindcore_runtime::{Embedder, EmbeddingIdentity, SpiError};
use nsh_core::JsonValue;
use nsh_core::element::{Instance, JsError};
use serde_json::json;
use tempfile::TempDir;

const TENANT: &str = "tenant_one";
const OWNER: &str = "caller_one";
const CELL: &str = "cell_reader";
const MIND: &str = "mn_v06_exports";
const SUBJECT: &str = "subject_one";
const DOCUMENT: &str = "spec.notes";
const DOCUMENT_BODY: &str = "Silver birch bark under snow\n";
const ENTRY: &str = "ke_gate";

/// Deterministic two-dimensional embedder: gate/birch prose maps to the first axis, everything
/// else to the second.
struct ScriptedEmbedder {
    identity: EmbeddingIdentity,
}

impl ScriptedEmbedder {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            identity: EmbeddingIdentity {
                provider_id: "provider_v06".to_owned(),
                model_id: "model_v06".to_owned(),
                model_version: "v1".to_owned(),
                dim: 2,
            },
        })
    }
}

impl Embedder for ScriptedEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    fn embed_batch<'life0, 'life1, 'async_trait>(
        &'life0 self,
        texts: &'life1 [String],
    ) -> Pin<Box<dyn Future<Output = Result<Vec<Vec<f32>>, SpiError>> + Send + 'async_trait>>
    where
        'life0: 'async_trait,
        'life1: 'async_trait,
        Self: 'async_trait,
    {
        Box::pin(async move {
            Ok(texts
                .iter()
                .map(|text| {
                    if text.contains("birch") || text.contains("north") {
                        vec![1.0, 0.0]
                    } else {
                        vec![0.0, 1.0]
                    }
                })
                .collect())
        })
    }
}

fn options(root: &Path) -> OpenClientOptions {
    OpenClientOptions {
        authority_root: root.display().to_string(),
        tenant: TENANT.to_owned(),
        principal_id: OWNER.to_owned(),
        journal_dir: None,
        adoption_route: None,
        mode: None,
        settlement_policy: None,
        prompt_extensions: None,
    }
}

async fn open(root: &Path) -> Instance<MindcoreClient> {
    Instance::new(
        MindcoreClient::open(options(root))
            .await
            .expect("the client opens"),
    )
}

async fn open_read_only(root: &Path) -> Instance<MindcoreClient> {
    let mut options = options(root);
    options.mode = Some(OpenModeKind::ReadOnly);
    Instance::new(
        MindcoreClient::open(options)
            .await
            .expect("the read_only client opens"),
    )
}

async fn create(client: &Instance<MindcoreClient>, mind_id: &str) {
    MindcoreClient::create_mind(
        client.clone(),
        Some(CreateMindOptions {
            mind_id: Some(mind_id.to_owned()),
            display_name: Some(format!("{mind_id} display")),
        }),
    )
    .await
    .expect("the Mind is created");
}

async fn open_handle(client: &Instance<MindcoreClient>, mind_id: &str) -> Instance<MindHandle> {
    Instance::new(
        MindcoreClient::open_mind(client.clone(), mind_id.to_owned())
            .await
            .expect("the handle opens"),
    )
}

async fn shutdown(client: Instance<MindcoreClient>) {
    MindcoreClient::close(client)
        .await
        .expect("the client closes and releases its authority database");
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

fn vector_query() -> FrameVectorQuery {
    FrameVectorQuery {
        vector: vec![1.0, 0.0],
        identity: FrameEmbeddingIdentity {
            provider_id: "provider_v06".to_owned(),
            model_id: "model_v06".to_owned(),
            model_version: "v1".to_owned(),
            dim: 2,
        },
    }
}

/// One ordinary Knowledge entry, as the wire carries it.
fn knowledge_entry_json(entry_id: &str, summary: &str) -> JsonValue {
    json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "fact",
        "canonical_name": "North gate policy",
        "status": "confirmed",
        "body": { "summary": summary },
        "extensions": {},
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": {"mindcore": {}}
        }
    })
}

/// One valid belief record about the north gate, citing `evidence`.
fn belief_record(evidence: JsonValue, statement: &str) -> JsonValue {
    let carrier = "ke_carrier";
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_gate_closed",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": carrier,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": carrier,
            },
            "target_id": "prop_gate_closed",
            "kind": "proposition",
            "text": statement,
        },
        "assessor": {
            "kind": "principal",
            "namespace": "mindcore",
            "id": OWNER,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": evidence,
        },
        "assessment_context": { "context_id": MIND },
        "assessed_at": "2026-12-30T00:00:00Z",
        "effective_at": "2026-12-30T00:00:00Z",
        "view": "current",
        "q": {
            "value": 0.8,
            "assertion": "belief_attribution",
            "method": "two_witness_reports",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

fn lint_input(kind: WriteLintKind) -> WriteLintInput {
    WriteLintInput {
        kind,
        subject: None,
        context: None,
        content: None,
        extensions: None,
        entry: None,
        record: None,
        text: None,
    }
}

#[tokio::test]
async fn search_ranks_lexically_and_with_an_explicit_vector_and_validates_inputs() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, MIND).await;
    let handle = open_handle(&client, MIND).await;
    let collection = handle
        .with(|handle| handle.info())
        .expect("the handle info reads")
        .knowledge_collection;

    // An empty Mind answers no hits.
    assert!(
        MindHandle::search(handle.clone(), "birch".to_owned(), 10, None)
            .await
            .expect("an empty Mind answers no hits")
            .is_empty()
    );

    // The boundary refuses a zero limit and malformed vectors before calling the runtime.
    let (code, _, details) = refusal(
        MindHandle::search(handle.clone(), "birch".to_owned(), 0, None)
            .await
            .expect_err("a zero limit is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "SEARCH_LIMIT_INVALID");

    let mut non_finite = vector_query();
    non_finite.vector = vec![f64::NAN, 0.0];
    let (code, _, details) = refusal(
        MindHandle::search(handle.clone(), "birch".to_owned(), 10, Some(non_finite))
            .await
            .expect_err("a non-finite vector is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "VECTOR_QUERY_INVALID");

    let mut empty_identity = vector_query();
    empty_identity.identity.provider_id = String::new();
    let (code, _, details) = refusal(
        MindHandle::search(handle.clone(), "birch".to_owned(), 10, Some(empty_identity))
            .await
            .expect_err("an empty identity is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["reason"], "VECTOR_QUERY_INVALID");

    MindHandle::write_document(
        handle.clone(),
        DocumentWriteRequest {
            idempotency_key: "v06-doc-1".to_owned(),
            entry_id: DOCUMENT.to_owned(),
            bytes: DOCUMENT_BODY.to_owned(),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the document is written");

    let lexical = MindHandle::search(handle.clone(), "birch".to_owned(), 10, None)
        .await
        .expect("lexical search answers");
    assert_eq!(lexical.len(), 1, "{lexical:?}");
    let hit = &lexical[0];
    assert_eq!(hit.collection, collection);
    assert_eq!(hit.entry_id, DOCUMENT);
    assert_eq!(hit.version, 1);
    assert_eq!(hit.section_id, "source");
    assert!(
        hit.span_end > hit.span_start,
        "the hit pins a non-empty span"
    );
    assert_eq!(hit.span_digest.len(), 32);
    assert!(hit.score > 0.0, "ranked hit score: {}", hit.score);

    // Reindex under the installed embedder fills the section vector; the explicit vector query
    // then reaches the same section on text the lexical channel cannot match.
    client.with_mut(|client| client.set_embedder(Some(ScriptedEmbedder::new())));
    let embedded = open_handle(&client, MIND).await;
    let report = MindHandle::reindex_vectors(embedded.clone())
        .await
        .expect("reindex with an embedder answers a report");
    assert_eq!(report.document_sections, 1);
    assert_eq!(
        report.knowledge_entries, 1,
        "the carrier entry is embedded too"
    );
    assert_eq!(report.memory_records, 0);
    assert_eq!(report.batches, 1);

    let vector_hits = MindHandle::search(
        embedded.clone(),
        "zebraquasar".to_owned(),
        10,
        Some(vector_query()),
    )
    .await
    .expect("explicit vector search answers");
    assert_eq!(vector_hits.len(), 1, "{vector_hits:?}");
    let vector_hit = &vector_hits[0];
    assert_eq!(vector_hit.collection, hit.collection);
    assert_eq!(vector_hit.entry_id, hit.entry_id);
    assert_eq!(vector_hit.version, hit.version);
    assert_eq!(vector_hit.section_id, hit.section_id);
    assert_eq!(vector_hit.span_start, hit.span_start);
    assert_eq!(vector_hit.span_end, hit.span_end);
    assert_eq!(vector_hit.span_digest, hit.span_digest);
    assert!(vector_hit.score.is_finite());

    // Another serving identity never matches the stored vector.
    let mut other_identity = vector_query();
    other_identity.identity.model_version = "v2".to_owned();
    assert!(
        MindHandle::search(
            embedded.clone(),
            "zebraquasar".to_owned(),
            10,
            Some(other_identity)
        )
        .await
        .expect("another identity answers")
        .is_empty()
    );

    embedded.with_mut(|handle| handle.close());
    handle.with_mut(|handle| handle.close());
    shutdown(client).await;
}

#[tokio::test]
async fn frame_vector_readiness_flips_to_served_after_reindex_backfill() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, MIND).await;
    let handle = open_handle(&client, MIND).await;
    MindHandle::ensure_subject(
        handle.clone(),
        EnsureSubjectInput {
            subject_id: SUBJECT.to_owned(),
        },
    )
    .await
    .expect("the subject registers");
    MindHandle::knowledge_put(
        handle.clone(),
        KnowledgePutWriteRequest {
            idempotency_key: "v06-backfill-fact".to_owned(),
            entry: knowledge_entry_json(ENTRY, "the north gate closes at dusk"),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the fact is written");
    MindHandle::write_document(
        handle.clone(),
        DocumentWriteRequest {
            idempotency_key: "v06-backfill-doc".to_owned(),
            entry_id: DOCUMENT.to_owned(),
            bytes: DOCUMENT_BODY.to_owned(),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the document is written");

    let input = || AssembleMindFrameInput {
        recall: RecallInput {
            subject: SUBJECT.to_owned(),
            selection: json!({ "mode": "subject_all" }),
            max_items: 10,
            max_bytes: None,
            query: None,
            cursor: None,
        },
        counterparty_id: "cp_backfill".to_owned(),
        scene_ctx: "vector readiness".to_owned(),
        retrieval: FrameRetrievalInput {
            text: "north gate closes at dusk".to_owned(),
            query: Some(vector_query()),
            k: 10,
            per_document_cap: 5,
        },
        budget: 4096,
        min_reserve: None,
        now: "2026-12-26T12:00:00Z".to_owned(),
        host_ext: None,
        watermark: None,
    };

    // Before any embedder/backfill the vector channel has no comparable row under the query
    // identity, so the frame reports it unavailable.
    let before = MindHandle::assemble_mind_frame(handle.clone(), input())
        .await
        .expect("the pre-backfill frame assembles");
    let readiness = before
        .completeness_flags
        .retrieval_readiness
        .as_ref()
        .expect("the frame reports retrieval readiness");
    assert_eq!(readiness.lexical, ChannelReadinessKind::Served);
    assert_eq!(readiness.vector, ChannelReadinessKind::Unavailable);

    // Install the deterministic embedder, then backfill through the public reindex export.
    client.with_mut(|client| client.set_embedder(Some(ScriptedEmbedder::new())));
    let embedded = open_handle(&client, MIND).await;
    let report = MindHandle::reindex_vectors(embedded.clone())
        .await
        .expect("reindex with an embedder answers a report");
    assert!(
        report.document_sections > 0,
        "the document section is embedded: {report:?}"
    );
    assert!(
        report.knowledge_entries > 0,
        "the fact entry is embedded: {report:?}"
    );
    assert_eq!(report.memory_records, 0);
    assert!(report.batches > 0, "provider batches were called");

    // The same vector query now ranks the stored vectors under the matching identity.
    let after = MindHandle::assemble_mind_frame(embedded.clone(), input())
        .await
        .expect("the post-backfill frame assembles");
    let readiness = after
        .completeness_flags
        .retrieval_readiness
        .as_ref()
        .expect("the frame reports retrieval readiness");
    assert_eq!(readiness.lexical, ChannelReadinessKind::Served);
    assert_eq!(readiness.vector, ChannelReadinessKind::Served);
    assert!(
        after
            .facts
            .iter()
            .any(|item| item.get("entry_id").and_then(JsonValue::as_str) == Some(ENTRY)),
        "the fact is ranked into the frame: {:?}",
        after.facts
    );

    embedded.with_mut(|handle| handle.close());
    handle.with_mut(|handle| handle.close());
    shutdown(client).await;
}

#[tokio::test]
async fn reindex_vectors_answers_a_noop_report_and_read_only_refuses() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, MIND).await;
    let handle = open_handle(&client, MIND).await;
    let report = MindHandle::reindex_vectors(handle.clone())
        .await
        .expect("reindex without an embedder is a no-op");
    assert_eq!(
        (
            report.document_sections,
            report.knowledge_entries,
            report.memory_records,
            report.batches,
        ),
        (0, 0, 0, 0)
    );
    handle.with_mut(|handle| handle.close());
    shutdown(client).await;

    let read_only = open_read_only(&root).await;
    let read_only_handle = open_handle(&read_only, MIND).await;
    let (code, _, details) = refusal(
        MindHandle::reindex_vectors(read_only_handle.clone())
            .await
            .expect_err("read_only reindex is refused"),
    );
    assert_eq!(code, "INTERNAL_ERROR");
    assert_eq!(details["reason"], "READ_ONLY_SECONDARY");
    assert_eq!(details["retry_class"], "retryable");
    read_only_handle.with_mut(|handle| handle.close());
    shutdown(read_only).await;
}

#[tokio::test]
async fn lint_write_reports_structured_violations_and_accepts_valid_inputs() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, MIND).await;
    let handle = open_handle(&client, MIND).await;

    // Secret memory content is reported with the stable rule and field, never echoed.
    let secret = "authorization sk-1234567890abcdef";
    let mut input = lint_input(WriteLintKind::Memory);
    input.subject = Some(SUBJECT.to_owned());
    input.content = Some(json!({ "text": secret }));
    input.extensions = Some(json!({
        "mindcore": {
            "source_id": "docs/secret",
            "quote_span": { "start": 0, "end": secret.len() },
        }
    }));
    let report = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("lintWrite answers a report");
    assert!(!report.ok, "{report:?}");
    assert_eq!(report.violations.len(), 1, "{report:?}");
    let violation = &report.violations[0];
    assert_eq!(violation.rule, "secret_leak");
    assert_eq!(violation.field, "content.text");
    assert!(!violation.message.is_empty());
    assert!(!violation.hint.is_empty());
    assert!(!violation.message.contains("1234567890"));
    assert!(!violation.hint.contains("1234567890"));

    // Placeholder-only content is reported, not refused.
    let mut input = lint_input(WriteLintKind::Memory);
    input.subject = Some(SUBJECT.to_owned());
    input.content = Some(json!({ "text": "TBD" }));
    input.extensions = Some(json!({
        "mindcore": {
            "source_id": "docs/placeholder",
            "quote_span": { "start": 0, "end": 3 },
        }
    }));
    let placeholder = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("lintWrite answers a report");
    assert!(!placeholder.ok, "{placeholder:?}");
    assert!(placeholder.violations.iter().any(|violation| {
        violation.rule == "placeholder_content"
            && violation.field == "content.text"
            && !violation.message.is_empty()
            && !violation.hint.is_empty()
    }));

    // Valid memory, document and knowledge inputs pass.
    let mut input = lint_input(WriteLintKind::Memory);
    input.subject = Some(SUBJECT.to_owned());
    input.content = Some(json!({ "text": "a valid note" }));
    input.extensions = Some(json!({
        "mindcore": {
            "source_id": "docs/note",
            "quote_span": { "start": 0, "end": 5 },
        }
    }));
    let memory = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("valid memory lints");
    assert!(memory.ok, "{memory:?}");
    assert!(memory.violations.is_empty());

    let mut input = lint_input(WriteLintKind::Document);
    input.text = Some("# Notes\n\nNorth gate policy details.\n".to_owned());
    let document = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("valid document lints");
    assert!(document.ok, "{document:?}");

    let mut input = lint_input(WriteLintKind::Knowledge);
    input.entry = Some(knowledge_entry_json(ENTRY, "the gate closes at dusk"));
    let knowledge = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("valid knowledge lints");
    assert!(knowledge.ok, "{knowledge:?}");

    // A live knowledge entry backs the valid cognition evidence.
    MindHandle::knowledge_put(
        handle.clone(),
        KnowledgePutWriteRequest {
            idempotency_key: "v06-kp-gate".to_owned(),
            entry: knowledge_entry_json(ENTRY, "the gate closes at dusk"),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the evidence entry is written");

    let evidence = json!([{
        "kind": "knowledge_entry",
        "namespace": "mindcore",
        "id": ENTRY,
    }]);
    let mut input = lint_input(WriteLintKind::Cognition);
    input.record = Some(belief_record(evidence, "the gate closes at dusk"));
    let cognition = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("valid cognition lints");
    assert!(cognition.ok, "{cognition:?}");

    // A missing evidence citation is a stable violation, not a refusal.
    let mut input = lint_input(WriteLintKind::Cognition);
    input.record = Some(belief_record(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_missing",
        }]),
        "the gate closes at dusk",
    ));
    let missing = MindHandle::lint_write(handle.clone(), input)
        .await
        .expect("missing evidence answers a report");
    assert!(!missing.ok, "{missing:?}");
    assert_eq!(missing.violations.len(), 1, "{missing:?}");
    assert_eq!(missing.violations[0].rule, "evidence_unavailable");
    assert_eq!(missing.violations[0].field, "basis.evidence");

    // A malformed cognition record crosses as a structured refusal.
    let mut input = lint_input(WriteLintKind::Cognition);
    input.record = Some(json!({ "kind": "belief", "record_id": "cog_invalid" }));
    let (code, _, _) = refusal(
        MindHandle::lint_write(handle.clone(), input)
            .await
            .expect_err("a malformed cognition record is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");

    // lintWrite wrote nothing beyond the explicit knowledgePut above.
    let page = MindHandle::knowledge_list_page(
        handle.clone(),
        KnowledgeListPageOptions {
            limit: 10,
            cursor: None,
        },
    )
    .await
    .expect("the knowledge page reads");
    assert_eq!(
        page.entries
            .iter()
            .filter(|entry| entry.entry_id == ENTRY)
            .count(),
        1,
        "only the explicit knowledgePut created the entry"
    );
    let records = MindHandle::records_list(
        handle.clone(),
        RecordsListInput {
            subject_id: Some(SUBJECT.to_owned()),
            profile_subject: None,
            scope: None,
            include_tombstoned: None,
            limit: None,
            cursor: None,
        },
    )
    .await
    .expect("the record list reads");
    assert!(
        records.records.is_empty(),
        "lintWrite created no memory records"
    );

    handle.with_mut(|handle| handle.close());
    shutdown(client).await;
}

#[tokio::test]
async fn cognition_append_commits_replays_and_refuses_without_mutating_the_store() {
    let dir = TempDir::new().expect("a temporary root");
    let root = dir.path().join("authority");
    let client = open(&root).await;
    create(&client, MIND).await;
    let handle = open_handle(&client, MIND).await;
    let carrier = handle.with(|handle| handle.carrier_entry_id());
    assert_eq!(carrier, "ke_carrier");

    MindHandle::knowledge_put(
        handle.clone(),
        KnowledgePutWriteRequest {
            idempotency_key: "v06-kp-gate".to_owned(),
            entry: knowledge_entry_json(ENTRY, "the gate closes at dusk"),
            expected_base_revision: None,
        },
    )
    .await
    .expect("the evidence entry is written");

    let evidence = json!([{
        "kind": "knowledge_entry",
        "namespace": "mindcore",
        "id": ENTRY,
    }]);
    let record = belief_record(evidence.clone(), "the gate closes at dusk");
    let first = MindHandle::cognition_append(
        handle.clone(),
        CognitionAppendInput {
            record: record.clone(),
            expected_carrier_revision: 1,
            idempotency_key: "cog-v06-1".to_owned(),
        },
    )
    .await
    .expect("the cognition append commits");
    assert_eq!(first.record_id, "cog_gate_closed");
    assert_eq!(first.carrier_revision, 2);
    assert_eq!(first.append_seq, 1);
    assert!(!first.replayed);
    assert_eq!(first.receipt.state, WriteReceiptState::Committed);
    assert!(!first.receipt.replayed);
    assert_eq!(first.receipt.idempotency_key, "cog-v06-1");
    assert!(!first.receipt.receipt_id.is_empty());
    assert!(first.receipt.request_digest.is_some());
    assert_eq!(
        first.receipt.provenance.operation,
        WriteOperationKind::CognitionAppend
    );
    assert_eq!(
        first.receipt.provenance.artifact_ids,
        vec!["cog_gate_closed".to_owned()]
    );
    assert_eq!(first.receipt.provenance.committed_revision, Some(2));

    let held = MindHandle::write_receipt(
        handle.clone(),
        WriteReceiptQuery {
            operation: WriteOperationKind::CognitionAppend,
            idempotency_key: "cog-v06-1".to_owned(),
            request_digest: None,
        },
    )
    .await
    .expect("the receipt resolves");
    assert_eq!(held.state, WriteReceiptState::Committed);
    assert_eq!(held.receipt_id, first.receipt.receipt_id);
    assert_eq!(
        held.provenance.operation,
        WriteOperationKind::CognitionAppend
    );
    assert_eq!(
        held.provenance.artifact_ids,
        vec!["cog_gate_closed".to_owned()]
    );
    assert_eq!(held.provenance.committed_revision, Some(2));

    let replay = MindHandle::cognition_append(
        handle.clone(),
        CognitionAppendInput {
            record: record.clone(),
            expected_carrier_revision: 1,
            idempotency_key: "cog-v06-1".to_owned(),
        },
    )
    .await
    .expect("the same request replays");
    assert!(replay.replayed);
    assert!(replay.receipt.replayed);
    assert_eq!(replay.record_id, first.record_id);
    assert_eq!(replay.carrier_revision, first.carrier_revision);
    assert_eq!(replay.append_seq, first.append_seq);
    assert_eq!(replay.receipt.receipt_id, first.receipt.receipt_id);
    assert_eq!(replay.receipt.provenance.committed_revision, Some(2));

    // The same key carrying another record conflicts without appending a second record.
    let (code, _, _) = refusal(
        MindHandle::cognition_append(
            handle.clone(),
            CognitionAppendInput {
                record: belief_record(evidence.clone(), "a changed belief"),
                expected_carrier_revision: 1,
                idempotency_key: "cog-v06-1".to_owned(),
            },
        )
        .await
        .expect_err("another record under the same key conflicts"),
    );
    assert_eq!(code, "IDEMPOTENCY_CONFLICT");

    // Missing evidence and secret content refuse through Write Lint without storing a receipt.
    let missing = belief_record(
        json!([{
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_missing",
        }]),
        "the gate closes at dusk",
    );
    let (code, _, details) = refusal(
        MindHandle::cognition_append(
            handle.clone(),
            CognitionAppendInput {
                record: missing,
                expected_carrier_revision: 2,
                idempotency_key: "cog-v06-missing".to_owned(),
            },
        )
        .await
        .expect_err("missing evidence is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["code"], "WRITE_LINT_FAILED");
    assert!(details["violations"].as_array().is_some_and(|violations| {
        violations.iter().any(|violation| {
            violation["rule"] == "evidence_unavailable" && violation["field"] == "basis.evidence"
        })
    }));

    let secret = "Bearer 1234567890abcdef";
    let (code, message, details) = refusal(
        MindHandle::cognition_append(
            handle.clone(),
            CognitionAppendInput {
                record: belief_record(evidence.clone(), secret),
                expected_carrier_revision: 2,
                idempotency_key: "cog-v06-secret".to_owned(),
            },
        )
        .await
        .expect_err("secret content is refused"),
    );
    assert_eq!(code, "INVALID_INPUT");
    assert_eq!(details["code"], "WRITE_LINT_FAILED");
    assert!(!message.contains("1234567890"));
    assert!(!details.to_string().contains("1234567890"));
    assert!(details["violations"].as_array().is_some_and(|violations| {
        violations
            .iter()
            .any(|violation| violation["rule"] == "secret_leak")
    }));

    for key in ["cog-v06-missing", "cog-v06-secret"] {
        let unheld = MindHandle::write_receipt(
            handle.clone(),
            WriteReceiptQuery {
                operation: WriteOperationKind::CognitionAppend,
                idempotency_key: key.to_owned(),
                request_digest: None,
            },
        )
        .await
        .expect("an unknown receipt resolves");
        assert_eq!(unheld.state, WriteReceiptState::Unknown, "{key}");
    }

    // A cell with knowledge_read but no knowledge_write refuses and changes nothing.
    MindHandle::issue_grant(
        handle.clone(),
        GrantIssueInput {
            principal_id: CELL.to_owned(),
            capabilities: vec!["knowledge_read".to_owned()],
            context_ids: None,
            shared_access: None,
            subject_id: None,
            expires_at: None,
            idempotency_key: "v06-grant-cell".to_owned(),
        },
    )
    .await
    .expect("the read-only cell grant issues");
    let cell = Instance::new(
        MindcoreClient::open_mind_as(client.clone(), MIND.to_owned(), CELL.to_owned())
            .await
            .expect("the cell handle opens"),
    );
    let (code, _, _) = refusal(
        MindHandle::cognition_append(
            cell.clone(),
            CognitionAppendInput {
                record: belief_record(evidence, "the gate closes at dusk"),
                expected_carrier_revision: 2,
                idempotency_key: "cog-v06-cell".to_owned(),
            },
        )
        .await
        .expect_err("a cell without knowledge_write is refused"),
    );
    assert_eq!(code, "NOT_AUTHORIZED");
    cell.with_mut(|handle| handle.close());
    let unheld = MindHandle::write_receipt(
        handle.clone(),
        WriteReceiptQuery {
            operation: WriteOperationKind::CognitionAppend,
            idempotency_key: "cog-v06-cell".to_owned(),
            request_digest: None,
        },
    )
    .await
    .expect("an unknown receipt resolves");
    assert_eq!(unheld.state, WriteReceiptState::Unknown);

    // Every refusal left the carrier and its one record unchanged.
    let cognition = MindHandle::cognition_read(handle.clone())
        .await
        .expect("cognition reads")
        .expect("one appended record");
    assert_eq!(cognition.carrier_revision, 2);
    assert_eq!(cognition.records.len(), 1);
    assert_eq!(cognition.records[0]["record_id"], json!("cog_gate_closed"));

    handle.with_mut(|handle| handle.close());
    shutdown(client).await;
}
