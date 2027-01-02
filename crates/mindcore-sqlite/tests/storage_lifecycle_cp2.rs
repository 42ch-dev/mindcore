//! Track 1A CP-2: bounded retention/compaction primitives (AC-3) — settled receipt
//! tombstones, applied journal pruning, expired candidate sweep and retention stats.

use serde_json::{json, Map, Number, Value};
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{ConnectOptions as _, Connection as _, SqliteConnection};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{SpaceId, SubjectId};
use mindcore_base::ir::{
    CandidateState, Classification, Consumption, MemoryCandidateIr, MemoryContent,
    MemoryJournalRow, MemoryRepository, MemorySpaceRow, Placement, Provenance, ReceiptFailure,
    ReceiptKey, ReceiptLease, ReceiptRead, ReceiptState, ReviewReceiptIr,
};
use mindcore_sqlite::{MindStore, RetentionStats, SqliteMemoryRepository};

const TIME: &str = "2026-11-20T09:20:01.123Z";
const OLD: &str = "2026-01-01T00:00:00.000Z";
const CUTOFF: &str = "2026-06-01T00:00:00.000Z";
const FRESH: &str = "2026-12-31T00:00:00.000Z";
const DIGEST: &str = "034a5c6d74a6c8fa3fa25d0e41dd2b10d1a110464c5e9e3f56e7c1a22cf48696";

async fn open(path: &std::path::Path) -> SqliteConnection {
    SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(false)
        .connect()
        .await
        .expect("open the test's connection")
}

async fn prepared(path: &std::path::Path) -> SqliteConnection {
    let store = MindStore::open(path).await.expect("open store");
    store.close().await;
    let mut connection = open(path).await;
    let repo = SqliteMemoryRepository;
    let mut tx = connection.begin().await.expect("begin space transaction");
    repo.insert_space(
        &mut tx,
        &MemorySpaceRow {
            space_id: SpaceId::new("spc_workshop"),
            display_name: Some("Workshop".into()),
            authority_host_id: "host-1".into(),
            authority_generation: 1,
            status: "active".into(),
            revision: Number::from(1),
            created_at: TIME.into(),
            pending_receipts: 0,
        },
    )
    .await
    .expect("seed space");
    tx.commit().await.expect("commit space transaction");
    sqlx::query(
        "INSERT INTO memory_subjects \
         (space_id, subject_id, status, revision, created_at) \
         VALUES ('spc_workshop', 'sub_mira', 'active', 1, ?)",
    )
    .bind(TIME)
    .execute(&mut connection)
    .await
    .expect("seed subject");
    connection
}

fn receipt(receipt_id: &str, idempotency_key: &str, state: ReceiptState) -> ReviewReceiptIr {
    ReviewReceiptIr {
        receipt_id: receipt_id.into(),
        space_id: "spc_workshop".into(),
        requester: "prn_mira".into(),
        operation: "memory.candidates.review".into(),
        idempotency_key: Some(idempotency_key.into()),
        payload_digest: DIGEST.into(),
        created_at: TIME.into(),
        state,
        extensions: Map::new(),
    }
}

fn journal(
    receipt_id: &str,
    operation: &str,
    state: &str,
    result: Option<Value>,
    updated_at: &str,
) -> MemoryJournalRow {
    MemoryJournalRow {
        seq: 0,
        receipt_id: receipt_id.into(),
        space_id: SpaceId::new("spc_workshop"),
        subject_id: SubjectId::new("sub_mira"),
        requester: CallerId::new("prn_mira"),
        operation: operation.into(),
        idempotency_key: Some(receipt_id.into()),
        state: state.into(),
        targets: Vec::new(),
        result,
        created_at: updated_at.into(),
        updated_at: updated_at.into(),
    }
}

