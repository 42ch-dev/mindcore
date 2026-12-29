//! Write Lint precheck, external write-path refusal shapes, and controlled `Mind::cognition_append`
//! through public APIs only.

use async_trait::async_trait;
use chrono::Utc;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{mint, MindId, SpaceId};
use mindcore_base::ir::MemoryRepository;
use mindcore_base::ir::{MemoryGrantRow, ReceiptKey, ReceiptRead, ReviewReceiptIr};
use mindcore_runtime::ingest::{DocumentImport, SourceDocument, SourceDocumentInput};
use mindcore_runtime::journal_dir;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::spoke::entry::activation;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::{
    Capture, CognitionAppendRequest, Embedder, EmbeddingIdentity, KnowledgePutOutcome,
    MemoryRecordsCreateRequest, MemoryRecordsPromoteRequest, MemoryRecordsUpdateRequest, Mind,
    MindProviders, Principal, SpiError, SpokeReject, SpokeRejectCode, SpokeResult,
    TenantAuthorities, WriteLintReport, WriteLintRequest, WriteLintViolation,
};
use mindcore_sqlite::{MindStore, SqliteMemoryRepository};
use serde_json::{json, Map, Number, Value};
use spoke_schemas::data::knowledge_entry::{
    KnowledgeEntryBody, KnowledgeEntryBodyAttributesItem,
    KnowledgeEntryBodyAttributesItemTraitType, KnowledgeEntryCanonicalName,
};
use spoke_schemas::memory_candidates_review_request::Decision;
use spoke_schemas::KnowledgeEntry;
use std::collections::HashMap;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tempfile::TempDir;

const TENANT: &str = "acme";
const OWNER: &str = "caller_wren";
const SUBJECT: &str = "subj_wren";
const MIND: &str = "spc_write_lint";
const COG_OPERATION: &str = "cognition.append";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn reject_of<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a rejection"),
    }
}

fn reject_code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    reject_of(result).code
}

fn principal(caller: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": caller,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("principal")
}

fn entry(entry_id: &str, canonical_name: &str, summary: Option<&str>) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: summary.map(str::to_owned),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from(canonical_name.to_owned())
            .expect("canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_owned(),
        entry_type: "fact".to_owned(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: Some(1),
        schema_version: NonZeroU64::new(1).expect("schema baseline"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            }))
            .expect("anchor"),
        ),
        status: "confirmed".to_owned(),
        updated_at: None,
    }
}

fn capture<'a>(
    subject: &'a str,
    content: &'a Value,
    extensions: Option<&'a Value>,
    key: &'a str,
) -> Capture<'a> {
    Capture {
        subject,
        context: None,
        content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: key,
        extensions,
    }
}

fn anchor(source: &str, text: &str) -> Value {
    json!({
        "mindcore": {
            "source_id": source,
            "quote_span": { "start": 0, "end": text.len() },
        }
    })
}

struct Fixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<TenantRepos>,
    handle: Mind,
    collection: String,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().expect("temporary root");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    let store = MindStore::from_tenant(&tenant, mindcore_runtime::HostServices::single_threaded());
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: Some(MindId::new(MIND)),
            display_name: Some("Write Lint".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let collection = mindcore_sqlite::minds::knowledge_collection_of(&created.id);
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).expect("journal root");
    let handle = ok(Mind::open_authenticated(&store, principal(OWNER), MIND, &repos).await)
        .with_journal_publisher(journal_dir(journal));
    Fixture {
        _dir: dir,
        store,
        repos,
        handle,
        collection,
    }
}

impl Fixture {
    fn with_providers(mut self, providers: MindProviders) -> Self {
        self.handle = self.handle.with_providers(providers);
        self
    }

    async fn ensure_subject(&self) {
        ok(self
            .handle
            .ensure_subject(
                &serde_json::from_value(json!({
                    "space_id": MIND,
                    "subject_id": SUBJECT,
                }))
                .expect("subject request"),
            )
            .await);
    }

    async fn capture_and_promote(&self, key: &str, text: &str) -> String {
        let content = json!({ "text": text });
        let ext = anchor(&format!("docs/{key}"), text);
        let captured = ok(self
            .handle
            .capture(&capture(SUBJECT, &content, Some(&ext), key))
            .await);
        let body = serde_json::to_value(&captured).expect("capture json");
        let candidate_id = body["result"]["candidate_ids"][0]
            .as_str()
            .expect("candidate id")
            .to_owned();
        let decision: Decision =
            serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
        let reviewed = ok(self
            .handle
            .review(&candidate_id, &decision, &format!("rev-{key}"))
            .await);
        serde_json::to_value(&reviewed).expect("review json")["result"]["record_ids"][0]
            .as_str()
            .expect("record id")
            .to_owned()
    }

    async fn grant(&self, principal: &str, capabilities: &[&str]) {
        let row = MemoryGrantRow {
            grant_id: mint("grt"),
            space_id: SpaceId::new(MIND),
            subject_id: None,
            principal_id: CallerId::new(principal),
            capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
            context_ids: Vec::new(),
            shared_access: false,
            expires_at: None,
            revoked_at: None,
            revision: Number::from(1),
            created_at: Utc::now().to_rfc3339(),
            extensions: Map::new(),
        };
        let mut lease = self.store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin");
        SqliteMemoryRepository
            .insert_grant(&mut tx, &row)
            .await
            .expect("insert grant");
        tx.commit().await.expect("commit grant");
        drop(lease);
    }

