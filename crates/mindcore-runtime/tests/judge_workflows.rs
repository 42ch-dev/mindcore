//! Behavioral tests for Track 1B `Judge` capability wiring, hybrid workflow
//! routing, error non-coercion, zero-migration provenance, and P3 read purity.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use mindcore_base::boundary::CallerId;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    AbsorbCandidateOutcome, Capture, ConsolidateItemOutcome, ConsolidateRequest, ConsolidateTarget,
    Judge, Mind, MindProviders, Reasoner, Recall, SpiError, StructuredReasonRequest,
    SystemOneJsonJudge, ABSORB_Q_CONTRADICTS, ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT,
    ABSORB_Q_MULTI_FACT, ABSORB_Q_NOISE, ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES,
    CONSOLIDATE_Q_CONTRADICTION, CONSOLIDATE_Q_DURABLE_PATTERN, CONSOLIDATE_Q_POLICY_REDLINE,
    CONSOLIDATE_Q_STALE_KNOWLEDGE,
};
use mindcore_sqlite::MindStore;
use serde_json::{json, Value};
use spoke_operations::SpokeResult;

const OWNER: &str = "caller_judge_test";
const SUBJECT: &str = "subj_judge_test";

fn ok<T>(result: SpokeResult<T>, step: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => {
            panic!("{step} refused: {}: {}", reject.code, reject.message)
        }
    }
}

async fn setup_mind(dir: &tempfile::TempDir, providers: MindProviders) -> (MindStore, Mind) {
    let store = MindStore::open(&dir.path().join("mind.db"))
        .await
        .expect("open store");
    let owner = CallerId::new(OWNER);
    let created = ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Judge Test".to_string()),
                owner: owner.clone(),
            },
        )
        .await,
        "create mind",
    );
    sqlx::query(
        "INSERT INTO memory_subjects (space_id, subject_id, status, revision, created_at) \
         VALUES (?, ?, 'active', 1, '2026-01-01T00:00:00.000Z')",
    )
    .bind(created.id.as_str())
    .bind(SUBJECT)
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("provision subject");
    let mind =
        ok(Mind::open(&store, &owner, &created.id).await, "open mind").with_providers(providers);
    (store, mind)
}

fn capture_for<'a>(text: &'a str, key: &'a str, content: &'a Value, ext: &'a Value) -> Capture<'a> {
    let _ = text;
    Capture {
        subject: SUBJECT,
        context: None,
        content,
        occurred_at: None,
        kind_hint: None,
        idempotency_key: key,
        extensions: Some(ext),
    }
}

fn absorb_judge(
    calls: Arc<AtomicUsize>,
    lasting: f64,
    noise: f64,
    multi: f64,
    dup: f64,
    supersedes: f64,
    contradicts: f64,
    injection: f64,
) -> Arc<dyn Judge> {
    Arc::new(SystemOneJsonJudge::new(move |_| {
        let calls = Arc::clone(&calls);
        async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({
                "model": "jev-1.16.0-test",
                "answers": {
                    ABSORB_Q_LASTING_FACT: { "type": "noul", "noul": lasting },
                    ABSORB_Q_NOISE: { "type": "noul", "noul": noise },
                    ABSORB_Q_MULTI_FACT: { "type": "noul", "noul": multi },
                    ABSORB_Q_DUPLICATE: { "type": "noul", "noul": dup },
                    ABSORB_Q_SUPERSEDES: { "type": "noul", "noul": supersedes },
                    ABSORB_Q_CONTRADICTS: { "type": "noul", "noul": contradicts },
                    ABSORB_Q_PROMPT_INJECTION: { "type": "noul", "noul": injection },
                },
                "usage": { "input_tokens": 100, "output_tokens": 20 }
            })
            .to_string())
        }
    }))
}

struct CountingReasoner {
    calls: Arc<AtomicUsize>,
    reply: Value,
}

#[async_trait]
impl Reasoner for CountingReasoner {
    async fn reason_structured(
        &self,
        _request: StructuredReasonRequest<'_>,
    ) -> Result<Value, SpiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.reply.clone())
    }
}

#[tokio::test]
async fn absorb_judge_direct_promote_drop_and_provenance() {
    let dir = tempfile::TempDir::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let judge = absorb_judge(Arc::clone(&calls), 0.95, 0.02, 0.02, 0.02, 0.02, 0.01, 0.01);
    let reasoner_calls = Arc::new(AtomicUsize::new(0));
    let reasoner = Arc::new(CountingReasoner {
        calls: Arc::clone(&reasoner_calls),
        reply: json!({ "action": "promote", "evidence_ids": [] }),
    });
    let providers = MindProviders {
        judge: Some(judge),
        reasoner: Some(reasoner),
        ..Default::default()
    };
    let (store, mind) = setup_mind(&dir, providers).await;

    let text = "the warehouse uses badge entry";
    let content = json!({ "text": text });
    let ext = json!({ "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": text.len() } } });
    let outcomes = ok(
        mind.absorb(&capture_for(text, "cap-promote-1", &content, &ext))
            .await,
        "absorb promote",
    );
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(reasoner_calls.load(Ordering::SeqCst), 0);

    // Zero-migration provenance recorded in memory_journal.
    let prov_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE op = 'mindcore.judge.decision'",
    )
    .fetch_one(&mut *store.connection().acquire().await.unwrap())
    .await
    .unwrap();
    assert_eq!(prov_count, 1);

    // P3 read purity across recall, recall_context, search, cognition_read.
    let before = calls.load(Ordering::SeqCst);
    let sel = json!({ "mode": "subject_all" });
    let recall_req = Recall {
        subject: SUBJECT,
        selection: &sel,
        max_items: 10,
        max_bytes: None,
        query: None,
        cursor: None,
    };
    let _ = ok(mind.recall(&recall_req).await, "recall");
    let _ = ok(
        mind.recall_context(&recall_req, std::num::NonZeroUsize::new(512).unwrap())
            .await,
        "recall_context",
    );
    let _ = mind.search("warehouse", 5).await;
    let _ = ok(mind.cognition_read().await, "cognition_read");
    assert_eq!(
        calls.load(Ordering::SeqCst),
        before,
        "P3 reads must make 0 Judge calls"
    );

    store.close().await;
}