fn pending_state(expires_at: Option<&str>) -> CandidateState {
    CandidateState::Pending {
        kind: "local_note".into(),
        content: MemoryContent {
            text: "Harbor closes at dusk".into(),
            structured: Some(json!({"rank": 1})),
            cognition: None,
        },
        expires_at: expires_at.map(str::to_string),
    }
}

fn candidate(candidate_id: &str, state: CandidateState) -> MemoryCandidateIr {
    MemoryCandidateIr {
        candidate_id: candidate_id.into(),
        space_id: "spc_workshop".into(),
        subject_id: "sub_mira".into(),
        capture_scope: Placement::Context("ctx_a".into()),
        classification: Classification {
            disposition: "promote".into(),
            rationale_codes: vec!["r1".into()],
            confidence: None,
        },
        provenance: Provenance {
            source_context_ids: vec!["ctx_a".into()],
            anchors: vec![],
            captured_by: "prn_writer".into(),
            captured_at: TIME.into(),
        },
        state,
        occurred_at: Some(TIME.into()),
        created_at: TIME.into(),
        revision: Number::from(1),
        extensions: Map::new(),
    }
}

async fn receipt_columns(
    connection: &mut SqliteConnection,
    receipt_id: &str,
) -> (
    Option<String>,
    Option<String>,
    String,
    String,
    Option<String>,
) {
    sqlx::query_as::<
        _,
        (
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
        ),
    >(
        "SELECT result_json, error_json, status, payload_digest, completed_at \
         FROM memory_receipts WHERE receipt_id = ?",
    )
    .bind(receipt_id)
    .fetch_one(connection)
    .await
    .expect("read receipt columns")
}