    async fn cognition_row_counts(&self) -> (i64, i64) {
        let mut lease = self.store.connection().acquire().await.expect("conn");
        let records: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cognition_records WHERE entry_id = 'ke_carrier'",
        )
        .fetch_one(&mut *lease)
        .await
        .expect("cognition count");
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries WHERE entry_id = 'ke_carrier'",
        )
        .fetch_one(&mut *lease)
        .await
        .expect("carrier revision");
        (records, revision)
    }

    async fn knowledge_row_count(&self, entry_id: &str) -> i64 {
        let mut lease = self.store.connection().acquire().await.expect("conn");
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(&self.collection)
        .bind(entry_id)
        .fetch_one(&mut *lease)
        .await
        .expect("knowledge row count")
    }

    async fn memory_counts(&self) -> (i64, i64) {
        let mut lease = self.store.connection().acquire().await.expect("conn");
        let candidates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
            .fetch_one(&mut *lease)
            .await
            .expect("candidate count");
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts")
            .fetch_one(&mut *lease)
            .await
            .expect("receipt count");
        (candidates, receipts)
    }

    async fn stored_receipt(&self, operation: &str, key: &str) -> Option<ReviewReceiptIr> {
        let mut lease = self.store.connection().acquire().await.expect("conn");
        let mut tx = lease.transaction().await.expect("begin");
        let read = SqliteMemoryRepository
            .review_receipt(
                &mut tx,
                &ReceiptKey {
                    space: SpaceId::new(MIND),
                    requester: CallerId::new(OWNER),
                    operation: operation.to_owned(),
                    idempotency_key: key.to_owned(),
                },
            )
            .await
            .expect("receipt read");
        tx.rollback().await.expect("rollback");
        match read {
            Some(ReceiptRead::Retained(receipt)) => Some(*receipt),
            _ => None,
        }
    }
}

fn knowledge_request(entry: KnowledgeEntry) -> WriteLintRequest {
    WriteLintRequest::Knowledge {
        entry: Box::new(entry),
    }
}

fn memory_request(content: Value, extensions: Option<Value>) -> WriteLintRequest {
    WriteLintRequest::Memory {
        subject: SUBJECT.to_owned(),
        context: None,
        content,
        extensions,
    }
}

fn cognition_request(record: Value) -> WriteLintRequest {
    WriteLintRequest::Cognition {
        record: Box::new(record),
    }
}

fn belief_record(evidence: Value, statement: &str) -> Value {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": "cog_gate_closed",
        "holder": {
            "kind": "knowledge_entry",
            "namespace": "mindcore",
            "id": "ke_carrier",
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": "ke_carrier",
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

fn append_request(record: Value, key: &str) -> CognitionAppendRequest {
    CognitionAppendRequest {
        record,
        expected_carrier_revision: 1,
        idempotency_key: key.to_owned(),
    }
}

fn write_lint_failed(reject: &SpokeReject) -> &[Value] {
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    let details = reject.details.as_ref().expect("write lint details");
    assert_eq!(
        details.get("code").and_then(Value::as_str),
        Some("WRITE_LINT_FAILED"),
        "{details:?}"
    );
    let violations = details
        .get("violations")
        .and_then(Value::as_array)
        .expect("violations array");
    assert!(!violations.is_empty());
    for violation in violations {
        let object = violation.as_object().expect("violation object");
        for member in ["rule", "field", "message", "hint"] {
            assert!(
                object
                    .get(member)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty()),
                "violation lacks {member}: {violation}"
            );
        }
    }
    violations
}

fn violation_has(violations: &[Value], rule: &str, field: &str) -> bool {
    violations.iter().any(|violation| {
        violation["rule"].as_str() == Some(rule) && violation["field"].as_str() == Some(field)
    })
}

fn typed_violation_has(violations: &[WriteLintViolation], rule: &str, field: &str) -> bool {
    violations
        .iter()
        .any(|violation| violation.rule == rule && violation.field == field)
}

#[tokio::test]
async fn lint_write_is_read_only_and_returns_structured_violations() {
    let fixture = fixture().await;
    let before_tx = fixture.store.connection().transactions();

    let valid_knowledge = ok(fixture
        .handle
        .lint_write(knowledge_request(entry(
            "ke_valid",
            "North gate policy",
            Some("keep the gate closed at dusk"),
        )))
        .await);
    assert_eq!(
        valid_knowledge,
        WriteLintReport {
            ok: true,
            violations: Vec::new()
        }
    );
    let valid_memory = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "the north gate stays closed at dusk" }),
            Some(anchor("docs/gate", "the north gate stays closed at dusk")),
        ))
        .await);
    assert!(valid_memory.ok, "{valid_memory:?}");
    let whitespace_memory = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "   " }),
            Some(anchor("docs/blank", "   ")),
        ))
        .await);
    assert!(
        whitespace_memory.ok,
        "whitespace capture passes lint as the zero-candidate drop path: {whitespace_memory:?}"
    );
    let no_extensions_memory = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "the north gate stays closed at dusk" }),
            None,
        ))
        .await);
    assert!(
        no_extensions_memory.ok,
        "missing extensions falls through to the adapter anchor refusal, matching capture: {no_extensions_memory:?}"
    );
    let placeholder_memory = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "TODO" }),
            Some(anchor("docs/todo", "TODO")),
        ))
        .await);
    assert!(typed_violation_has(
        &placeholder_memory.violations,
        "placeholder_content",
        "content.text"
    ));

    let secret = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "token ghp_1234567890abcdef leaked" }),
            Some(anchor("docs/gate", "token ghp_1234567890abcdef leaked")),
        ))
        .await);
    assert!(!secret.ok);
    assert!(typed_violation_has(
        &secret.violations,
        "secret_leak",
        "content.text"
    ));
    assert!(secret
        .violations
        .iter()
        .all(|v| !v.message.contains("1234567890")));

    let placeholder = ok(fixture
        .handle
        .lint_write(knowledge_request(entry("ke_todo", "TODO", Some("TODO"))))
        .await);
    assert!(!placeholder.ok);
    assert!(typed_violation_has(
        &placeholder.violations,
        "placeholder_content",
        "body.summary"
    ));

    let oversized = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "x".repeat(65_537) }),
            Some(anchor("docs/big", "x")),
        ))
        .await);
    assert!(typed_violation_has(
        &oversized.violations,
        "text_too_long",
        "content.text"
    ));

    let shell = ok(fixture
        .handle
        .lint_write(knowledge_request(entry("ke_shell", "ke_shell", None)))
        .await);
    assert!(typed_violation_has(
        &shell.violations,
        "empty_shell_knowledge",
        "body"
    ));

    let mut owned = entry("ke_owned", "owned row", Some("keep it"));
    owned.owner = Some("someone".try_into().expect("owner"));
    let owned_report = ok(fixture.handle.lint_write(knowledge_request(owned)).await);
    assert!(typed_violation_has(
        &owned_report.violations,
        "unauthorized_field",
        "owner"
    ));

    let control = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "north gate\u{0007}closed" }),
            Some(anchor("docs/control", "north gate")),
        ))
        .await);
    assert!(typed_violation_has(
        &control.violations,
        "illegal_control_char",
        "content.text"
    ));

    let bad_provenance = ok(fixture
        .handle
        .lint_write(memory_request(
            json!({ "text": "a valid note" }),
            Some(json!({ "mindcore": {
                "provenance_kind": "document_span",
                "source_id": "docs/gate",
                "quote_span": { "start": 5, "end": 2 },
            }})),
        ))
        .await);
    assert!(typed_violation_has(
        &bad_provenance.violations,
        "provenance_invalid",
        "extensions.mindcore"
    ));

    let after_tx = fixture.store.connection().transactions();
    assert!(
        after_tx >= before_tx,
        "lint_write may open read transactions but writes nothing"
    );
    let (candidates, receipts) = fixture.memory_counts().await;
    assert_eq!((candidates, receipts), (0, 0));
    assert_eq!(fixture.knowledge_row_count("ke_valid").await, 0);
}

