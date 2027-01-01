#![cfg(feature = "spoke")]
//! Track 3A CP-1: Mind retention stats and bounded compaction contracts (AC-1, AC-2).

use std::collections::BTreeSet;
use std::path::PathBuf;

use chrono::{TimeZone, Utc};
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::{MindId, SpaceId, SubjectId};
use mindcore_base::ir::{
    CandidateState, Classification, Consumption, MemoryCandidateIr, MemoryContent, MemoryGrantRow,
    MemoryJournalRow, MemoryRepository, Placement, Provenance, ReceiptFailure, ReceiptLease,
    ReceiptState, ReviewReceiptIr,
};
use mindcore_runtime::{
    is_read_only_secondary, minds, MemorySpacesFreezeRequest, MemorySubjectsEnsureRequest, Mind,
    MindStore, OpenMode, RetentionCompactionReport, RetentionStats, SpokeReject, SpokeRejectCode,
    SpokeResult,
};
use mindcore_sqlite::SqliteMemoryRepository;
use serde_json::{json, Map, Number, Value};
use tempfile::TempDir;

const OWNER: &str = "prn_retention_owner";
const LIMITED: &str = "prn_retention_limited";
const SUBJECT: &str = "subj_retention";
const DIGEST: &str = "034a5c6d74a6c8fa3fa25d0e41dd2b10d1a110464c5e9e3f56e7c1a22cf48696";
const OLD: &str = "2026-11-01T00:00:00.000Z";
const FRESH: &str = "2026-12-20T00:00:00.000Z";
const CANDIDATE_FRESH: &str = "2027-02-01T00:00:00.000Z";

fn now() -> chrono::DateTime<Utc> {
    Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0)
        .single()
        .expect("a fixed UTC instant")
}

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected Ok, got {reject:?}"),
    }
}

fn reject<T: std::fmt::Debug>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(value) => panic!("expected Reject, got {value:?}"),
    }
}