/// Over-cutoff settled receipts become content-free tombstones that still read as
/// `ReceiptRead::Evicted`; pending and fresh receipts keep their payloads. Over-cutoff applied
/// journal rows are pruned while unsettled rows and escalation markers survive; expired
/// pending candidates are swept while fresh/consumed rows survive; stats match eight counters.
#[tokio::test]
async fn retention_primitives_compact_without_losing_unsettled_state() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("retention.db");
    let repo = SqliteMemoryRepository;
    let mut connection = prepared(&path).await;
    let space = SpaceId::new("spc_workshop");

    let mut tx = connection
        .begin()
        .await
        .expect("begin retention transaction");

    let lease = ReceiptLease {
        owner_id: "instance-1".into(),
        expires_at: FRESH.into(),
    };
    let mut failure_details = Map::new();
    failure_details.insert("retry_class".into(), json!("terminal"));
    let receipts = [
        (
            receipt("rcp_pending", "attempt-pending", ReceiptState::Pending),
            Some(&lease),
        ),
        (
            receipt(
                "rcp_old_committed",
                "attempt-old-committed",
                ReceiptState::Committed {
                    completed_at: OLD.into(),
                    result: json!({"record_ids": ["rec_1"]}),
                },
            ),
            None,
        ),
        (
            receipt(
                "rcp_old_failed",
                "attempt-old-failed",
                ReceiptState::Failed {
                    completed_at: OLD.into(),
                    error: ReceiptFailure {
                        code: "provider_error".into(),
                        message: "upstream refused".into(),
                        details: failure_details,
                        extensions: Map::new(),
                    },
                },
            ),
            None,
        ),
        (
            receipt(
                "rcp_fresh_committed",
                "attempt-fresh-committed",
                ReceiptState::Committed {
                    completed_at: FRESH.into(),
                    result: json!({"record_ids": ["rec_2"]}),
                },
            ),
            None,
        ),
    ];
    for (row, lease) in &receipts {
        repo.insert_receipt(&mut tx, row, *lease)
            .await
            .expect("seed receipt");
    }

    let journal_rows = [
        journal("jrn_old_applied", "memory.capture", "applied", None, OLD),
        journal(
            "jrn_fresh_applied",
            "memory.capture",
            "applied",
            None,
            FRESH,
        ),
        journal("jrn_pending", "memory.capture", "pending", None, OLD),
        journal(
            "jrn_quarantined",
            "memory.capture",
            "quarantined",
            None,
            OLD,
        ),
        journal("jrn_deferred", "memory.capture", "deferred", None, OLD),
        journal(
            "jrn_escalation",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({"candidate_id": "cand_1", "rationale": "why"})),
            OLD,
        ),
    ];
    for row in &journal_rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed journal intent");
    }

    let candidates = [
        candidate("cand_expired", pending_state(Some(OLD))),
        candidate("cand_fresh", pending_state(Some(FRESH))),
        candidate("cand_open", pending_state(None)),
        candidate(
            "cand_consumed",
            CandidateState::Consumed {
                proposed_kind: Some("local_note".into()),
                consumed_by: Consumption {
                    operation: "memory.candidates.review".into(),
                    receipt_id: "rcp_fresh_committed".into(),
                    outcome: "promoted".into(),
                    record_ids: vec!["rec_2".into()],
                },
                content_digest: DIGEST.into(),
            },
        ),
    ];
    for row in &candidates {
        repo.insert_candidate(&mut tx, row)
            .await
            .expect("seed candidate");
    }

    let before = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats before compaction");
    assert_eq!(
        before,
        RetentionStats {
            pending_receipts: 1,
            settled_receipts: 3,
            settled_receipts_with_payload: 3,
            applied_journal_rows: 3,
            unsettled_journal_rows: 3,
            escalation_markers: 1,
            pending_candidates: 3,
            consumed_candidates: 1,
        },
        "applied_journal_rows counts every applied row, including the escalation marker"
    );

    let compacted = repo
        .compact_settled_receipts(&mut tx, &space, CUTOFF)
        .await
        .expect("compact settled receipts");
    assert_eq!(compacted, 2, "both over-cutoff settled receipts compact");
    let pruned = repo
        .prune_applied_journal(&mut tx, &space, CUTOFF)
        .await
        .expect("prune applied journal");
    assert_eq!(
        pruned, 1,
        "only the over-cutoff ordinary applied row prunes"
    );
    let swept = repo
        .sweep_expired_candidates(&mut tx, &space, CUTOFF)
        .await
        .expect("sweep expired candidates");
    assert_eq!(swept, 1, "only the expired pending candidate is swept");

    let after = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats after compaction");
    assert_eq!(
        after,
        RetentionStats {
            pending_receipts: 1,
            settled_receipts: 3,
            settled_receipts_with_payload: 1,
            applied_journal_rows: 2,
            unsettled_journal_rows: 3,
            escalation_markers: 1,
            pending_candidates: 2,
            consumed_candidates: 1,
        }
    );

    for (receipt_id, expected_status) in [
        ("rcp_old_committed", "committed"),
        ("rcp_old_failed", "failed"),
    ] {
        let (result_json, error_json, status, digest, completed_at) =
            receipt_columns(&mut tx, receipt_id).await;
        assert!(
            result_json.is_none(),
            "{receipt_id} result payload is evicted"
        );
        assert!(
            error_json.is_none(),
            "{receipt_id} error payload is evicted"
        );
        assert_eq!(status, expected_status);
        assert_eq!(digest, DIGEST);
        assert_eq!(completed_at.as_deref(), Some(OLD));
    }

    let (result_json, error_json, status, digest, completed_at) =
        receipt_columns(&mut tx, "rcp_fresh_committed").await;
    assert!(
        result_json.is_some(),
        "a fresh settled receipt keeps its result payload"
    );
    assert!(error_json.is_none());
    assert_eq!(status, "committed");
    assert_eq!(digest, DIGEST);
    assert_eq!(completed_at.as_deref(), Some(FRESH));

    let (result_json, error_json, status, digest, completed_at) =
        receipt_columns(&mut tx, "rcp_pending").await;
    assert!(result_json.is_none());
    assert!(error_json.is_none());
    assert_eq!(status, "pending");
    assert_eq!(digest, DIGEST);
    assert_eq!(completed_at, None);

    match repo
        .receipt(&mut tx, &space, "rcp_old_committed")
        .await
        .expect("read compacted committed receipt")
    {
        Some(ReceiptRead::Evicted {
            requester,
            operation,
            status,
            payload_digest,
        }) => {
            assert_eq!(requester, "prn_mira");
            assert_eq!(operation, "memory.candidates.review");
            assert_eq!(status, "committed");
            assert_eq!(payload_digest, DIGEST);
        }
        other => panic!("expected an evicted committed receipt, got {other:?}"),
    }
    match repo
        .receipt(&mut tx, &space, "rcp_old_failed")
        .await
        .expect("read compacted failed receipt")
    {
        Some(ReceiptRead::Evicted {
            status,
            payload_digest,
            ..
        }) => {
            assert_eq!(status, "failed");
            assert_eq!(payload_digest, DIGEST);
        }
        other => panic!("expected an evicted failed receipt, got {other:?}"),
    }
    let key = ReceiptKey {
        space: SpaceId::new("spc_workshop"),
        requester: CallerId::new("prn_mira"),
        operation: "memory.candidates.review".into(),
        idempotency_key: "attempt-old-committed".into(),
    };
    match repo
        .review_receipt(&mut tx, &key)
        .await
        .expect("read compacted dedup hit")
    {
        Some(ReceiptRead::Evicted {
            status,
            payload_digest,
            ..
        }) => {
            assert_eq!(status, "committed");
            assert_eq!(payload_digest, DIGEST);
        }
        other => panic!("expected an evicted dedup hit, got {other:?}"),
    }
    match repo
        .receipt(&mut tx, &space, "rcp_fresh_committed")
        .await
        .expect("read fresh receipt")
    {
        Some(ReceiptRead::Retained(receipt)) => {
            assert_eq!(receipt.receipt_id, "rcp_fresh_committed");
            match receipt.state {
                ReceiptState::Committed { result, .. } => {
                    assert_eq!(result, json!({"record_ids": ["rec_2"]}))
                }
                other => panic!("expected a committed receipt, got {other:?}"),
            }
        }
        other => panic!("expected a retained receipt, got {other:?}"),
    }
    match repo
        .receipt(&mut tx, &space, "rcp_pending")
        .await
        .expect("read pending receipt")
    {
        Some(ReceiptRead::Retained(receipt)) => {
            assert_eq!(receipt.state, ReceiptState::Pending)
        }
        other => panic!("expected a retained pending receipt, got {other:?}"),
    }

    let journal_ids: Vec<String> = sqlx::query_scalar(
        "SELECT receipt_id FROM memory_journal WHERE space_id = ? ORDER BY receipt_id ASC",
    )
    .bind("spc_workshop")
    .fetch_all(&mut *tx)
    .await
    .expect("list remaining journal rows");
    assert_eq!(
        journal_ids,
        vec![
            "jrn_deferred",
            "jrn_escalation",
            "jrn_fresh_applied",
            "jrn_pending",
            "jrn_quarantined",
        ],
        "the over-cutoff applied row is gone; fresh, unsettled and escalation rows remain"
    );
    let escalation_result: Option<String> = sqlx::query_scalar(
        "SELECT result_json FROM memory_journal \
         WHERE space_id = ? AND receipt_id = 'jrn_escalation'",
    )
    .bind("spc_workshop")
    .fetch_one(&mut *tx)
    .await
    .expect("read the escalation marker");
    let escalation_result: Value = serde_json::from_str(
        &escalation_result.expect("the escalation marker keeps its result payload"),
    )
    .expect("the escalation result is JSON");
    assert_eq!(
        escalation_result,
        json!({"candidate_id": "cand_1", "rationale": "why"})
    );

    let candidate_ids: Vec<String> = sqlx::query_scalar(
        "SELECT candidate_id FROM memory_candidates WHERE space_id = ? ORDER BY candidate_id ASC",
    )
    .bind("spc_workshop")
    .fetch_all(&mut *tx)
    .await
    .expect("list remaining candidates");
    assert_eq!(
        candidate_ids,
        vec!["cand_consumed", "cand_fresh", "cand_open"],
        "the expired pending candidate is gone; fresh pending and consumed rows remain"
    );

    tx.commit().await.expect("commit retention transaction");
    connection.close().await.expect("close the test connection");
}