#[tokio::test]
async fn external_writes_refuse_write_lint_failures_without_partial_writes() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;

    let whitespace_content = json!({ "text": "   " });
    let whitespace_ext = anchor("docs/blank-capture", "   ");
    let whitespace_outcome = ok(fixture
        .handle
        .capture_with_receipt(&capture(
            SUBJECT,
            &whitespace_content,
            Some(&whitespace_ext),
            "cap-whitespace",
        ))
        .await);
    let whitespace_body = serde_json::to_value(&whitespace_outcome.response).expect("capture json");
    assert_eq!(
        whitespace_body["result"]["candidate_ids"],
        json!([]),
        "whitespace capture settles as the zero-candidate drop path"
    );
    assert_eq!(whitespace_body["result"]["classified"], 0);

    let secret = "authorization sk-1234567890abcdef";
    let secret_content = json!({ "text": secret });
    let secret_ext = anchor("docs/secret", secret);
    let reject = reject_of(
        fixture
            .handle
            .capture(&capture(
                SUBJECT,
                &secret_content,
                Some(&secret_ext),
                "cap-secret",
            ))
            .await,
    );
    let violations = write_lint_failed(&reject);
    assert!(violation_has(violations, "secret_leak", "content.text"));
    assert!(
        !reject.message.contains("1234567890"),
        "the refusal never echoes the secret"
    );

    let placeholder_content = json!({ "text": "TBD" });
    let placeholder_ext = anchor("docs/placeholder", "TBD");
    let reject = reject_of(
        fixture
            .handle
            .capture(&capture(
                SUBJECT,
                &placeholder_content,
                Some(&placeholder_ext),
                "cap-placeholder",
            ))
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "placeholder_content",
        "content.text"
    ));

    let bad_ext = json!({ "mindcore": {
        "provenance_kind": "manual_note",
        "source_id": "manual:operator_7",
        "author_id": "operator_7",
        "note": "kept",
    }});
    let good_content = json!({ "text": "a valid memory note" });
    let reject = reject_of(
        fixture
            .handle
            .capture(&capture(
                SUBJECT,
                &good_content,
                Some(&bad_ext),
                "cap-bad-provenance",
            ))
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "provenance_invalid",
        "extensions.mindcore"
    ));

    let (candidates, _) = fixture.memory_counts().await;
    assert_eq!(candidates, 0, "refused captures stored nothing");

    let secret_entry = entry("ke_secret", "Leaked key", Some(secret));
    let reject = reject_of(
        fixture
            .handle
            .knowledge_put(secret_entry, None, "kp-secret")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "body.summary"
    ));

    let placeholder_entry = entry("ke_todo", "TODO", Some("TODO"));
    let reject = reject_of(
        fixture
            .handle
            .knowledge_put(placeholder_entry, None, "kp-todo")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "placeholder_content",
        "body.summary"
    ));
    assert_eq!(fixture.knowledge_row_count("ke_secret").await, 0);
    assert_eq!(fixture.knowledge_row_count("ke_todo").await, 0);

    let valid_outcome: KnowledgePutOutcome = ok(fixture
        .handle
        .knowledge_put(
            entry(
                "ke_valid",
                "North gate policy",
                Some("keep the gate closed"),
            ),
            None,
            "kp-valid",
        )
        .await);
    assert_eq!(valid_outcome.entry.revision, Some(1));
}

#[tokio::test]
async fn knowledge_non_summary_fields_fail_write_lint_and_knowledge_put() {
    let fixture = fixture().await;
    let attribute = |value: &str| KnowledgeEntryBodyAttributesItem {
        display_type: None,
        max_value: None,
        trait_type: KnowledgeEntryBodyAttributesItemTraitType::try_from("tier")
            .expect("trait type"),
        value: spoke_schemas::data::knowledge_entry::KnowledgeEntryBodyAttributesItemValue::String(
            value.to_owned(),
        ),
    };

    let mut secret_entry = entry("ke_attr_secret", "North gate policy", None);
    secret_entry
        .body
        .attributes
        .push(attribute("token ghp_1234567890abcdef"));
    let report = ok(fixture
        .handle
        .lint_write(knowledge_request(secret_entry.clone()))
        .await);
    assert!(!report.ok);
    assert!(typed_violation_has(
        &report.violations,
        "secret_leak",
        "body.attributes.value"
    ));
    assert!(report
        .violations
        .iter()
        .all(|v| !v.message.contains("1234567890")));
    let reject = reject_of(
        fixture
            .handle
            .knowledge_put(secret_entry, None, "kp-attr-secret")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "body.attributes.value"
    ));
    assert!(!reject.message.contains("1234567890"));
    assert_eq!(fixture.knowledge_row_count("ke_attr_secret").await, 0);

    let mut state_entry = entry("ke_state_control", "North gate policy", None);
    state_entry
        .body
        .state
        .insert("note".to_owned(), json!("gate\u{0007}closed"));
    let report = ok(fixture
        .handle
        .lint_write(knowledge_request(state_entry.clone()))
        .await);
    assert!(typed_violation_has(
        &report.violations,
        "illegal_control_char",
        "body.state"
    ));
    let reject = reject_of(
        fixture
            .handle
            .knowledge_put(state_entry, None, "kp-state-control")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "illegal_control_char",
        "body.state"
    ));
    assert_eq!(fixture.knowledge_row_count("ke_state_control").await, 0);

    let mut clean = entry("ke_clean_attributes", "North gate policy", None);
    clean.body.attributes.push(attribute("red"));
    let report = ok(fixture
        .handle
        .lint_write(knowledge_request(clean.clone()))
        .await);
    assert!(
        report.ok,
        "short attribute values are not blank content: {report:?}"
    );
    ok(fixture
        .handle
        .knowledge_put(clean, None, "kp-clean-attributes")
        .await);
}

