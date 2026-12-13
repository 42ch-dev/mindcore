//! The bounded committed-fact candidate reads: which rows are candidates, how they rank, how a
//! page continues past equal instants and how a requested fact resolves outside every window.
//!
//! The tests share the parent target's process-wide statement counter, so they take its turn
//! mutex: no statement of theirs may land in another test's window.

use mindcore_sqlite::ingest::{
    self, IngestChunk, ProposalRow, RunKey, PERSPECTIVE_METHODOLOGY_VERSION,
};
use mindcore_sqlite::{ConnectionHandle, MindStore};
use serde_json::json;
use spoke_operations::{jcs_sha256_hex, SpokeResult};
use tempfile::TempDir;

const SPACE: &str = "spc_ingest_journal";
const WRITER: &str = "p_journal";
const OTHER_WRITER: &str = "p_other";
const STATE_DECLARED: &str = "declared";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

/// One declared chunk of `spec.dense`, as the journal's chunkers write it.
fn journal_chunk(ordinal: u32) -> IngestChunk {
    let start = u64::from(ordinal) * 10;
    IngestChunk {
        chunk_id: format!("chunk_{ordinal:08}"),
        document_id: "spec.dense".to_owned(),
        version: 1,
        ordinal,
        start,
        end: start + 10,
        digest: "a".repeat(64),
        state: STATE_DECLARED.to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

/// One committed proposal naming `record_id`, as a settlement pass journals it.
fn committed_row(proposal_id: &str, chunk_id: &str, text: &str, record_id: &str) -> ProposalRow {
    ProposalRow {
        proposal_id: proposal_id.to_owned(),
        chunk_id: chunk_id.to_owned(),
        claim_index: 0,
        kind: "observation".to_owned(),
        text: text.to_owned(),
        anchor: json!({
            "document_id": "spec.dense",
            "version": 1,
            "chunk_id": chunk_id,
            "byte_start": 0,
            "byte_end": 1,
            "digest": "a".repeat(64),
            "as_of": "10 月 22 日",
            "facts": [{
                "documentId": "spec.dense",
                "version": 1,
                "byteStart": 0,
                "byteEnd": 1,
                "digest": "a".repeat(64),
            }],
        }),
        extractor_digest: "b".repeat(64),
        reviewer_digest: Some("c".repeat(64)),
        action: Some("accept".to_owned()),
        reviewer_reason: Some("supported".to_owned()),
        outcome: "committed".to_owned(),
        detail: None,
        retryable: false,
        candidate_id: None,
        capture_receipt_id: None,
        review_receipt_id: None,
        record_ids: vec![record_id.to_owned()],
        decision: None,
    }
}

async fn start_run(
    connection: &ConnectionHandle,
    requester: &str,
    run_id: &str,
    chunks: Vec<IngestChunk>,
) {
    start_run_in(connection, SPACE, requester, run_id, chunks).await;
}

async fn start_run_in(
    connection: &ConnectionHandle,
    space: &str,
    requester: &str,
    run_id: &str,
    chunks: Vec<IngestChunk>,
) {
    let manifest = json!({ "methodology_version": PERSPECTIVE_METHODOLOGY_VERSION });
    ok(ingest::start_exclusive(
        connection,
        space,
        requester,
        run_id,
        &manifest,
        &"d".repeat(64),
        chunks,
    )
    .await);
}

async fn finish_run(connection: &ConnectionHandle, requester: &str, run_id: &str) {
    finish_run_in(connection, SPACE, requester, run_id).await;
}

async fn finish_run_in(connection: &ConnectionHandle, space: &str, requester: &str, run_id: &str) {
    ok(ingest::finish(
        connection,
        RunKey {
            space_id: space,
            requester,
            run_id,
        },
        "completed",
        &json!({}),
    )
    .await);
}

async fn propose(
    connection: &ConnectionHandle,
    requester: &str,
    run_id: &str,
    proposal: &ProposalRow,
) {
    propose_in(connection, SPACE, requester, run_id, proposal).await;
}

async fn propose_in(
    connection: &ConnectionHandle,
    space: &str,
    requester: &str,
    run_id: &str,
    proposal: &ProposalRow,
) {
    ok(ingest::record_proposal(
        connection,
        RunKey {
            space_id: space,
            requester,
            run_id,
        },
        proposal,
    )
    .await);
}

async fn store(dir: &TempDir) -> MindStore {
    MindStore::open(&dir.path().join("authority.sqlite3"))
        .await
        .expect("open store")
}

#[tokio::test]
async fn a_settled_fact_page_crosses_empty_runs_and_answers_newest_first() {
    let _serial = super::serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = store(&dir).await;
    let connection = store.connection();

    // The oldest settlement of the Mind.
    start_run(&connection, WRITER, "run-old", vec![journal_chunk(0)]).await;
    propose(
        &connection,
        WRITER,
        "run-old",
        &committed_row("p_old", "chunk_00000000", "第一段", "rec_old"),
    )
    .await;
    finish_run(&connection, WRITER, "run-old").await;

    // 51 later perspective runs with no settlement at all.
    for ordinal in 0..51 {
        let run_id = format!("run-empty-{ordinal:02}");
        start_run(&connection, WRITER, &run_id, vec![journal_chunk(0)]).await;
        finish_run(&connection, WRITER, &run_id).await;
    }

    // A later run settles more facts than one page carries.
    start_run(&connection, WRITER, "run-new", vec![journal_chunk(0)]).await;
    for ordinal in 0..40 {
        propose(
            &connection,
            WRITER,
            "run-new",
            &committed_row(
                &format!("p_new_{ordinal:03}"),
                "chunk_00000000",
                &format!("第{ordinal}段"),
                &format!("rec_new_{ordinal:03}"),
            ),
        )
        .await;
    }
    finish_run(&connection, WRITER, "run-new").await;

    // The first page is the newest settlement the run window cannot hide.
    let (first, cursor) = ok(ingest::settled_facts(&connection, SPACE, None).await);
    assert_eq!(first.len() as i64, ingest::SETTLED_FACT_PAGE);
    assert_eq!(first[0].record_id, "rec_new_039");
    assert_eq!(first[0].text, "第39段");
    let cursor = cursor.expect("a full page continues");

    // The next page finishes the later run and still reaches the oldest settlement.
    let (second, cursor) = ok(ingest::settled_facts(&connection, SPACE, Some(&cursor)).await);
    assert_eq!(second.len(), 9);
    assert_eq!(second[0].record_id, "rec_new_007");
    assert_eq!(second[8].record_id, "rec_old");
    assert!(cursor.is_none(), "the last page ends the walk");

    // The requested fact resolves outside both the run window and the first page, and carries the
    // evidence settlement journaled rather than the artifact's mutable anchor.
    let oldest = ok(ingest::settled_fact(&connection, SPACE, "rec_old").await)
        .expect("the requested fact resolves");
    assert_eq!(oldest.record_id, "rec_old");
    assert_eq!(oldest.text, "第一段");
    assert_eq!(oldest.anchor["as_of"], json!("10 月 22 日"));
    assert_eq!(
        oldest.anchor["facts"].as_array().map(Vec::len),
        Some(1),
        "the journaled fact set rides with the candidate"
    );
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_new_000").await)
            .map(|fact| (fact.record_id, fact.text)),
        Some(("rec_new_000".to_owned(), "第0段".to_owned()))
    );
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_unknown").await),
        None
    );
    store.close().await;
}