#[tokio::test]
async fn prune_preserves_active_absorb_decision_escalations_and_stats_count_them() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("retention_absorb_decision.db");
    let repo = SqliteMemoryRepository;
    let mut connection = prepared(&path).await;
    let space = SpaceId::new("spc_workshop");

    let mut tx = connection
        .begin()
        .await
        .expect("begin absorb decision retention transaction");
    let rows = [
        journal(
            "jrn_absorb_active",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({
                "pending_candidate_ids": ["cand_active"],
                "escalations": [{
                    "candidate_id": "cand_active",
                    "candidate_revision": 1,
                    "rationale": "why",
                }],
            })),
            OLD,
        ),
        journal(
            "jrn_absorb_empty",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({ "pending_candidate_ids": [], "escalations": [] })),
            OLD,
        ),
        journal(
            "jrn_absorb_missing",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({ "pending_candidate_ids": [] })),
            OLD,
        ),
        journal(
            "jrn_absorb_null",
            "mindcore.absorb.decision",
            "applied",
            None,
            OLD,
        ),
    ];
    for row in &rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed absorb.decision journal row");
    }

    let before = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats before compaction");
    assert_eq!(
        before.applied_journal_rows, 4,
        "all four applied absorb.decision rows are counted"
    );
    assert_eq!(
        before.escalation_markers, 1,
        "only the row with a non-empty $.escalations array counts as an escalation marker"
    );

    let pruned = repo
        .prune_applied_journal(&mut tx, &space, CUTOFF)
        .await
        .expect("prune applied journal");
    assert_eq!(
        pruned, 3,
        "empty, missing and null $.escalations rows are still pruned"
    );
    let journal_ids: Vec<String> = sqlx::query_scalar(
        "SELECT receipt_id FROM memory_journal WHERE space_id = ? ORDER BY receipt_id ASC",
    )
    .bind("spc_workshop")
    .fetch_all(&mut *tx)
    .await
    .expect("list remaining journal rows");
    assert_eq!(
        journal_ids,
        vec!["jrn_absorb_active"],
        "the active absorb.decision escalation row survives compaction"
    );
    let after = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats after compaction");
    assert_eq!(after.applied_journal_rows, 1);
    assert_eq!(
        after.escalation_markers, 1,
        "the surviving active absorb.decision row is counted"
    );

    tx.commit().await.expect("commit retention transaction");
    connection.close().await.expect("close the test connection");
}