#[tokio::test]
async fn lint_write_reports_the_same_cognition_shape_refusal_as_cognition_append() {
    let fixture = fixture().await;
    let malformed = json!({ "kind": "belief", "record_id": "cog_invalid" });
    let lint = reject_of(
        fixture
            .handle
            .lint_write(cognition_request(malformed.clone()))
            .await,
    );
    let append = reject_of(
        fixture
            .handle
            .cognition_append(append_request(malformed, "cog-malformed-lint"))
            .await,
    );
    assert_eq!(lint.code, SpokeRejectCode::InvalidInput);
    assert_eq!(lint.code, append.code);
    assert_eq!(lint.message, append.message);
    assert_eq!(lint.details, append.details);
}

#[tokio::test]
async fn cognition_evidence_missing_and_unreadable_are_indistinguishable() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;
    let live_record = fixture
        .capture_and_promote("cap-live-record", "the gate closes at dusk")
        .await;
    ok(fixture
        .handle
        .knowledge_put(
            entry(
                "ke_gate",
                "North gate policy",
                Some("the gate closes at dusk"),
            ),
            None,
            "kp-gate",
        )
        .await);

    let live_evidence =
        json!({ "kind": "memory_record", "namespace": "mindcore", "id": live_record });
    let valid = ok(fixture
        .handle
        .lint_write(cognition_request(belief_record(
            json!([live_evidence]),
            "the gate closes at dusk",
        )))
        .await);
    assert!(valid.ok, "{valid:?}");

    let missing_report = ok(fixture
        .handle
        .lint_write(cognition_request(belief_record(
            json!([{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_missing" }]),
            "the gate closes at dusk",
        )))
        .await);
    assert!(!missing_report.ok);
    assert_eq!(missing_report.violations.len(), 1);
    let missing = &missing_report.violations[0];

    let reader = "caller_reader";
    fixture.grant(reader, &["knowledge_read"]).await;
    let reader_handle =
        ok(Mind::open_authenticated(&fixture.store, principal(reader), MIND, &fixture.repos).await);
    let unreadable_report = ok(reader_handle
        .lint_write(cognition_request(belief_record(
            json!([{ "kind": "memory_record", "namespace": "mindcore", "id": live_record }]),
            "the gate closes at dusk",
        )))
        .await);
    assert!(!unreadable_report.ok);
    assert_eq!(
        unreadable_report.violations, missing_report.violations,
        "missing and unreadable evidence must produce the same violation"
    );
    assert_eq!(missing.rule, "evidence_unavailable");
    assert!(!missing.message.contains(&live_record));
}

#[tokio::test]
async fn cognition_append_commits_once_in_one_transaction_and_replays() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;
    let live_record = fixture
        .capture_and_promote("cap-evidence", "the north gate closes at dusk")
        .await;
    ok(fixture
        .handle
        .knowledge_put(
            entry(
                "ke_gate",
                "North gate policy",
                Some("the north gate closes"),
            ),
            None,
            "kp-gate",
        )
        .await);
    let record = belief_record(
        json!([
            { "kind": "memory_record", "namespace": "mindcore", "id": live_record },
            { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_gate" },
        ]),
        "the north gate closes at dusk",
    );
    let request = append_request(record, "cog-append-1");
    let before_tx = fixture.store.connection().transactions();

    let outcome = ok(fixture.handle.cognition_append(request.clone()).await);
    let after_tx = fixture.store.connection().transactions();
    assert_eq!(
        after_tx - before_tx,
        1,
        "one BEGIN IMMEDIATE transaction covers validation, append and receipt"
    );
    assert_eq!(outcome.record_id, "cog_gate_closed");
    assert_eq!(outcome.carrier_revision, 2);
    assert_eq!(outcome.append_seq, 1);
    assert!(!outcome.replayed);
    assert_eq!(
        outcome.receipt.receipt_id,
        fixture
            .stored_receipt(COG_OPERATION, "cog-append-1")
            .await
            .expect("receipt stored")
            .receipt_id
    );

    let replay = ok(fixture.handle.cognition_append(request.clone()).await);
    assert!(replay.replayed);
    assert_eq!(replay.receipt.receipt_id, outcome.receipt.receipt_id);
    assert_eq!(replay.carrier_revision, outcome.carrier_revision);
    assert_eq!(replay.append_seq, outcome.append_seq);
    assert_eq!(fixture.cognition_row_counts().await, (1, 2));

    let conflict = reject_code(
        fixture
            .handle
            .cognition_append(append_request(
                belief_record(
                    json!([{ "kind": "memory_record", "namespace": "mindcore", "id": live_record }]),
                    "a changed belief",
                ),
                "cog-append-1",
            ))
            .await,
    );
    assert_eq!(conflict, SpokeRejectCode::IdempotencyConflict);

    let cognition = ok(fixture.handle.cognition_read().await).expect("one record");
    assert_eq!(cognition.records.len(), 1);
    assert_eq!(cognition.records[0]["record_id"], "cog_gate_closed");
}

#[tokio::test]
async fn cognition_append_refusals_leave_the_store_unchanged() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;
    let live_record = fixture
        .capture_and_promote("cap-evidence-refusals", "the gate closes at dusk")
        .await;

    let before_tx = fixture.store.connection().transactions();
    let valid = belief_record(
        json!([{ "kind": "memory_record", "namespace": "mindcore", "id": live_record }]),
        "the gate closes at dusk",
    );

    let missing = belief_record(
        json!([{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_missing" }]),
        "the gate closes at dusk",
    );
    let reject = reject_of(
        fixture
            .handle
            .cognition_append(append_request(missing, "cog-missing"))
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "evidence_unavailable",
        "basis.evidence"
    ));

    let secret = belief_record(
        json!([{ "kind": "memory_record", "namespace": "mindcore", "id": live_record }]),
        "Bearer 1234567890abcdef",
    );
    let reject = reject_of(
        fixture
            .handle
            .cognition_append(append_request(secret, "cog-secret"))
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "record.target.text"
    ));
    assert!(!reject.message.contains("1234567890"));

    let malformed = json!({ "kind": "belief", "record_id": "cog_invalid" });
    let reject = reject_code(
        fixture
            .handle
            .cognition_append(append_request(malformed, "cog-invalid"))
            .await,
    );
    assert_eq!(reject, SpokeRejectCode::InvalidInput);

    let empty_key = reject_code(
        fixture
            .handle
            .cognition_append(append_request(valid.clone(), ""))
            .await,
    );
    assert_eq!(empty_key, SpokeRejectCode::InvalidInput);

    let stale = reject_code(
        fixture
            .handle
            .cognition_append(CognitionAppendRequest {
                record: valid.clone(),
                expected_carrier_revision: 99,
                idempotency_key: "cog-stale".to_owned(),
            })
            .await,
    );
    assert_eq!(stale, SpokeRejectCode::StoredRevisionStale);

    let writer = "caller_writer";
    fixture.grant(writer, &["knowledge_read"]).await;
    let writer_handle =
        ok(Mind::open_authenticated(&fixture.store, principal(writer), MIND, &fixture.repos).await);
    let not_authorized = reject_code(
        writer_handle
            .cognition_append(append_request(valid.clone(), "cog-unauthorized"))
            .await,
    );
    assert_eq!(not_authorized, SpokeRejectCode::NotAuthorized);

    assert_eq!(
        fixture.cognition_row_counts().await,
        (0, 1),
        "every refusal leaves the carrier and record rows unchanged"
    );
    assert!(
        fixture.store.connection().transactions() >= before_tx,
        "rejected calls leave no partial write"
    );
    assert!(
        fixture
            .stored_receipt(COG_OPERATION, "cog-missing")
            .await
            .is_none(),
        "a refused append records no receipt"
    );

    let committed = ok(fixture
        .handle
        .cognition_append(append_request(valid, "cog-good"))
        .await);
    assert_eq!(committed.carrier_revision, 2);
    assert_eq!(fixture.cognition_row_counts().await, (1, 2));
}

#[tokio::test]
async fn document_writes_refuse_write_lint_failures_and_keep_valid_paragraphs() {
    let fixture = fixture().await;
    let document = |entry_id: &str, bytes: &str| SourceDocument {
        entry_id: entry_id.to_owned(),
        bytes: bytes.to_owned(),
    };

    let secret = "authorization sk-1234567890abcdef";
    let reject = reject_of(
        fixture
            .handle
            .write_document(&document("spec.secret", secret), None, "wd-secret")
            .await,
    );
    let violations = write_lint_failed(&reject);
    assert!(violation_has(violations, "secret_leak", "bytes"));
    assert!(!reject.message.contains("1234567890"));
    assert!(
        !serde_json::to_string(&Value::Object(
            reject.details.clone().expect("write lint details")
        ))
        .expect("details encode")
        .contains("1234567890"),
        "the refusal never echoes the secret"
    );

    let reject = reject_of(
        fixture
            .handle
            .write_document(
                &document("spec.control", "line one\u{0007}line two"),
                None,
                "wd-control",
            )
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "illegal_control_char",
        "bytes"
    ));

    let reject = reject_of(
        fixture
            .handle
            .write_document(&document("spec.todo", "TODO"), None, "wd-todo")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "placeholder_content",
        "bytes"
    ));

    let reject = reject_of(
        fixture
            .handle
            .write_document(&document("spec.blank", " \n\t"), None, "wd-blank")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "blank_content",
        "bytes"
    ));
    for entry_id in ["spec.secret", "spec.control", "spec.todo", "spec.blank"] {
        assert!(
            matches!(
                fixture.handle.read_document(entry_id, 1).await,
                SpokeResult::Reject(_)
            ),
            "the refused document {entry_id} was not written"
        );
    }

    let text = "# Notes\n\nFirst paragraph with north gate details.\n\nSecond paragraph with more detail.\n";
    let written = ok(fixture
        .handle
        .write_document(&document("spec.valid", text), None, "wd-valid")
        .await);
    assert_eq!(written.entry_id, "spec.valid");
    assert_eq!(written.revision, Some(1));
    let read = ok(fixture.handle.read_document("spec.valid", 1).await);
    assert_eq!(
        read.bytes, text,
        "multi-paragraph document text round-trips"
    );
}