#[tokio::test]
async fn one_runs_settlements_answer_newest_first_under_ties() {
    let _serial = super::serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = store(&dir).await;
    let connection = store.connection();
    start_run(&connection, WRITER, "run-single", vec![journal_chunk(0)]).await;
    for ordinal in 0..70 {
        propose(
            &connection,
            WRITER,
            "run-single",
            &committed_row(
                &format!("p{ordinal:03}"),
                "chunk_00000000",
                &format!("第{ordinal}段"),
                &format!("rec{ordinal:03}"),
            ),
        )
        .await;
    }
    finish_run(&connection, WRITER, "run-single").await;
    // Equal settlement instants: the row identity alone decides the order.
    sqlx::query(
        "UPDATE ingest_proposals SET updated_at = '2026-12-01T00:00:00Z' WHERE space_id = ?",
    )
    .bind(SPACE)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the settlements share one instant");

    let mut seen = Vec::new();
    let mut cursor = None;
    loop {
        let (page, next) = ok(ingest::settled_facts(&connection, SPACE, cursor.as_ref()).await);
        seen.extend(page.into_iter().map(|fact| fact.record_id));
        match next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    let expected: Vec<String> = (0..70)
        .rev()
        .map(|ordinal| format!("rec{ordinal:03}"))
        .collect();
    assert_eq!(
        seen, expected,
        "every settlement is answered exactly once, newest first"
    );
    store.close().await;
}

#[tokio::test]
async fn equal_instants_and_a_repeated_proposal_id_answer_each_row_once() {
    let _serial = super::serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = store(&dir).await;
    let connection = store.connection();

    // 31 distinct settlements fill most of a page.
    start_run(&connection, WRITER, "run-base", vec![journal_chunk(0)]).await;
    for ordinal in 0..31 {
        propose(
            &connection,
            WRITER,
            "run-base",
            &committed_row(
                &format!("p{ordinal:03}"),
                "chunk_00000000",
                &format!("第{ordinal}段"),
                &format!("rec{ordinal:03}"),
            ),
        )
        .await;
    }
    finish_run(&connection, WRITER, "run-base").await;

    // Two writers, one run id and one proposal id: only the whole row identity is unique.
    for (writer, record) in [("p_first", "rec_dup_first"), ("p_second", "rec_dup_second")] {
        start_run(&connection, writer, "run-dup", vec![journal_chunk(0)]).await;
        propose(
            &connection,
            writer,
            "run-dup",
            &committed_row("p000", "chunk_00000000", record, record),
        )
        .await;
        finish_run(&connection, writer, "run-dup").await;
    }
    // The two duplicated rows share both the instant and the proposal id; they sort last.
    sqlx::query(
        "UPDATE ingest_proposals SET updated_at = '2020-01-01T00:00:00Z' \
         WHERE space_id = ? AND run_id = 'run-dup'",
    )
    .bind(SPACE)
    .execute(&mut *connection.acquire().await.expect("conn"))
    .await
    .expect("the duplicate rows share one instant");

    let (first, cursor) = ok(ingest::settled_facts(&connection, SPACE, None).await);
    assert_eq!(first.len() as i64, ingest::SETTLED_FACT_PAGE);
    assert_eq!(first[0].record_id, "rec030");
    assert_eq!(
        first[31].record_id, "rec_dup_second",
        "the writer whose id sorts first is answered first"
    );
    let cursor = cursor.expect("a full page continues");

    // The old cursor key would repeat this tuple and skip the second writer's row.
    let (second, cursor) = ok(ingest::settled_facts(&connection, SPACE, Some(&cursor)).await);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].record_id, "rec_dup_first");
    assert!(cursor.is_none(), "the last page ends the walk");
    store.close().await;
}