#[tokio::test]
async fn prune_reclaims_dismissed_escalation_markers_and_counts_only_active_ones() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("retention_dismissed_escalations.db");
    let repo = SqliteMemoryRepository;
    let mut connection = prepared(&path).await;
    let space = SpaceId::new("spc_workshop");

    let mut tx = connection
        .begin()
        .await
        .expect("begin dismissed escalation retention transaction");
    let rows = [
        journal(
            "jrn_dec_all_dismissed",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({
                "pending_candidate_ids": ["cand_all"],
                "escalations": [{
                    "candidate_id": "cand_all",
                    "candidate_revision": 1,
                    "rationale": "dismissed",
                }],
            })),
            OLD,
        ),
        journal(
            "jrn_dec_mixed",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({
                "pending_candidate_ids": ["cand_gone", "cand_live"],
                "escalations": [
                    {
                        "candidate_id": "cand_gone",
                        "candidate_revision": 1,
                        "rationale": "dismissed",
                    },
                    {
                        "candidate_id": "cand_live",
                        "candidate_revision": 1,
                        "rationale": "active",
                    },
                ],
            })),
            OLD,
        ),
        journal(
            "jrn_absorb_dismissed",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({"candidate_id": "cand_absorb_gone", "rationale": "why"})),
            OLD,
        ),
        journal(
            "jrn_absorb_active",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({"candidate_id": "cand_absorb_live", "rationale": "why"})),
            OLD,
        ),
        journal(
            "jrn_consolidate_dismissed",
            "mindcore.consolidate.escalation",
            "applied",
            Some(json!({"rationale": "why"})),
            OLD,
        ),
        journal(
            "jrn_deliberate_dismissed",
            "mindcore.deliberate.escalation",
            "applied",
            Some(json!({"rationale": "why", "proposed_draft": {"text": "draft"}})),
            OLD,
        ),
        journal(
            "jrn_dismiss_dec_all",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_dec_all_dismissed:cand_all"})),
            OLD,
        ),
        journal(
            "jrn_dismiss_dec_gone",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_dec_mixed:cand_gone"})),
            OLD,
        ),
        journal(
            "jrn_dismiss_absorb",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_absorb_dismissed"})),
            OLD,
        ),
        journal(
            "jrn_dismiss_consolidate",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_consolidate_dismissed"})),
            OLD,
        ),
        journal(
            "jrn_dismiss_deliberate",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_deliberate_dismissed"})),
            OLD,
        ),
    ];
    for row in &rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed dismissed escalation journal row");
    }

    let before = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats before compaction");
    assert_eq!(
        before.applied_journal_rows, 11,
        "every seeded applied row is counted"
    );
    assert_eq!(
        before.escalation_markers, 2,
        "only the mixed absorb.decision row and the active absorb.escalation row count"
    );

    let pruned = repo
        .prune_applied_journal(&mut tx, &space, CUTOFF)
        .await
        .expect("prune applied journal");
    assert_eq!(
        pruned, 4,
        "dismissed op markers and the fully dismissed absorb.decision row are reclaimable"
    );
    let journal_ids: Vec<String> = sqlx::query_scalar(
        "SELECT receipt_id FROM memory_journal WHERE space_id = ? ORDER BY receipt_id ASC",
    )
    .bind("spc_workshop")
    .fetch_all(&mut *tx)
    .await
    .expect("list remaining journal rows");
    assert_eq!(
        journal_ids,
        vec![
            "jrn_absorb_active",
            "jrn_dec_mixed",
            "jrn_dismiss_absorb",
            "jrn_dismiss_consolidate",
            "jrn_dismiss_dec_all",
            "jrn_dismiss_dec_gone",
            "jrn_dismiss_deliberate",
        ],
        "active markers and every dismissal row survive; dismissed markers are gone"
    );
    let after = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats after compaction");
    assert_eq!(after.applied_journal_rows, 7);
    assert_eq!(
        after.escalation_markers, 2,
        "dismissed markers and dismissal rows no longer count"
    );

    let again = repo
        .prune_applied_journal(&mut tx, &space, CUTOFF)
        .await
        .expect("prune applied journal again");
    assert_eq!(
        again, 0,
        "active markers and dismissal rows survive repeated compaction"
    );

    tx.commit().await.expect("commit retention transaction");
    connection.close().await.expect("close the test connection");
}