#[tokio::test]
async fn document_lint_write_precheck_and_import_paths_share_document_rules() {
    let fixture = fixture().await;
    let valid = ok(fixture
        .handle
        .lint_write(WriteLintRequest::Document {
            text: "# Notes\n\nFirst paragraph.\n".to_owned(),
        })
        .await);
    assert!(valid.ok, "{valid:?}");

    let secret = "api_key=ghp_1234567890abcdef";
    let report = ok(fixture
        .handle
        .lint_write(WriteLintRequest::Document {
            text: secret.to_owned(),
        })
        .await);
    assert!(!report.ok);
    assert!(typed_violation_has(
        &report.violations,
        "secret_leak",
        "bytes"
    ));
    assert!(report
        .violations
        .iter()
        .all(|v| !v.message.contains("1234567890")));

    let control = ok(fixture
        .handle
        .lint_write(WriteLintRequest::Document {
            text: "line one\u{0007}line two".to_owned(),
        })
        .await);
    assert!(typed_violation_has(
        &control.violations,
        "illegal_control_char",
        "bytes"
    ));

    let blank = ok(fixture
        .handle
        .lint_write(WriteLintRequest::Document {
            text: " \n\t".to_owned(),
        })
        .await);
    assert!(typed_violation_has(
        &blank.violations,
        "blank_content",
        "bytes"
    ));

    let placeholder = ok(fixture
        .handle
        .lint_write(WriteLintRequest::Document {
            text: "TODO".to_owned(),
        })
        .await);
    assert!(typed_violation_has(
        &placeholder.violations,
        "placeholder_content",
        "bytes"
    ));

    let oversized = ok(fixture
        .handle
        .lint_write(WriteLintRequest::Document {
            text: "x".repeat(65_537),
        })
        .await);
    assert!(
        oversized.ok,
        "documents are not subject to the 64 KiB capture ceiling: {oversized:?}"
    );

    let reject = reject_of(
        fixture
            .handle
            .import_documents(&DocumentImport {
                batch_id: "import-secret".to_owned(),
                correction_round: 0,
                documents: vec![SourceDocument {
                    entry_id: "spec.import-secret".to_owned(),
                    bytes: secret.to_owned(),
                }],
            })
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "bytes"
    ));
    assert!(!reject.message.contains("1234567890"));
    assert!(matches!(
        fixture.handle.read_document("spec.import-secret", 1).await,
        SpokeResult::Reject(_)
    ));

    let reject = reject_of(
        fixture
            .handle
            .import_source_documents(
                "import-control",
                &[SourceDocumentInput {
                    bytes: "line one\u{0007}line two".to_owned(),
                    path: None,
                }],
            )
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "illegal_control_char",
        "bytes"
    ));

    let imported = ok(fixture
        .handle
        .import_source_documents(
            "import-valid",
            &[SourceDocumentInput {
                bytes: "a valid imported document\n".to_owned(),
                path: Some("notes/valid.md".to_owned()),
            }],
        )
        .await);
    assert_eq!(imported.result.documents.len(), 1);
}