/// Journal one access reply on the run's first chunk of `spec.dense`.
async fn journal_access(
    connection: &ConnectionHandle,
    requester: &str,
    run_id: &str,
    reply: &serde_json::Value,
) -> String {
    let digest = ok(jcs_sha256_hex(reply));
    ok(ingest::checkpoint_access(
        connection,
        RunKey {
            space_id: SPACE,
            requester,
            run_id,
        },
        "spec.dense",
        &reply.to_string(),
        &digest,
    )
    .await);
    digest
}

#[tokio::test]
async fn a_document_receipt_survives_another_writer_the_run_horizon_and_a_later_none() {
    let _serial = super::serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = store(&dir).await;
    let connection = store.connection();

    // One dated decision of the version, taken by the first writer.
    start_run(&connection, WRITER, "run-dated", vec![journal_chunk(0)]).await;
    let dated = json!({
        "access": "experienced",
        "anchors": ["observations"],
        "date_quote": "10 月 22 日",
    });
    let dated_digest = journal_access(&connection, WRITER, "run-dated", &dated).await;
    finish_run(&connection, WRITER, "run-dated").await;

    // Another writer rates the same version `none` on 51 later runs: a decision without a date
    // never replaces the one an earlier run read, and no listing horizon hides it.
    let none = json!({ "access": "none", "anchors": [], "date_quote": null });
    for ordinal in 0..51 {
        let run_id = format!("run-none-{ordinal:02}");
        start_run(&connection, OTHER_WRITER, &run_id, vec![journal_chunk(0)]).await;
        journal_access(&connection, OTHER_WRITER, &run_id, &none).await;
        finish_run_in(&connection, SPACE, OTHER_WRITER, &run_id).await;
    }

    // The newest reply that carries a date answers whoever asks, without naming its writer.
    let receipt = ok(ingest::access_receipt(&connection, SPACE, "spec.dense", 1).await)
        .expect("the dated receipt resolves");
    assert_eq!(receipt.digest, dated_digest);
    assert_eq!(receipt.output, dated.to_string());
    assert!(ok(ingest::access_receipt(&connection, SPACE, "spec.dense", 2).await).is_none());
    assert!(ok(ingest::access_receipt(&connection, SPACE, "spec.other", 1).await).is_none());
    assert!(
        ok(ingest::access_receipt(&connection, "spc_another", "spec.dense", 1).await).is_none()
    );
    store.close().await;
}