struct Fixture {
    _dir: TempDir,
    db_path: PathBuf,
    store: MindStore,
    mind_id: MindId,
    space_id: String,
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().expect("temp dir");
    let db_path = dir.path().join("retention.sqlite3");
    let store = MindStore::open(&db_path).await.expect("open store");
    let created = ok(minds::create(
        &store,
        &mindcore_sqlite::minds::CreateMind {
            mind_id: None,
            display_name: Some("Retention Compaction".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let space_id = created.id.as_str().to_owned();
    let owner = ok(Mind::open(&store, &CallerId::new(OWNER), &created.id).await);
    let ensure: MemorySubjectsEnsureRequest = serde_json::from_value(json!({
        "space_id": space_id,
        "subject_id": SUBJECT,
    }))
    .expect("subject ensure request");
    ok(owner.ensure_subject(&ensure).await);
    // `ensure_subject` files a committed receipt in the same space; the seeded retention
    // expectations count only the rows `seed_rows` writes.
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease
        .transaction()
        .await
        .expect("begin receipt cleanup transaction");
    sqlx::query("DELETE FROM memory_receipts WHERE space_id = ? AND op = 'memory.subjects.ensure'")
        .bind(&space_id)
        .execute(&mut *tx)
        .await
        .expect("delete the ensure_subject receipt");
    tx.commit().await.expect("commit receipt cleanup");
    Fixture {
        _dir: dir,
        db_path,
        store,
        mind_id: created.id,
        space_id,
    }
}

async fn owner_handle(fixture: &Fixture) -> Mind {
    ok(Mind::open(&fixture.store, &CallerId::new(OWNER), &fixture.mind_id).await)
}

async fn grant(store: &MindStore, space: &str, principal: &str, capabilities: &[&str]) {
    let row = MemoryGrantRow {
        grant_id: format!("grt_{principal}"),
        space_id: SpaceId::new(space),
        subject_id: None,
        principal_id: CallerId::new(principal),
        capabilities: capabilities.iter().map(|cap| (*cap).to_owned()).collect(),
        context_ids: Vec::new(),
        shared_access: false,
        expires_at: None,
        revoked_at: None,
        revision: Number::from(1),
        created_at: OLD.to_owned(),
        extensions: Map::new(),
    };
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin grant write");
    SqliteMemoryRepository
        .insert_grant(&mut tx, &row)
        .await
        .expect("seed grant");
    tx.commit().await.expect("commit grant");
}

fn receipt(space: &str, receipt_id: &str, key: &str, state: ReceiptState) -> ReviewReceiptIr {
    ReviewReceiptIr {
        receipt_id: receipt_id.into(),
        space_id: space.into(),
        requester: OWNER.into(),
        operation: "memory.candidates.review".into(),
        idempotency_key: Some(key.into()),
        payload_digest: DIGEST.into(),
        created_at: OLD.into(),
        state,
        extensions: Map::new(),
    }
}

fn journal(
    space: &str,
    receipt_id: &str,
    operation: &str,
    state: &str,
    result: Option<Value>,
    updated_at: &str,
) -> MemoryJournalRow {
    MemoryJournalRow {
        seq: 0,
        receipt_id: receipt_id.into(),
        space_id: SpaceId::new(space),
        subject_id: SubjectId::new(SUBJECT),
        requester: CallerId::new(OWNER),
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
            text: "Retention candidate".into(),
            structured: Some(json!({ "rank": 1 })),
            cognition: None,
        },
        expires_at: expires_at.map(str::to_owned),
    }
}

fn candidate(space: &str, candidate_id: &str, state: CandidateState) -> MemoryCandidateIr {
    MemoryCandidateIr {
        candidate_id: candidate_id.into(),
        space_id: space.into(),
        subject_id: SUBJECT.into(),
        capture_scope: Placement::Context("ctx_a".into()),
        classification: Classification {
            disposition: "promote".into(),
            rationale_codes: vec!["r1".into()],
            confidence: None,
        },
        provenance: Provenance {
            source_context_ids: vec!["ctx_a".into()],
            anchors: vec![],
            captured_by: OWNER.into(),
            captured_at: OLD.into(),
        },
        state,
        occurred_at: Some(OLD.into()),
        created_at: OLD.into(),
        revision: Number::from(1),
        extensions: Map::new(),
    }
}

type ReceiptRow = (
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
);

#[derive(Debug, PartialEq)]
struct RowState {
    receipts: Vec<ReceiptRow>,
    journal: Vec<(String, String, String, Option<String>)>,
    candidates: Vec<(String, String, Option<String>)>,
}

async fn row_state(store: &MindStore, space: &str) -> RowState {
    let mut lease = store.connection().acquire().await.expect("conn");
    let receipts = sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        ),
    >(
        "SELECT receipt_id, status, result_json, error_json, completed_at \
         FROM memory_receipts WHERE space_id = ? ORDER BY receipt_id",
    )
    .bind(space)
    .fetch_all(&mut *lease)
    .await
    .expect("read receipts");
    let journal = sqlx::query_as::<_, (String, String, String, Option<String>)>(
        "SELECT receipt_id, state, op, result_json FROM memory_journal \
         WHERE space_id = ? ORDER BY receipt_id",
    )
    .bind(space)
    .fetch_all(&mut *lease)
    .await
    .expect("read journal");
    let candidates = sqlx::query_as::<_, (String, String, Option<String>)>(
        "SELECT candidate_id, status, expires_at FROM memory_candidates \
         WHERE space_id = ? ORDER BY candidate_id",
    )
    .bind(space)
    .fetch_all(&mut *lease)
    .await
    .expect("read candidates");
    RowState {
        receipts,
        journal,
        candidates,
    }
}

async fn seed_rows(fixture: &Fixture) {
    let space = fixture.space_id.as_str();
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin seed transaction");
    let repo = SqliteMemoryRepository;
    let lease_row = ReceiptLease {
        owner_id: "instance-1".into(),
        expires_at: FRESH.into(),
    };
    let mut failure_details = Map::new();
    failure_details.insert("retry_class".into(), json!("terminal"));
    let receipts = [
        (
            receipt(
                space,
                "rcp_pending",
                "attempt-pending",
                ReceiptState::Pending,
            ),
            Some(&lease_row),
        ),
        (
            receipt(
                space,
                "rcp_old_committed",
                "attempt-old-committed",
                ReceiptState::Committed {
                    completed_at: OLD.into(),
                    result: json!({ "record_ids": ["rec_1"] }),
                },
            ),
            None,
        ),
        (
            receipt(
                space,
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
                space,
                "rcp_fresh_committed",
                "attempt-fresh-committed",
                ReceiptState::Committed {
                    completed_at: FRESH.into(),
                    result: json!({ "record_ids": ["rec_2"] }),
                },
            ),
            None,
        ),
    ];
    for (row, receipt_lease) in &receipts {
        repo.insert_receipt(&mut tx, row, *receipt_lease)
            .await
            .expect("seed receipt");
    }

    let journal_rows = [
        journal(
            space,
            "jrn_old_applied",
            "mindcore.absorb.decision",
            "applied",
            None,
            OLD,
        ),
        journal(
            space,
            "jrn_fresh_applied",
            "mindcore.absorb.decision",
            "applied",
            None,
            FRESH,
        ),
        journal(space, "jrn_pending", "memory.capture", "pending", None, OLD),
        journal(
            space,
            "jrn_quarantined",
            "memory.capture",
            "quarantined",
            None,
            OLD,
        ),
        journal(
            space,
            "jrn_deferred",
            "memory.capture",
            "deferred",
            None,
            OLD,
        ),
        journal(
            space,
            "jrn_escalation",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({ "candidate_id": "cand_escalated", "rationale": "why" })),
            OLD,
        ),
        journal(
            space,
            "jrn_consolidate_escalation",
            "mindcore.consolidate.escalation",
            "applied",
            Some(json!({ "rationale": "held" })),
            OLD,
        ),
        journal(
            space,
            "jrn_deliberate_escalation",
            "mindcore.deliberate.escalation",
            "applied",
            Some(json!({ "rationale": "held" })),
            OLD,
        ),
        journal(
            space,
            "jrn_dismissed",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({ "escalation_id": "esc_1" })),
            OLD,
        ),
    ];
    for row in &journal_rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed journal intent");
    }

    let candidates = [
        candidate(space, "cand_expired", pending_state(Some(OLD))),
        candidate(space, "cand_fresh", pending_state(Some(CANDIDATE_FRESH))),
        candidate(space, "cand_open", pending_state(None)),
        candidate(
            space,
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
    tx.commit().await.expect("commit seed transaction");
}

fn expected_stats_before() -> RetentionStats {
    RetentionStats {
        pending_receipts: 1,
        settled_receipts: 3,
        settled_receipts_with_payload: 3,
        applied_journal_rows: 6,
        unsettled_journal_rows: 3,
        escalation_markers: 3,
        pending_candidates: 3,
        consumed_candidates: 1,
    }
}

#[test]
fn retention_types_are_exported_and_report_round_trips() {
    let report = RetentionCompactionReport {
        settled_receipts_compacted: 2,
        applied_journal_rows_pruned: 1,
        expired_candidates_swept: 3,
    };
    let value = serde_json::to_value(&report).expect("serialize report");
    assert_eq!(
        value,
        json!({
            "settled_receipts_compacted": 2,
            "applied_journal_rows_pruned": 1,
            "expired_candidates_swept": 3,
        })
    );
    let decoded: RetentionCompactionReport =
        serde_json::from_value(value).expect("deserialize report");
    assert_eq!(decoded, report);
    let stats = RetentionStats {
        pending_receipts: 1,
        settled_receipts: 2,
        settled_receipts_with_payload: 3,
        applied_journal_rows: 4,
        unsettled_journal_rows: 5,
        escalation_markers: 6,
        pending_candidates: 7,
        consumed_candidates: 8,
    };
    assert_eq!(stats.consumed_candidates, 8);
}

#[tokio::test]
async fn retention_stats_counts_seeded_rows_without_writing_across_modes() {
    let fixture = fixture().await;
    seed_rows(&fixture).await;
    grant(&fixture.store, &fixture.space_id, LIMITED, &["recall"]).await;
    let expected = expected_stats_before();
    let before = row_state(&fixture.store, &fixture.space_id).await;

    let owner = owner_handle(&fixture).await;
    assert_eq!(ok(owner.retention_stats().await), expected);
    assert_eq!(
        row_state(&fixture.store, &fixture.space_id).await,
        before,
        "retention_stats must not write"
    );

    let shared_store = MindStore::open_with_mode(&fixture.db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(
        shared_store.access_mode(),
        mindcore_runtime::AccessMode::SharedSqlite
    );
    let shared = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &fixture.mind_id).await);
    assert_eq!(ok(shared.retention_stats().await), expected);

    let read_only_store = MindStore::open_with_mode(&fixture.db_path, OpenMode::ReadOnly)
        .await
        .expect("open read-only store");
    assert_eq!(
        read_only_store.access_mode(),
        mindcore_runtime::AccessMode::ReadOnly
    );
    let read_only = ok(Mind::open(&read_only_store, &CallerId::new(OWNER), &fixture.mind_id).await);
    assert_eq!(ok(read_only.retention_stats().await), expected);
    assert_eq!(row_state(&fixture.store, &fixture.space_id).await, before);

    let limited = ok(Mind::open(&fixture.store, &CallerId::new(LIMITED), &fixture.mind_id).await);
    assert_eq!(
        reject(limited.retention_stats().await).code,
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(row_state(&fixture.store, &fixture.space_id).await, before);
}

#[tokio::test]
async fn compact_retention_refuses_read_only_frozen_and_unauthorized_handles() {
    let fixture = fixture().await;
    seed_rows(&fixture).await;
    grant(&fixture.store, &fixture.space_id, LIMITED, &["recall"]).await;
    let before = row_state(&fixture.store, &fixture.space_id).await;

    let read_only_store = MindStore::open_with_mode(&fixture.db_path, OpenMode::ReadOnly)
        .await
        .expect("open read-only store");
    let read_only = ok(Mind::open(&read_only_store, &CallerId::new(OWNER), &fixture.mind_id).await);
    let refusal = reject(read_only.compact_retention(now()).await);
    assert!(
        is_read_only_secondary(&refusal),
        "ReadOnly compact must refuse READ_ONLY_SECONDARY: {refusal:?}"
    );
    assert_eq!(row_state(&fixture.store, &fixture.space_id).await, before);

    let limited = ok(Mind::open(&fixture.store, &CallerId::new(LIMITED), &fixture.mind_id).await);
    assert_eq!(
        reject(limited.compact_retention(now()).await).code,
        SpokeRejectCode::NotAuthorized
    );
    assert_eq!(row_state(&fixture.store, &fixture.space_id).await, before);

    let owner = owner_handle(&fixture).await;
    let freeze: MemorySpacesFreezeRequest = serde_json::from_value(json!({
        "space_id": fixture.space_id,
        "expected_revision": 1,
        "idempotency_key": "freeze-retention",
    }))
    .expect("freeze request");
    ok(owner.freeze(&freeze).await);
    let frozen_before = row_state(&fixture.store, &fixture.space_id).await;
    let frozen = reject(owner.compact_retention(now()).await);
    assert_eq!(frozen.code, SpokeRejectCode::SpaceFrozen, "{frozen:?}");
    assert_eq!(
        row_state(&fixture.store, &fixture.space_id).await,
        frozen_before,
        "a frozen-space refusal must not write"
    );
}

#[tokio::test]
async fn compact_retention_applies_cutoffs_and_preserves_protected_state() {
    let fixture = fixture().await;
    seed_rows(&fixture).await;

    let shared_store = MindStore::open_with_mode(&fixture.db_path, OpenMode::Auto)
        .await
        .expect("open shared store");
    assert_eq!(
        shared_store.access_mode(),
        mindcore_runtime::AccessMode::SharedSqlite
    );
    let shared = ok(Mind::open(&shared_store, &CallerId::new(OWNER), &fixture.mind_id).await);
    let report = ok(shared.compact_retention(now()).await);
    assert_eq!(
        report,
        RetentionCompactionReport {
            settled_receipts_compacted: 2,
            applied_journal_rows_pruned: 1,
            expired_candidates_swept: 1,
        }
    );

    let owner = owner_handle(&fixture).await;
    assert_eq!(
        ok(owner.retention_stats().await),
        RetentionStats {
            pending_receipts: 1,
            settled_receipts: 3,
            settled_receipts_with_payload: 1,
            applied_journal_rows: 5,
            unsettled_journal_rows: 3,
            escalation_markers: 3,
            pending_candidates: 2,
            consumed_candidates: 1,
        }
    );

    let state = row_state(&fixture.store, &fixture.space_id).await;
    let receipt_ids: BTreeSet<&str> = state.receipts.iter().map(|r| r.0.as_str()).collect();
    assert_eq!(
        receipt_ids,
        BTreeSet::from([
            "rcp_fresh_committed",
            "rcp_old_committed",
            "rcp_old_failed",
            "rcp_pending",
        ])
    );
    let receipt_row = |id: &str| -> (
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        state
            .receipts
            .iter()
            .find(|row| row.0.as_str() == id)
            .cloned()
            .unwrap_or_else(|| panic!("missing receipt {id}"))
    };
    for (id, status) in [
        ("rcp_old_committed", "committed"),
        ("rcp_old_failed", "failed"),
    ] {
        let (_, actual_status, result_json, error_json, completed_at) = receipt_row(id);
        assert_eq!(actual_status.as_str(), status);
        assert!(result_json.is_none(), "{id} result payload must be evicted");
        assert!(error_json.is_none(), "{id} error payload must be evicted");
        assert_eq!(completed_at.as_deref(), Some(OLD));
    }
    let (_, status, result_json, error_json, completed_at) = receipt_row("rcp_fresh_committed");
    assert_eq!(status.as_str(), "committed");
    assert!(result_json.is_some(), "a fresh settled payload survives");
    assert!(error_json.is_none());
    assert_eq!(completed_at.as_deref(), Some(FRESH));
    let (_, status, result_json, error_json, completed_at) = receipt_row("rcp_pending");
    assert_eq!(status.as_str(), "pending");
    assert!(result_json.is_none());
    assert!(error_json.is_none());
    assert!(completed_at.is_none());

    let journal_ids: BTreeSet<&str> = state.journal.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(
        journal_ids,
        BTreeSet::from([
            "jrn_consolidate_escalation",
            "jrn_deferred",
            "jrn_deliberate_escalation",
            "jrn_dismissed",
            "jrn_escalation",
            "jrn_fresh_applied",
            "jrn_pending",
            "jrn_quarantined",
        ]),
        "the over-cutoff ordinary applied row is pruned; fresh, unsettled and protected rows remain"
    );
    for operation in [
        "mindcore.absorb.escalation",
        "mindcore.consolidate.escalation",
        "mindcore.deliberate.escalation",
        "mindcore.escalation.dismissed",
    ] {
        assert!(
            state.journal.iter().any(|(_, row_state, op, result)| {
                row_state.as_str() == "applied" && op.as_str() == operation && result.is_some()
            }),
            "protected marker {operation} must survive past its cutoff with its payload"
        );
    }
    for id in ["jrn_pending", "jrn_quarantined", "jrn_deferred"] {
        assert!(
            state
                .journal
                .iter()
                .any(|(row_id, row_state, _, _)| row_id.as_str() == id
                    && row_state.as_str() != "applied"),
            "unsettled row {id} must survive"
        );
    }

    let candidate_ids: BTreeSet<&str> = state.candidates.iter().map(|row| row.0.as_str()).collect();
    assert_eq!(
        candidate_ids,
        BTreeSet::from(["cand_consumed", "cand_fresh", "cand_open"])
    );

    let again = ok(owner.compact_retention(now()).await);
    assert_eq!(
        again,
        RetentionCompactionReport {
            settled_receipts_compacted: 0,
            applied_journal_rows_pruned: 0,
            expired_candidates_swept: 0,
        }
    );
    assert_eq!(row_state(&fixture.store, &fixture.space_id).await, state);
}

#[tokio::test]
async fn compact_retention_preserves_active_absorb_decision_escalations_and_counts_them() {
    let fixture = fixture().await;
    let space = fixture.space_id.as_str();
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin seed transaction");
    let repo = SqliteMemoryRepository;
    let rows = [
        journal(
            space,
            "jrn_absorb_active",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({
                "pending_candidate_ids": ["cand_active"],
                "escalations": [{
                    "candidate_id": "cand_active",
                    "candidate_revision": 1,
                    "rationale": "needs human review",
                }],
            })),
            OLD,
        ),
        journal(
            space,
            "jrn_absorb_empty",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({ "pending_candidate_ids": [], "escalations": [] })),
            OLD,
        ),
        journal(
            space,
            "jrn_absorb_missing",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({ "pending_candidate_ids": [] })),
            OLD,
        ),
    ];
    for row in &rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed absorb decision row");
    }
    tx.commit().await.expect("commit seed transaction");
    drop(lease);

    let owner = owner_handle(&fixture).await;
    let stats = ok(owner.retention_stats().await);
    assert_eq!(
        stats.escalation_markers, 1,
        "an active absorb.decision row counts as one escalation marker: {stats:?}"
    );

    let report = ok(owner.compact_retention(now()).await);
    assert_eq!(
        report.applied_journal_rows_pruned, 2,
        "empty or missing $.escalations absorb.decision rows are still pruned"
    );
    let state = row_state(&fixture.store, &fixture.space_id).await;
    assert!(
        state
            .journal
            .iter()
            .any(|(receipt_id, row_state, op, result)| {
                receipt_id == "jrn_absorb_active"
                    && row_state == "applied"
                    && op == "mindcore.absorb.decision"
                    && result.is_some()
            }),
        "the active absorb.decision escalation row survives compaction: {:?}",
        state.journal
    );
    assert!(
        state
            .journal
            .iter()
            .all(|(receipt_id, _, _, _)| receipt_id != "jrn_absorb_empty"
                && receipt_id != "jrn_absorb_missing"),
        "empty or missing $.escalations absorb.decision rows are gone: {:?}",
        state.journal
    );
    let stats_after = ok(owner.retention_stats().await);
    assert_eq!(
        stats_after.escalation_markers, 1,
        "the surviving active absorb.decision row is counted: {stats_after:?}"
    );
}