/// NULL and malformed non-JSON `result_json` on escalation markers, absorb decisions and
/// dismissals must never make retention queries fail or diverge from Rust `read_escalations`:
/// unreadable rows are not active markers, are not valid dismissals and are reclaimed once
/// past the cutoff.
async fn retention_tolerates_unreadable_result_json(label: &str, staged: Option<&str>) {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join(format!("retention_unreadable_{label}.db"));
    let repo = SqliteMemoryRepository;
    let mut connection = prepared(&path).await;
    let space = SpaceId::new("spc_workshop");
    let mut tx = connection
        .begin()
        .await
        .expect("begin unreadable result retention transaction");
    let rows = [
        journal(
            "jrn_absorb_bad",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({"candidate_id": "cand_bad", "rationale": "why"})),
            OLD,
        ),
        journal(
            "jrn_consolidate_bad",
            "mindcore.consolidate.escalation",
            "applied",
            Some(json!({"rationale": "why"})),
            OLD,
        ),
        journal(
            "jrn_deliberate_bad",
            "mindcore.deliberate.escalation",
            "applied",
            Some(json!({"rationale": "why"})),
            OLD,
        ),
        journal(
            "jrn_decision_bad",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({"pending_candidate_ids": [], "escalations": []})),
            OLD,
        ),
        journal(
            "jrn_dismiss_bad",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_absorb_active"})),
            OLD,
        ),
        journal(
            "jrn_absorb_active",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({
                "candidate_id": "cand_live",
                "candidate_revision": 1,
                "rationale": "active",
            })),
            OLD,
        ),
    ];
    for row in &rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed journal row");
    }
    for receipt_id in [
        "jrn_absorb_bad",
        "jrn_consolidate_bad",
        "jrn_deliberate_bad",
        "jrn_decision_bad",
        "jrn_dismiss_bad",
    ] {
        sqlx::query(
            "UPDATE memory_journal SET result_json = ? \
             WHERE space_id = ? AND receipt_id = ?",
        )
        .bind(staged)
        .bind("spc_workshop")
        .bind(receipt_id)
        .execute(&mut *tx)
        .await
        .expect("stage unreadable result_json");
    }

    let before = repo
        .retention_stats(&mut tx, &space)
        .await
        .unwrap_or_else(|error| {
            panic!("retention_stats must tolerate {label} result_json: {error}")
        });
    assert_eq!(
        before.applied_journal_rows, 6,
        "every seeded applied row is counted ({label})"
    );
    assert_eq!(
        before.escalation_markers, 1,
        "only the readable active marker counts ({label})"
    );

    let pruned = repo
        .prune_applied_journal(&mut tx, &space, CUTOFF)
        .await
        .unwrap_or_else(|error| {
            panic!("prune_applied_journal must tolerate {label} result_json: {error}")
        });
    assert_eq!(
        pruned, 4,
        "unreadable escalation markers and absorb decisions are reclaimed ({label})"
    );
    let journal_ids: Vec<String> = sqlx::query_scalar(
        "SELECT receipt_id FROM memory_journal WHERE space_id = ? ORDER BY receipt_id ASC",
    )
    .bind("spc_workshop")
    .fetch_all(&mut *tx)
    .await
    .expect("list remaining journal rows");
    assert_eq!(
        journal_ids,
        vec!["jrn_absorb_active", "jrn_dismiss_bad"],
        "the readable active marker and the dismissal row survive ({label})"
    );

    let after = repo
        .retention_stats(&mut tx, &space)
        .await
        .expect("retention stats after pruning");
    assert_eq!(after.applied_journal_rows, 2);
    assert_eq!(
        after.escalation_markers, 1,
        "the unreadable rows no longer count as active markers ({label})"
    );
    let again = repo
        .prune_applied_journal(&mut tx, &space, CUTOFF)
        .await
        .expect("prune applied journal again");
    assert_eq!(
        again, 0,
        "the readable active marker survives repeated compaction ({label})"
    );

    tx.commit()
        .await
        .expect("commit unreadable result transaction");
    connection.close().await.expect("close the test connection");
}

#[tokio::test]
async fn retention_tolerates_null_result_json_rows() {
    retention_tolerates_unreadable_result_json("null", None).await;
}

#[tokio::test]
async fn retention_tolerates_malformed_result_json_rows() {
    retention_tolerates_unreadable_result_json(
        "malformed",
        Some("{\"escalation_id\":\"jrn_absorb_active\""),
    )
    .await;
}