#[tokio::test]
async fn memory_substructure_record_and_review_content_bypasses_are_closed() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;

    let structured_secret = json!({
        "text": "a valid note",
        "structured": { "token": "ghp_1234567890abcdef" },
    });
    let ext = anchor("docs/structured-secret", "a valid note");
    let report = ok(fixture
        .handle
        .lint_write(memory_request(structured_secret.clone(), Some(ext.clone())))
        .await);
    assert!(!report.ok);
    assert!(typed_violation_has(
        &report.violations,
        "secret_leak",
        "content.structured"
    ));
    let reject = reject_of(
        fixture
            .handle
            .capture(&capture(
                SUBJECT,
                &structured_secret,
                Some(&ext),
                "cap-structured-secret",
            ))
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.structured"
    ));
    assert!(!reject.message.contains("1234567890"));

    let cognition_secret = json!({
        "text": "a valid note",
        "cognition": [{ "statement": "Bearer 1234567890abcdef" }],
    });
    let reject = reject_of(
        fixture
            .handle
            .capture(&capture(
                SUBJECT,
                &cognition_secret,
                Some(&ext),
                "cap-cognition-secret",
            ))
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.cognition"
    ));
    assert_eq!(fixture.memory_counts().await.0, 0);

    let secret_create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "a valid note", "structured": { "api_key": "sk-1234567890abcdef" } },
        "scope": { "visibility": "shared" },
        "idempotency_key": "rec-secret-create",
    }))
    .expect("create request");
    let reject = reject_of(fixture.handle.create_record(&secret_create).await);
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.structured"
    ));
    assert!(!reject.message.contains("1234567890"));

    let create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate closes at dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "rec-create-valid",
    }))
    .expect("create request");
    let created = ok(fixture.handle.create_record(&create).await);
    let created_body = serde_json::to_value(&created).expect("create json");
    let record_id = created_body["result"]["record_id"]
        .as_str()
        .expect("record id")
        .to_owned();

    let secret_update: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "record_id": record_id,
        "expected_revision": 1,
        "content": { "text": "sk-1234567890abcdef" },
        "idempotency_key": "rec-secret-update",
    }))
    .expect("update request");
    let reject = reject_of(fixture.handle.update_record(&secret_update).await);
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.text"
    ));
    assert!(!reject.message.contains("1234567890"));
    let read: serde_json::Value = serde_json::to_value(ok(fixture
        .handle
        .get_record(
            &serde_json::from_value(json!({ "space_id": MIND, "record_id": record_id }))
                .expect("get request"),
        )
        .await))
    .expect("record json");
    assert_eq!(
        read["record"]["content"]["text"],
        "the north gate closes at dusk"
    );
    assert_eq!(read["record"]["revision"], 1);

    let candidate_content = json!({ "text": "the north gate closes at dusk" });
    let candidate_ext = anchor("docs/review-content", "the north gate closes at dusk");
    let captured = ok(fixture
        .handle
        .capture(&capture(
            SUBJECT,
            &candidate_content,
            Some(&candidate_ext),
            "cap-review-content",
        ))
        .await);
    let captured_body = serde_json::to_value(&captured).expect("capture json");
    let candidate_id = captured_body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_owned();

    let override_secret: Decision = serde_json::from_value(json!({
        "action": "promote",
        "content_override": {
            "text": "promoted note",
            "structured": { "token": "ghp_1234567890abcdef" },
        },
    }))
    .expect("override decision");
    let reject = reject_of(
        fixture
            .handle
            .review_with_receipt(&candidate_id, &override_secret, "rev-override-secret")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.structured"
    ));
    assert!(!reject.message.contains("1234567890"));

    let fragment_secret: Decision = serde_json::from_value(json!({
        "action": "fragment",
        "fragments": [{
            "kind": "fact",
            "content": {
                "text": "fragment note",
                "structured": { "api_key": "sk-1234567890abcdef" },
            },
        }],
    }))
    .expect("fragment decision");
    let reject = reject_of(
        fixture
            .handle
            .review_with_receipt(&candidate_id, &fragment_secret, "rev-fragment-secret")
            .await,
    );
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.structured"
    ));

    let promote: Decision =
        serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
    let outcome = ok(fixture
        .handle
        .review_with_receipt(&candidate_id, &promote, "rev-promote-valid")
        .await);
    assert!(!outcome.replayed);
    assert!(fixture
        .stored_receipt("memory.candidates.review", "rev-override-secret")
        .await
        .is_none());
    assert!(fixture
        .stored_receipt("memory.candidates.review", "rev-fragment-secret")
        .await
        .is_none());
}

