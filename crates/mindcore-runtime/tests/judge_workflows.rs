//! Behavioral tests for Track 1B `Judge` capability wiring, hybrid workflow
//! routing, error non-coercion, zero-migration provenance, and P3 read purity.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use async_trait::async_trait;
use mindcore_base::boundary::CallerId;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    AbsorbCandidateOutcome, Capture, CognitiveTaskKind, ConsolidateItemOutcome, ConsolidateRequest,
    ConsolidateTarget, DomainLens, HumanReviewPolicy, Judge, LensOutput, Mind, MindProviders,
    ProposalDraft, Reasoner, Recall, SpiError, StructuredReasonRequest, SystemOneJsonJudge,
    ABSORB_L2_CROSS_SCOPE_REDLINE, ABSORB_L2_SECRET_REDLINE, ABSORB_Q_CONTRADICTS,
    ABSORB_Q_DUPLICATE, ABSORB_Q_LASTING_FACT, ABSORB_Q_MULTI_FACT, ABSORB_Q_NOISE,
    ABSORB_Q_PROMPT_INJECTION, ABSORB_Q_SUPERSEDES, CONSOLIDATE_L2_SPEC_ECHO_REDLINE,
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

struct AbsorbScores {
    lasting: f64,
    noise: f64,
    multi: f64,
    dup: f64,
    supersedes: f64,
    contradicts: f64,
    injection: f64,
}