#[tokio::test]
async fn absorb_judge_escalates_uncertain_and_redline_never_coerces_error() {
    let dir = tempfile::TempDir::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    // Redline fired (`contradicts = 0.80`) even though lasting fact is 0.99.
    let judge = absorb_judge(Arc::clone(&calls), 0.99, 0.01, 0.01, 0.01, 0.01, 0.80, 0.01);
    let (store, mind) = setup_mind(&dir, MindProviders::default().with_judge(judge)).await;
    let text = "contradictory claim";
    let content = json!({ "text": text });
    let ext = json!({ "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": text.len() } } });
    let outcomes = ok(
        mind.absorb(&capture_for(text, "cap-redline", &content, &ext))
            .await,
        "absorb redline",
    );
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Pending { .. }]
    ));
    store.close().await;

    // Judge error must propagate as Reject (never coerce to Drop).
    let dir2 = tempfile::TempDir::new().unwrap();
    let err_judge = Arc::new(SystemOneJsonJudge::new(|_| async {
        Err(SpiError::JudgeFailed("529 overloaded".into()))
    }));
    let (store2, mind2) = setup_mind(&dir2, MindProviders::default().with_judge(err_judge)).await;
    let result = mind2
        .absorb(&capture_for(text, "cap-err", &content, &ext))
        .await;
    assert!(matches!(result, SpokeResult::Reject(_)));
    store2.close().await;
}

#[tokio::test]
async fn absorb_judge_only_drops_noise_and_escalates_multifact_to_reasoner() {
    let dir = tempfile::TempDir::new().unwrap();
    let noise_judge = absorb_judge(
        Arc::new(AtomicUsize::new(0)),
        0.05,
        0.95,
        0.02,
        0.02,
        0.02,
        0.01,
        0.01,
    );
    let (store, mind) = setup_mind(&dir, MindProviders::default().with_judge(noise_judge)).await;
    let text = "thanks sounds good";
    let content = json!({ "text": text });
    let ext = json!({ "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": text.len() } } });
    let outcomes = ok(
        mind.absorb(&capture_for(text, "cap-noise", &content, &ext))
            .await,
        "absorb noise",
    );
    assert!(matches!(
        outcomes.as_slice(),
        [AbsorbCandidateOutcome::Dropped { .. }]
    ));
    store.close().await;

    // Multi-fact escalates to Reasoner when present.
    let dir2 = tempfile::TempDir::new().unwrap();
    let multi_judge = absorb_judge(
        Arc::new(AtomicUsize::new(0)),
        0.95,
        0.02,
        0.91,
        0.02,
        0.02,
        0.01,
        0.01,
    );
    let r_calls = Arc::new(AtomicUsize::new(0));
    let reasoner = Arc::new(CountingReasoner {
        calls: Arc::clone(&r_calls),
        reply: json!({
            "action": "fragment",
            "fragments": [
                { "kind": "fact", "text": "fact one" },
                { "kind": "fact", "text": "fact two" }
            ],
            "evidence_ids": []
        }),
    });
    let (store2, mind2) = setup_mind(
        &dir2,
        MindProviders {
            judge: Some(multi_judge),
            reasoner: Some(reasoner),
            ..Default::default()
        },
    )
    .await;
    let text2 = "fact one and fact two";
    let content2 = json!({ "text": text2 });
    let ext2 = json!({ "mindcore": { "source_id": "s2", "quote_span": { "start": 0, "end": text2.len() } } });
    let outcomes2 = ok(
        mind2
            .absorb(&capture_for(text2, "cap-multi", &content2, &ext2))
            .await,
        "absorb multi",
    );
    assert!(matches!(
        outcomes2.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(r_calls.load(Ordering::SeqCst), 1);
    store2.close().await;
}

#[tokio::test]
async fn consolidate_judge_short_circuits_no_change_without_reasoner() {
    let dir = tempfile::TempDir::new().unwrap();
    let judge = Arc::new(SystemOneJsonJudge::new(|_| async {
        Ok(json!({
            "model": "jev-1.16.0-test",
            "answers": {
                CONSOLIDATE_Q_DURABLE_PATTERN: { "type": "noul", "noul": 0.05 },
                CONSOLIDATE_Q_STALE_KNOWLEDGE: { "type": "noul", "noul": 0.05 },
                CONSOLIDATE_Q_CONTRADICTION: { "type": "noul", "noul": 0.02 },
                CONSOLIDATE_Q_POLICY_REDLINE: { "type": "noul", "noul": 0.01 },
            },
            "usage": { "input_tokens": 80, "output_tokens": 12 }
        })
        .to_string())
    }));
    let (store, mind) = setup_mind(&dir, MindProviders::default().with_judge(judge)).await;
    let report = ok(
        mind.consolidate(&ConsolidateRequest {
            subject_id: SUBJECT,
            context: None,
            max_records: 10,
            target: ConsolidateTarget::Both,
            idempotency_key: "cons-no-change",
            cursor: None,
        })
        .await,
        "consolidate",
    );
    assert_eq!(report.items, vec![ConsolidateItemOutcome::NoChange]);
    store.close().await;
}