#[tokio::test]
async fn evidence_storage_failures_propagate_as_errors() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;
    ok(fixture
        .handle
        .knowledge_put(
            entry(
                "ke_corrupt",
                "North gate policy",
                Some("the gate closes at dusk"),
            ),
            None,
            "kp-corrupt",
        )
        .await);
    {
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        let corrupted = sqlx::query(
            "UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?",
        )
        .bind("not json")
        .bind(&fixture.collection)
        .bind("ke_corrupt")
        .execute(&mut *lease)
        .await
        .expect("corrupt knowledge payload");
        assert_eq!(corrupted.rows_affected(), 1);
    }
    let record = belief_record(
        json!([{ "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_corrupt" }]),
        "the gate closes at dusk",
    );
    let reject = reject_of(
        fixture
            .handle
            .lint_write(cognition_request(record.clone()))
            .await,
    );
    assert_eq!(
        reject.code,
        SpokeRejectCode::InternalError,
        "a decode failure is not an evidence_unavailable violation: {reject:?}"
    );
    assert_ne!(
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("code"))
            .and_then(Value::as_str),
        Some("WRITE_LINT_FAILED")
    );
    let reject = reject_of(
        fixture
            .handle
            .cognition_append(append_request(record, "cog-corrupt-evidence"))
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
    assert_eq!(fixture.cognition_row_counts().await, (0, 1));

    let live_record = fixture
        .capture_and_promote("cap-corrupt-memory", "the gate closes at dusk")
        .await;
    {
        let mut lease = fixture.store.connection().acquire().await.expect("conn");
        let corrupted = sqlx::query(
            "UPDATE memory_records SET content_json = ? WHERE record_id = ? AND space_id = ?",
        )
        .bind("not json")
        .bind(&live_record)
        .bind(MIND)
        .execute(&mut *lease)
        .await
        .expect("corrupt memory content");
        assert_eq!(corrupted.rows_affected(), 1);
    }
    let reject = reject_of(
        fixture
            .handle
            .lint_write(cognition_request(belief_record(
                json!([{ "kind": "memory_record", "namespace": "mindcore", "id": live_record }]),
                "the gate closes at dusk",
            )))
            .await,
    );
    assert_eq!(reject.code, SpokeRejectCode::InternalError);
}

struct CountingEmbedder {
    identity: EmbeddingIdentity,
    calls: AtomicUsize,
}

impl CountingEmbedder {
    fn new() -> Self {
        Self {
            identity: EmbeddingIdentity {
                provider_id: "test".to_owned(),
                model_id: "counting".to_owned(),
                model_version: "1".to_owned(),
                dim: 2,
            },
            calls: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl Embedder for CountingEmbedder {
    fn identity(&self) -> Option<&EmbeddingIdentity> {
        Some(&self.identity)
    }

    async fn embed_batch(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(texts.iter().map(|_| vec![1.0, 0.0]).collect())
    }
}

#[tokio::test]
async fn idempotent_replays_do_not_trigger_provider_auto_fill() {
    let embedder = Arc::new(CountingEmbedder::new());
    let fixture = fixture().await.with_providers(MindProviders {
        embedder: Some(embedder.clone()),
        ..Default::default()
    });
    fixture.ensure_subject().await;

    let document = SourceDocument {
        entry_id: "spec.replay-auto-fill".to_owned(),
        bytes: "north gate policy\n".to_owned(),
    };
    let (_, replayed) = ok(fixture
        .handle
        .write_document_with_receipt(&document, None, "wd-replay-auto-fill")
        .await);
    assert!(!replayed);
    let after_document = embedder.calls();
    assert!(after_document >= 1, "fresh document commit auto-fills");
    let (_, replayed) = ok(fixture
        .handle
        .write_document_with_receipt(&document, None, "wd-replay-auto-fill")
        .await);
    assert!(replayed);
    assert_eq!(
        embedder.calls(),
        after_document,
        "replayed document write does not trigger provider auto-fill"
    );

    let create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate closes at dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "rec-replay-create",
    }))
    .expect("create request");
    let created = ok(fixture.handle.create_record(&create).await);
    let after_create = embedder.calls();
    assert!(
        after_create > after_document,
        "fresh record create auto-fills"
    );
    let created_replay = ok(fixture.handle.create_record(&create).await);
    assert_eq!(
        embedder.calls(),
        after_create,
        "replayed record create does not trigger provider auto-fill"
    );
    let created_body = serde_json::to_value(&created).expect("create json");
    let created_replay_body = serde_json::to_value(&created_replay).expect("replay json");
    assert_eq!(
        created_body["receipt_id"],
        created_replay_body["receipt_id"]
    );
    let record_id = created_body["result"]["record_id"]
        .as_str()
        .expect("record id")
        .to_owned();