#[tokio::test]
async fn only_committed_perspective_facts_of_this_space_are_candidates() {
    let _serial = super::serial().await;
    let dir = TempDir::new().expect("temporary directory");
    let store = store(&dir).await;
    let connection = store.connection();

    start_run(&connection, WRITER, "run-a", vec![journal_chunk(0)]).await;
    propose(
        &connection,
        WRITER,
        "run-a",
        &committed_row("p_committed", "chunk_00000000", "已结算", "rec_committed"),
    )
    .await;
    let mut pending = committed_row("p_pending", "chunk_00000000", "待定", "rec_pending");
    pending.outcome = "pending".to_owned();
    pending.retryable = true;
    propose(&connection, WRITER, "run-a", &pending).await;
    let mut rejected = committed_row("p_rejected", "chunk_00000000", "被拒", "rec_rejected");
    rejected.outcome = "rejected".to_owned();
    rejected.action = Some("reject".to_owned());
    propose(&connection, WRITER, "run-a", &rejected).await;
    finish_run(&connection, WRITER, "run-a").await;

    // Another writer of the same space: its committed artifact is a candidate too.
    start_run(
        &connection,
        OTHER_WRITER,
        "run-other",
        vec![journal_chunk(0)],
    )
    .await;
    propose(
        &connection,
        OTHER_WRITER,
        "run-other",
        &committed_row("p_other", "chunk_00000000", "他人结算", "rec_other"),
    )
    .await;
    finish_run(&connection, OTHER_WRITER, "run-other").await;

    // A v1 run's committed proposal is not a perspective settlement.
    ok(ingest::start(
        &connection,
        SPACE,
        WRITER,
        "run-v1",
        &json!({ "request_id": "v1" }),
        &"e".repeat(64),
        vec![journal_chunk(0)],
    )
    .await);
    propose(
        &connection,
        WRITER,
        "run-v1",
        &committed_row("p_v1", "chunk_00000000", "旧方法学", "rec_v1"),
    )
    .await;
    finish_run(&connection, WRITER, "run-v1").await;

    // Another Mind's settlement never appears in this Mind's candidates.
    start_run_in(
        &connection,
        "spc_another",
        WRITER,
        "run-b",
        vec![journal_chunk(0)],
    )
    .await;
    propose_in(
        &connection,
        "spc_another",
        WRITER,
        "run-b",
        &committed_row("p_b", "chunk_00000000", "另一个 Mind", "rec_foreign"),
    )
    .await;
    finish_run_in(&connection, "spc_another", WRITER, "run-b").await;

    let (page, _) = ok(ingest::settled_facts(&connection, SPACE, None).await);
    let ids: Vec<&str> = page.iter().map(|fact| fact.record_id.as_str()).collect();
    assert_eq!(ids, ["rec_other", "rec_committed"]);
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_foreign").await),
        None
    );
    assert_eq!(
        ok(ingest::settled_fact(&connection, SPACE, "rec_rejected").await),
        None
    );
    store.close().await;
}