fn absorb_judge(calls: Arc<AtomicUsize>, scores: AbsorbScores) -> Arc<dyn Judge> {
    Arc::new(SystemOneJsonJudge::new(move |_| {
        let calls = Arc::clone(&calls);
        let AbsorbScores {
            lasting,
            noise,
            multi,
            dup,
            supersedes,
            contradicts,
            injection,
        } = scores;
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
                    ABSORB_L2_SECRET_REDLINE: { "type": "noul", "noul": 0.01 },
                    ABSORB_L2_CROSS_SCOPE_REDLINE: { "type": "noul", "noul": 0.01 },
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
    let judge = absorb_judge(
        Arc::clone(&calls),
        AbsorbScores {
            lasting: 0.95,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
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

    // Zero-migration provenance recorded in memory_journal with OD-005 fields.
    let (receipt_id, prov_row): (String, String) = sqlx::query_as(
        "SELECT receipt_id, result_json FROM memory_journal WHERE op = 'mindcore.judge.decision'",
    )
    .fetch_one(&mut *store.connection().acquire().await.unwrap())
    .await
    .unwrap();
    let prov: Value = serde_json::from_str(&prov_row).unwrap();
    assert_eq!(prov["model"], "jev-1.16.0-test");
    assert!(prov["contract_digest"]
        .as_str()
        .is_some_and(|d| !d.is_empty()));
    assert_eq!(prov["usage"]["input_tokens"], 100);
    assert_eq!(prov["usage"]["output_tokens"], 20);
    assert_eq!(prov["escalated"], false);
    assert_eq!(prov["route"], "judge_direct_promote");

    // Zero-migration provenance mirrored into `extensions_json` on candidate and promoted record.
    let cand_ext_raw: String =
        sqlx::query_scalar("SELECT extensions_json FROM memory_candidates WHERE candidate_id = ?1")
            .bind(match outcomes.as_slice() {
                [AbsorbCandidateOutcome::Settled { candidate_id, .. }] => candidate_id.as_str(),
                other => panic!("expected settled outcome, got {other:?}"),
            })
            .fetch_one(&mut *store.connection().acquire().await.unwrap())
            .await
            .unwrap();
    let cand_ext: Value = serde_json::from_str(&cand_ext_raw).unwrap();
    assert_eq!(cand_ext["mindcore"]["judge"]["model"], "jev-1.16.0-test");
    assert_eq!(
        cand_ext["mindcore"]["judge"]["contract_digest"],
        prov["contract_digest"]
    );
    assert_eq!(cand_ext["mindcore"]["judge"]["escalated"], false);
    assert_eq!(cand_ext["mindcore"]["judge"]["receipt"], receipt_id);

    let rec_ext_raw: String =
        sqlx::query_scalar("SELECT extensions_json FROM memory_records WHERE record_id = ?1")
            .bind(match outcomes.as_slice() {
                [AbsorbCandidateOutcome::Settled { record_ids, .. }] => record_ids[0].as_str(),
                other => panic!("expected settled outcome, got {other:?}"),
            })
            .fetch_one(&mut *store.connection().acquire().await.unwrap())
            .await
            .unwrap();
    let rec_ext: Value = serde_json::from_str(&rec_ext_raw).unwrap();
    assert_eq!(rec_ext["mindcore"]["judge"]["model"], "jev-1.16.0-test");
    assert_eq!(rec_ext["mindcore"]["judge"]["receipt"], receipt_id);

    // P3 read purity across recall, recall_context, search, assemble_mind_frame, cognition_read.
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
    let judge = absorb_judge(
        Arc::clone(&calls),
        AbsorbScores {
            lasting: 0.99,
            noise: 0.01,
            multi: 0.01,
            dup: 0.01,
            supersedes: 0.01,
            contradicts: 0.80,
            injection: 0.01,
        },
    );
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
        AbsorbScores {
            lasting: 0.05,
            noise: 0.95,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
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
        AbsorbScores {
            lasting: 0.95,
            noise: 0.02,
            multi: 0.91,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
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
                CONSOLIDATE_L2_SPEC_ECHO_REDLINE: { "type": "noul", "noul": 0.02 },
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
    let prov_row: String = sqlx::query_scalar(
        "SELECT result_json FROM memory_journal WHERE op = 'mindcore.judge.decision'",
    )
    .fetch_one(&mut *store.connection().acquire().await.unwrap())
    .await
    .unwrap();
    let prov: Value = serde_json::from_str(&prov_row).unwrap();
    assert_eq!(prov["model"], "jev-1.16.0-test");
    assert!(prov["contract_digest"]
        .as_str()
        .is_some_and(|d| !d.is_empty()));
    assert_eq!(prov["route"], "judge_consolidate_no_change");
    assert_eq!(prov["escalated"], false);
    store.close().await;
}

struct RejectAllLens;

impl DomainLens for RejectAllLens {
    fn describe(&self, _task_kind: CognitiveTaskKind) -> LensOutput<'_> {
        LensOutput {
            persona_and_stance: "strict",
            salience_criteria: "durable facts",
            evidence_bar: "direct",
            redlines: &[],
        }
    }

    fn validate_proposal(
        &self,
        _draft: &ProposalDraft<'_>,
        _admitted: &[&str],
    ) -> Result<(), String> {
        Err("domain lens rejected judge proposal".to_string())
    }
}

#[tokio::test]
async fn p2_settlement_chain_enforces_human_review_policy_and_domain_lens_for_judge() {
    let text = "the warehouse uses badge entry";
    let content = json!({ "text": text });
    let ext = json!({ "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": text.len() } } });

    // BoundedAutoPolicy must auto-settle a Judge-direct promote (contrasting with HumanReviewPolicy).
    let dir_auto = tempfile::TempDir::new().unwrap();
    let judge_auto = absorb_judge(
        Arc::new(AtomicUsize::new(0)),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let (store_auto, mind_auto) = setup_mind(
        &dir_auto,
        MindProviders {
            judge: Some(judge_auto),
            policy_hook: Some(Arc::new(mindcore_runtime::BoundedAutoPolicy)),
            ..Default::default()
        },
    )
    .await;
    let auto_outcomes = ok(
        mind_auto
            .absorb(&capture_for(text, "cap-bounded-auto", &content, &ext))
            .await,
        "absorb under BoundedAutoPolicy",
    );
    assert!(matches!(
        auto_outcomes.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    store_auto.close().await;

    // HumanReviewPolicy must hold a Judge-direct promote as Pending.
    let dir = tempfile::TempDir::new().unwrap();
    let judge = absorb_judge(
        Arc::new(AtomicUsize::new(0)),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let (store, mind) = setup_mind(
        &dir,
        MindProviders {
            judge: Some(judge),
            policy_hook: Some(Arc::new(HumanReviewPolicy)),
            ..Default::default()
        },
    )
    .await;
    let outcomes = ok(
        mind.absorb(&capture_for(text, "cap-hrp", &content, &ext))
            .await,
        "absorb under HumanReviewPolicy",
    );
    let hrp_candidate_id = match outcomes.as_slice() {
        [AbsorbCandidateOutcome::Pending { candidate_id }] => candidate_id.clone(),
        other => panic!("expected Pending under HumanReviewPolicy, got {other:?}"),
    };
    let hrp_prov_raw: String = sqlx::query_scalar(
        "SELECT result_json FROM memory_journal WHERE op = 'mindcore.judge.decision'",
    )
    .fetch_one(&mut *store.connection().acquire().await.unwrap())
    .await
    .unwrap();
    let hrp_prov: Value = serde_json::from_str(&hrp_prov_raw).unwrap();
    assert_eq!(hrp_prov["route"], "judge_policy_human_review");
    assert_eq!(hrp_prov["escalated"], true);
    let hrp_ext_raw: String =
        sqlx::query_scalar("SELECT extensions_json FROM memory_candidates WHERE candidate_id = ?1")
            .bind(&hrp_candidate_id)
            .fetch_one(&mut *store.connection().acquire().await.unwrap())
            .await
            .unwrap();
    let hrp_ext: Value = serde_json::from_str(&hrp_ext_raw).unwrap();
    assert!(
        hrp_ext
            .get("mindcore")
            .and_then(|m| m.get("judge"))
            .is_none(),
        "human-held candidate must not carry mirrored judge settlement provenance"
    );
    store.close().await;

    // DomainLens::validate_proposal must reject a disallowed Judge proposal.
    let dir2 = tempfile::TempDir::new().unwrap();
    let judge2 = absorb_judge(
        Arc::new(AtomicUsize::new(0)),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let (store2, mind2) = setup_mind(
        &dir2,
        MindProviders {
            judge: Some(judge2),
            lens: Some(Arc::new(RejectAllLens)),
            ..Default::default()
        },
    )
    .await;
    let rejected = mind2
        .absorb(&capture_for(text, "cap-lens-reject", &content, &ext))
        .await;
    assert!(matches!(rejected, SpokeResult::Reject(_)));
    let lens_prov_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE op = 'mindcore.judge.decision'",
    )
    .fetch_one(&mut *store2.connection().acquire().await.unwrap())
    .await
    .unwrap();
    assert_eq!(
        lens_prov_count, 0,
        "lens-rejected proposal must not persist judge_direct_promote provenance"
    );
    let lens_mirrored_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_candidates WHERE json_extract(extensions_json, '$.mindcore.judge') IS NOT NULL",
    )
    .fetch_one(&mut *store2.connection().acquire().await.unwrap())
    .await
    .unwrap();
    assert_eq!(lens_mirrored_count, 0);
    store2.close().await;
}

#[tokio::test]
async fn judge_direct_promote_refuses_write_lint_violation_and_enforces_cas() {
    let dir = tempfile::TempDir::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let judge = absorb_judge(
        Arc::clone(&calls),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let (store, mind) = setup_mind(&dir, MindProviders::default().with_judge(judge)).await;

    // A WriteLint-failing candidate (embedded secret token) is rejected before any Judge call or write.
    let bad_text = "api key is sk-1234567890abcdefghijklmnop";
    let bad_content = json!({ "text": bad_text });
    let bad_ext = json!({
        "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": bad_text.len() } }
    });
    let refused = mind
        .absorb(&capture_for(
            bad_text,
            "cap-wl-fail",
            &bad_content,
            &bad_ext,
        ))
        .await;
    assert!(
        matches!(refused, SpokeResult::Reject(_)),
        "WriteLint violation must refuse before settlement"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let rec_count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_records")
        .fetch_one(&mut *store.connection().acquire().await.unwrap())
        .await
        .unwrap();
    assert_eq!(rec_count, 0);

    // Valid candidate settles through CAS review with exactly one record and receipt provenance.
    let ok_text = "the east gate opens at dawn";
    let ok_content = json!({ "text": ok_text });
    let ok_ext = json!({
        "mindcore": { "source_id": "s2", "quote_span": { "start": 0, "end": ok_text.len() } }
    });
    let settled = ok(
        mind.absorb(&capture_for(ok_text, "cap-wl-ok", &ok_content, &ok_ext))
            .await,
        "absorb valid after WriteLint refusal",
    );
    assert!(matches!(
        settled.as_slice(),
        [AbsorbCandidateOutcome::Settled { .. }]
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    store.close().await;
}

#[tokio::test]
async fn p1_acl_first_refuses_revoked_caller_with_zero_judge_calls() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = MindStore::open(&dir.path().join("mind.db"))
        .await
        .expect("open store");
    let owner = CallerId::new(OWNER);
    let created = ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("ACL Test".to_string()),
                owner: owner.clone(),
            },
        )
        .await,
        "create mind",
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let judge = absorb_judge(
        Arc::clone(&calls),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let unauthorized = CallerId::new("caller_ungranted");
    let mind = match Mind::open(&store, &unauthorized, &created.id).await {
        SpokeResult::Ok(handle) => {
            handle.with_providers(MindProviders::default().with_judge(judge))
        }
        SpokeResult::Reject(_) => {
            assert_eq!(calls.load(Ordering::SeqCst), 0);
            store.close().await;
            return;
        }
    };
    let text = "unauthorized attempt";
    let content = json!({ "text": text });
    let ext = json!({ "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": text.len() } } });
    let result = mind
        .absorb(&capture_for(text, "cap-unauth", &content, &ext))
        .await;
    assert!(matches!(result, SpokeResult::Reject(_)));
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "ACL refusal must occur before any Judge call"
    );
    store.close().await;
}

#[tokio::test]
async fn p3_assemble_mind_frame_makes_zero_judge_calls() {
    let dir = tempfile::TempDir::new().unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let judge = absorb_judge(
        Arc::clone(&calls),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let store = MindStore::open(&dir.path().join("mind.db"))
        .await
        .expect("open store");
    let owner = CallerId::new(OWNER);
    let created = ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("Frame Test".to_string()),
                owner: owner.clone(),
            },
        )
        .await,
        "create mind",
    );
    let mind = ok(Mind::open(&store, &owner, &created.id).await, "open mind")
        .with_providers(MindProviders::default().with_judge(judge));
    // `assemble_mind_frame` accepts only `FrameDeps` (no `Judge` seam exists on the read plane).
    let admission = mindcore_spi::frame::FrameAdmission::default();
    let documents = mindcore_spi::knowledge::MemoryDocumentStore::default();
    let deps = mindcore_spi::FrameDeps {
        retrieval: &NoopFramePort,
        rule_reader: &NoopFramePort,
        admission: &admission,
        freshness: &NoopFramePort,
        documents: &documents,
    };
    let memory: spoke_schemas::MemoryRecallRequest = serde_json::from_value(json!({
        "space_id": created.id.as_str(),
        "subject_id": SUBJECT,
        "selection": { "mode": "subject_all" },
        "budget": { "max_items": 10 }
    }))
    .unwrap();
    let req = mindcore_spi::FrameRequest {
        mind_id: created.id.as_str(),
        memory,
        counterparty_id: OWNER,
        scene_ctx: "default",
        collection: "default",
        retrieval: mindcore_spi::RetrievalInput {
            text: "warehouse".to_string(),
            query: None,
            k: 0,
            per_document_cap: 0,
            visible: mindcore_spi::VisibleSet::default(),
        },
        budget: 1024,
        min_reserve: 0,
        tokenizer: |s| s.len().div_ceil(4),
        host_ext: std::collections::BTreeMap::new(),
        watermark: None,
    };
    let _ = mind
        .assemble_mind_frame(&req, &deps, chrono::Utc::now(), None)
        .await;
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "assemble_mind_frame must make 0 Judge calls"
    );
    store.close().await;
}

#[tokio::test]
async fn review_and_recall_without_records_write_cannot_mutate_candidate_extensions() {
    let dir = tempfile::TempDir::new().unwrap();
    let store = MindStore::open(&dir.path().join("mind.db"))
        .await
        .expect("open store");
    let owner = CallerId::new(OWNER);
    let created = ok(
        minds::create(
            &store,
            &CreateMind {
                mind_id: None,
                display_name: Some("review-only-judge".to_string()),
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
    let owner_mind = ok(
        Mind::open(&store, &owner, &created.id).await,
        "open owner mind",
    );
    let text = "the backup generator runs on Tuesdays";
    let content = json!({ "text": text });
    let ext = json!({
        "mindcore": { "source_id": "s1", "quote_span": { "start": 0, "end": text.len() } }
    });
    let _ = ok(
        owner_mind
            .capture(&capture_for(text, "cap-review-only", &content, &ext))
            .await,
        "owner capture",
    );
    let candidate_id: String = sqlx::query_scalar("SELECT candidate_id FROM memory_candidates")
        .fetch_one(&mut *store.connection().acquire().await.unwrap())
        .await
        .unwrap();

    let reader_id = "caller_review_recall_only";
    {
        let mut conn = store.connection().acquire().await.unwrap();
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('g_rr', ?1, NULL, ?2, '[\"review\",\"recall\"]', '[]', 1, NULL, NULL, 1, '2026-01-01T00:00:00Z')",
        )
        .bind(created.id.as_str())
        .bind(reader_id)
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    let judge = absorb_judge(
        Arc::new(AtomicUsize::new(0)),
        AbsorbScores {
            lasting: 0.96,
            noise: 0.02,
            multi: 0.02,
            dup: 0.02,
            supersedes: 0.02,
            contradicts: 0.01,
            injection: 0.01,
        },
    );
    let limited_mind = ok(
        Mind::open(&store, &CallerId::new(reader_id), &created.id).await,
        "open limited mind",
    )
    .with_providers(MindProviders::default().with_judge(judge));
    let refused = limited_mind
        .absorb_pending(&mindcore_runtime::AbsorbPendingRequest {
            subject_id: SUBJECT,
            context: None,
            max_candidates: 10,
            idempotency_key: "abs-review-only",
            cursor: None,
            skip_escalated: false,
        })
        .await;
    match refused {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                spoke_operations::SpokeRejectCode::NotFound,
                "missing write grant must return canonical concealed NotFound, got {reject:?}"
            );
        }
        SpokeResult::Ok(other) => {
            panic!("review+recall caller without records_write must be refused, got {other:?}")
        }
    }
    let cand_ext_raw: String =
        sqlx::query_scalar("SELECT extensions_json FROM memory_candidates WHERE candidate_id = ?1")
            .bind(&candidate_id)
            .fetch_one(&mut *store.connection().acquire().await.unwrap())
            .await
            .unwrap();
    let cand_ext: Value = serde_json::from_str(&cand_ext_raw).unwrap();
    assert!(
        cand_ext
            .get("mindcore")
            .and_then(|m| m.get("judge"))
            .is_none(),
        "candidate extensions_json must stay untouched without records_write"
    );
    let prov_count: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM memory_journal WHERE op = 'mindcore.judge.decision'",
    )
    .fetch_one(&mut *store.connection().acquire().await.unwrap())
    .await
    .unwrap();
    assert_eq!(prov_count, 0);
    store.close().await;
}

struct NoopFramePort;

#[async_trait]
impl mindcore_spi::RetrievalChannel for NoopFramePort {
    async fn search(
        &self,
        _collection: &str,
        _input: &mindcore_spi::RetrievalInput,
    ) -> SpokeResult<mindcore_spi::RetrievalResponse> {
        SpokeResult::Ok(mindcore_spi::RetrievalResponse {
            candidates: Vec::new(),
            readiness: mindcore_spi::RetrievalReadiness {
                lexical: mindcore_spi::ChannelReadiness::Served,
                vector: mindcore_spi::ChannelReadiness::Unavailable,
                truncated: 0,
            },
        })
    }
}

#[async_trait]
impl mindcore_spi::frame::RuleReader for NoopFramePort {
    async fn read_rules(
        &self,
        _store: &dyn mindcore_spi::DocumentStore,
        _collection: &str,
        _admission: &mindcore_spi::frame::FrameAdmission,
        _fence: &dyn mindcore_spi::RuleVersionFence,
    ) -> SpokeResult<mindcore_spi::frame::RuleSet> {
        SpokeResult::Ok(mindcore_spi::frame::RuleSet {
            rules: Vec::new(),
            procedures: Vec::new(),
            facts: Vec::new(),
            conflicts: Vec::new(),
            unanchored: Vec::new(),
        })
    }
}

#[async_trait]
impl mindcore_spi::RuleVersionFence for NoopFramePort {
    async fn head(
        &self,
        _collection: &str,
        _entry_id: &str,
    ) -> SpokeResult<Option<mindcore_spi::RuleHead>> {
        SpokeResult::Ok(None)
    }
}