    let update: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "record_id": record_id,
        "expected_revision": 1,
        "content": { "text": "the north gate closes at dusk and stays locked" },
        "idempotency_key": "rec-replay-update",
    }))
    .expect("update request");
    let updated = ok(fixture.handle.update_record(&update).await);
    let after_update = embedder.calls();
    assert!(
        after_update > after_create,
        "fresh record update auto-fills"
    );
    let updated_replay = ok(fixture.handle.update_record(&update).await);
    assert_eq!(
        embedder.calls(),
        after_update,
        "replayed record update does not trigger provider auto-fill"
    );
    let updated_body = serde_json::to_value(&updated).expect("update json");
    let updated_replay_body = serde_json::to_value(&updated_replay).expect("replay json");
    assert_eq!(
        updated_body["receipt_id"],
        updated_replay_body["receipt_id"]
    );

    let candidate_content = json!({ "text": "the north gate closes at dusk" });
    let candidate_ext = anchor("docs/replay-review", "the north gate closes at dusk");
    let captured = ok(fixture
        .handle
        .capture(&capture(
            SUBJECT,
            &candidate_content,
            Some(&candidate_ext),
            "cap-replay-review",
        ))
        .await);
    let captured_body = serde_json::to_value(&captured).expect("capture json");
    let candidate_id = captured_body["result"]["candidate_ids"][0]
        .as_str()
        .expect("candidate id")
        .to_owned();
    let promote: Decision =
        serde_json::from_value(json!({ "action": "promote" })).expect("promote decision");
    let reviewed = ok(fixture
        .handle
        .review_with_receipt(&candidate_id, &promote, "rev-replay-review")
        .await);
    assert!(!reviewed.replayed);
    let after_review = embedder.calls();
    assert!(after_review > after_update, "fresh review auto-fills");
    let reviewed_replay = ok(fixture
        .handle
        .review_with_receipt(&candidate_id, &promote, "rev-replay-review")
        .await);
    assert!(reviewed_replay.replayed);
    assert_eq!(
        embedder.calls(),
        after_review,
        "replayed review does not trigger provider auto-fill"
    );
    let reviewed_body = serde_json::to_value(&reviewed.response).expect("review json");
    let reviewed_record_id = reviewed_body["result"]["record_ids"][0]
        .as_str()
        .expect("reviewed record id")
        .to_owned();

    let promote_request: MemoryRecordsPromoteRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "record_id": reviewed_record_id,
        "expected_revision": 1,
        "target_scope": { "visibility": "context", "context_id": "ctx_room" },
        "idempotency_key": "rec-replay-promote",
    }))
    .expect("promote request");
    let promoted = ok(fixture.handle.promote_record(&promote_request).await);
    let after_promote = embedder.calls();
    assert!(
        after_promote > after_review,
        "fresh record promote auto-fills"
    );
    let promoted_replay = ok(fixture.handle.promote_record(&promote_request).await);
    assert_eq!(
        embedder.calls(),
        after_promote,
        "replayed record promote does not trigger provider auto-fill"
    );
    let promoted_body = serde_json::to_value(&promoted).expect("promote json");
    let promoted_replay_body = serde_json::to_value(&promoted_replay).expect("replay json");
    assert_eq!(
        promoted_body["receipt_id"],
        promoted_replay_body["receipt_id"]
    );
}

#[tokio::test]
async fn record_create_and_update_refuse_secret_and_placeholder_content() {
    let fixture = fixture().await;
    fixture.ensure_subject().await;

    let create_placeholder: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "TODO" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "rec-placeholder-create",
    }))
    .expect("create request");
    let reject = reject_of(fixture.handle.create_record(&create_placeholder).await);
    assert!(violation_has(
        write_lint_failed(&reject),
        "placeholder_content",
        "content.text"
    ));
    assert!(fixture
        .stored_receipt("memory.records.create", "rec-placeholder-create")
        .await
        .is_none());

    let create_secret: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "sk-1234567890abcdef" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "rec-secret-text-create",
    }))
    .expect("create request");
    let reject = reject_of(fixture.handle.create_record(&create_secret).await);
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.text"
    ));
    assert!(!reject.message.contains("1234567890"));
    assert!(fixture
        .stored_receipt("memory.records.create", "rec-secret-text-create")
        .await
        .is_none());

    let create: MemoryRecordsCreateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "subject_id": SUBJECT,
        "kind": "fact",
        "content": { "text": "the north gate closes at dusk" },
        "scope": { "visibility": "shared" },
        "idempotency_key": "rec-valid-create",
    }))
    .expect("create request");
    let created = ok(fixture.handle.create_record(&create).await);
    let created_body = serde_json::to_value(&created).expect("create json");
    let record_id = created_body["result"]["record_id"]
        .as_str()
        .expect("record id")
        .to_owned();

    let update_placeholder: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "record_id": record_id,
        "expected_revision": 1,
        "content": { "text": "TBD" },
        "idempotency_key": "rec-placeholder-update",
    }))
    .expect("update request");
    let reject = reject_of(fixture.handle.update_record(&update_placeholder).await);
    assert!(violation_has(
        write_lint_failed(&reject),
        "placeholder_content",
        "content.text"
    ));
    assert!(fixture
        .stored_receipt("memory.records.update", "rec-placeholder-update")
        .await
        .is_none());

    let update_secret: MemoryRecordsUpdateRequest = serde_json::from_value(json!({
        "space_id": MIND,
        "record_id": record_id,
        "expected_revision": 1,
        "content": { "text": "api_key=ghp_1234567890abcdef" },
        "idempotency_key": "rec-secret-update-text",
    }))
    .expect("update request");
    let reject = reject_of(fixture.handle.update_record(&update_secret).await);
    assert!(violation_has(
        write_lint_failed(&reject),
        "secret_leak",
        "content.text"
    ));
    assert!(!reject.message.contains("1234567890"));
    assert!(fixture
        .stored_receipt("memory.records.update", "rec-secret-update-text")
        .await
        .is_none());

    let read: Value = serde_json::to_value(ok(fixture
        .handle
        .get_record(
            &serde_json::from_value(json!({ "space_id": MIND, "record_id": record_id }))
                .expect("get request"),
        )
        .await))
    .expect("record json");
    assert_eq!(
        read["record"]["content"]["text"],
        "the north gate closes at dusk"
    );
    assert_eq!(read["record"]["revision"], 1);
}