#[tokio::test]
async fn compact_retention_reclaims_dismissed_escalations_and_counts_only_active_markers() {
    let fixture = fixture().await;
    let space = fixture.space_id.as_str();
    let mut lease = fixture.store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin seed transaction");
    let repo = SqliteMemoryRepository;
    let rows = [
        journal(
            space,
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
            space,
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
            space,
            "jrn_dec_api",
            "mindcore.absorb.decision",
            "applied",
            Some(json!({
                "pending_candidate_ids": ["cand_api"],
                "escalations": [{
                    "candidate_id": "cand_api",
                    "candidate_revision": 1,
                    "rationale": "dismissed through the runtime",
                }],
            })),
            OLD,
        ),
        journal(
            space,
            "jrn_absorb_dismissed",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({"candidate_id": "cand_absorb_gone", "rationale": "why"})),
            OLD,
        ),
        journal(
            space,
            "jrn_absorb_active",
            "mindcore.absorb.escalation",
            "applied",
            Some(json!({"candidate_id": "cand_absorb_live", "rationale": "why"})),
            OLD,
        ),
        journal(
            space,
            "jrn_dismiss_dec_all",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_dec_all_dismissed:cand_all"})),
            OLD,
        ),
        journal(
            space,
            "jrn_dismiss_dec_gone",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_dec_mixed:cand_gone"})),
            OLD,
        ),
        journal(
            space,
            "jrn_dismiss_absorb",
            "mindcore.escalation.dismissed",
            "applied",
            Some(json!({"escalation_id": "jrn_absorb_dismissed"})),
            OLD,
        ),
    ];
    for row in &rows {
        repo.insert_journal_intent(&mut tx, row)
            .await
            .expect("seed dismissed escalation journal row");
    }
    tx.commit().await.expect("commit seed transaction");
    drop(lease);

    let owner = owner_handle(&fixture).await;
    let stats = ok(owner.retention_stats().await);
    assert_eq!(
        stats.escalation_markers, 3,
        "mixed absorb.decision, active absorb.escalation and the undismissed api marker count: {stats:?}"
    );

    let dismissed = ok(owner.dismiss_escalation("jrn_dec_api:cand_api").await);
    assert_eq!(dismissed.escalation_id, "jrn_dec_api:cand_api");
    let stats_after_dismiss = ok(owner.retention_stats().await);
    assert_eq!(
        stats_after_dismiss.escalation_markers, 2,
        "the runtime dismissal drops the api absorb.decision marker: {stats_after_dismiss:?}"
    );

    let report = ok(owner.compact_retention(now()).await);
    assert_eq!(
        report.applied_journal_rows_pruned, 3,
        "dismissed escalation ops and fully dismissed absorb.decision rows are reclaimable"
    );
    let state = row_state(&fixture.store, &fixture.space_id).await;
    let journal_ids: BTreeSet<&str> = state.journal.iter().map(|row| row.0.as_str()).collect();
    assert!(journal_ids.contains("jrn_dec_mixed"));
    assert!(journal_ids.contains("jrn_absorb_active"));
    for protected in [
        "jrn_dismiss_dec_all",
        "jrn_dismiss_dec_gone",
        "jrn_dismiss_absorb",
    ] {
        assert!(
            journal_ids.contains(protected),
            "dismissal row {protected} must survive compaction: {journal_ids:?}"
        );
    }
    for reclaimed in [
        "jrn_dec_all_dismissed",
        "jrn_dec_api",
        "jrn_absorb_dismissed",
    ] {
        assert!(
            !journal_ids.contains(reclaimed),
            "dismissed marker row {reclaimed} must be reclaimed: {journal_ids:?}"
        );
    }
    assert_eq!(
        journal_ids.len(),
        6,
        "two active markers and four dismissal rows remain: {journal_ids:?}"
    );
    let stats_after = ok(owner.retention_stats().await);
    assert_eq![
        stats_after.escalation_markers, 2,
        "only the two active markers remain counted: {stats_after:?}"
    ];
}
