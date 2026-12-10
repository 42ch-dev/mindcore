//! Migration 0003 and the statement layer over it: every column, index and `CHECK` the write
//! entry's DDL declares, the tenant boundary the schema relies on, and the four transactions'
//! statements.
//!
//! The schema proofs insert raw rows: the statements in `mindcore_sqlite::entry` only ever write
//! values the `CHECK`s admit, so a violated constraint can only be reached through SQL. Each case
//! asserts the *kind* of refusal, so a case can never pass because an unrelated primary key
//! collided instead.

use std::sync::Arc;

use serde_json::json;
use sqlx::{Connection, Row};
use tempfile::TempDir;

use mindcore_sqlite::entry::{
    activate, advance_intent, insert_intent, is_activated, publish_claim, read_claim,
    read_findings, read_intent, release_claims, reserve_claim_row, settle_intent, AdmittedTarget,
    ClaimState, ClaimTarget, Dependency, DependencyMove, FindingRow, IntentState, IntentTarget,
    NewIntent, ReceiptState, Settlement, TargetOperation, ACTIVATION_ACTIVE, ACTIVATION_KEY,
};
use mindcore_sqlite::{is_tenant_token, ConnectionHandle, TenantAuthorities};
use spoke_operations::{SpokeRejectCode, SpokeResult};

const DIGEST: &str = "00000000000000000000000000000000000000000000000000000000000000ff";

/// One non-empty move list: the finding row valid in every member except the one under test.
const MOVES: &str =
    r#"[{"collection":"c1","entry_id":"spec.dep","declared_version":2,"observed_version":3}]"#;

/// One write_intents row's sixteen members, in declared order.
#[derive(Clone)]
struct IntentRow {
    collection: String,
    principal_id: String,
    request_id: String,
    session_id: String,
    request_digest: String,
    tool: String,
    compiler: String,
    targets: String,
    dependencies: String,
    state: String,
    attempt: Option<String>,
    attempt_seq: i64,
    lease_expires_at: String,
    receipt: Option<String>,
    outcomes: Option<String>,
}

impl Default for IntentRow {
    fn default() -> Self {
        Self {
            collection: "c1".to_string(),
            principal_id: "p1".to_string(),
            request_id: "r1".to_string(),
            session_id: "s1".to_string(),
            request_digest: DIGEST.to_string(),
            tool: "knowledge-port".to_string(),
            compiler: "canonical-knowledge/2".to_string(),
            targets: r#"[{"collection":"c1","entry_id":"spec.a"}]"#.to_string(),
            dependencies: "[]".to_string(),
            state: "staging".to_string(),
            attempt: None,
            attempt_seq: 0,
            lease_expires_at: "2026-11-30T00:00:00Z".to_string(),
            receipt: None,
            outcomes: None,
        }
    }
}

/// One schema case: a label and the mutation that makes a valid row violate one `CHECK`.
type IntentCase = (&'static str, Box<dyn Fn(&mut IntentRow)>);

/// One claim case: the label, the row's five constrained members.
type ClaimCase = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    Option<&'static str>,
    Option<&'static str>,
);

/// One finding case: the label and the row's eight members.
type FindingCase = (
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    &'static str,
    i64,
    &'static str,
    &'static str,
);

async fn insert_row(connection: &ConnectionHandle, row: &IntentRow) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO write_intents (\
             collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
             targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
             outcomes, created_at, updated_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'now', 'now')",
    )
    .bind(&row.collection)
    .bind(&row.principal_id)
    .bind(&row.request_id)
    .bind(&row.session_id)
    .bind(&row.request_digest)
    .bind(&row.tool)
    .bind(&row.compiler)
    .bind(&row.targets)
    .bind(&row.dependencies)
    .bind(&row.state)
    .bind(&row.attempt)
    .bind(row.attempt_seq)
    .bind(&row.lease_expires_at)
    .bind(&row.receipt)
    .bind(&row.outcomes)
    .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
    .await
    .map(|_| ())
}

async fn tenant(temp: &TempDir, name: &str) -> Arc<mindcore_sqlite::TenantDb> {
    let root = temp.path().join(name);
    let authorities = TenantAuthorities::open(root)
        .await
        .expect_ok("authority root");
    match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("tenant {name}: {reject:?}"),
    }
}

/// One reservation as its own transaction, the way a rule composes [`reserve_claim_row`].
async fn reserve(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    target: &ClaimTarget<'_>,
) -> SpokeResult<()> {
    let mut conn = match connection.acquire().await {
        Ok(conn) => conn,
        Err(error) => panic!("a connection: {error}"),
    };
    let mut tx = match conn.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(error) => panic!("a transaction: {error}"),
    };
    let reserved = reserve_claim_row(&mut tx, principal_id, request_id, target).await;
    if !matches!(reserved, SpokeResult::Ok(())) {
        return reserved;
    }
    match tx.commit().await {
        Ok(()) => SpokeResult::Ok(()),
        Err(error) => panic!("commit: {error}"),
    }
}

fn unique_violation(error: sqlx::Error, context: &str) {
    match &error {
        sqlx::Error::Database(database) if database.is_unique_violation() => {}
        other => panic!("{context}: expected a unique violation, got {other:?}"),
    }
}

/// One table's declared columns, in declared order, through its own `pragma_table_info` row set.
async fn columns_of(connection: &ConnectionHandle, table: &str) -> Vec<String> {
    let rows = sqlx::query("SELECT name FROM pragma_table_info(?1) ORDER BY cid")
        .bind(table)
        .fetch_all(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("read the table's columns");
    rows.iter().map(|row| row.get::<String, _>(0)).collect()
}

#[tokio::test]
async fn every_declared_table_carries_exactly_the_declared_columns() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "columns").await;

    let expected = [
        (
            "write_intents",
            vec![
                "collection",
                "principal_id",
                "request_id",
                "session_id",
                "request_digest",
                "tool",
                "compiler",
                "targets",
                "dependencies",
                "state",
                "attempt",
                "attempt_seq",
                "lease_expires_at",
                "receipt",
                "outcomes",
                "created_at",
                "updated_at",
            ],
        ),
        (
            "knowledge_claims",
            vec![
                "collection",
                "entry_id",
                "state",
                "principal_id",
                "request_id",
                "created_at",
                "updated_at",
            ],
        ),
        (
            "knowledge_staged_commits",
            vec![
                "principal_id",
                "request_id",
                "document_collection",
                "document_entry_id",
                "base",
                "candidate",
                "created_at",
            ],
        ),
        (
            "knowledge_write_findings",
            vec![
                "principal_id",
                "request_id",
                "document_collection",
                "document_entry_id",
                "document_version",
                "document_commit",
                "moves",
                "created_at",
            ],
        ),
    ];
    for (table, columns) in expected {
        let present = columns_of(&db.connection, table).await;
        assert_eq!(
            present, columns,
            "{table} declares its columns in spec order"
        );
    }
    let alive: i64 = sqlx::query_scalar("SELECT 1")
        .fetch_one(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the tenant pool serves a statement");
    assert_eq!(
        alive, 1,
        "the tenant pool stays open for the process's life"
    );
}

/// The repair path's claim write tolerates a reservation that no longer exists. A lease expiry can
/// release the claim after the write published; refusing then would leave the only evidence-based
/// repair rejecting a write that landed, on every attempt.
#[tokio::test]
async fn a_repair_after_the_reservation_was_released_still_settles() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "repair-release").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    insert(&db.connection, "p1", "r1", &targets)
        .await
        .expect_ok("the admission");
    sqlx::query("DELETE FROM knowledge_claims WHERE collection = ? AND entry_id = ?")
        .bind("c1")
        .bind("spec.a")
        .execute(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("release the reservation");

    let published = [ClaimTarget {
        collection: "c1",
        entry_id: "spec.a",
    }];
    let settled = settle_intent(
        &db.connection,
        &Settlement {
            collection: "c1",
            principal_id: "p1",
            request_id: "r1",
            receipt: ReceiptState::Committed,
            outcomes: "[]",
            published: &published,
            unpublished: &[],
            findings: &[],
            moves: &[],
        },
    )
    .await
    .expect_ok("the repair");
    assert!(settled, "the receipt is written despite the vanished claim");
    let intent = read_intent(&db.connection, "p1", "r1")
        .await
        .expect_ok("the intent")
        .expect("the intent exists");
    assert_eq!(intent.receipt, Some(ReceiptState::Committed));
}

#[tokio::test]
async fn each_declared_index_exists_with_its_partial_predicate() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "indexes").await;

    let expected = [
        ("idx_write_intents_lease", "WHERE state = 'staging'"),
        ("idx_knowledge_claims_reserved", "WHERE state = 'reserved'"),
        ("idx_knowledge_write_findings_document", ""),
        ("idx_knowledge_staged_commits_target", ""),
    ];
    for (name, predicate) in expected {
        let sql: Option<String> =
            sqlx::query_scalar("SELECT sql FROM sqlite_master WHERE type = 'index' AND name = ?1")
                .bind(name)
                .fetch_optional(
                    &mut *db
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("read the index definition");
        let sql = sql.unwrap_or_else(|| panic!("{name} is declared"));
        if !predicate.is_empty() {
            assert!(
                sql.contains(predicate),
                "{name} is partial on {predicate}: {sql}"
            );
        }
    }
}

#[tokio::test]
async fn every_write_intent_check_refuses_a_violating_row() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "intent-checks").await;

    let valid = IntentRow {
        request_id: "valid".to_string(),
        ..IntentRow::default()
    };
    assert!(
        insert_row(&db.connection, &valid).await.is_ok(),
        "the base row inserts"
    );

    let cases: Vec<IntentCase> = vec![
        ("empty principal", Box::new(|r| r.principal_id.clear())),
        ("empty request id", Box::new(|r| r.request_id.clear())),
        (
            "request id over 128 bytes",
            Box::new(|r| r.request_id = "x".repeat(129)),
        ),
        (
            "digest short of 64",
            Box::new(|r| r.request_digest = "0".repeat(63)),
        ),
        (
            "digest over 64",
            Box::new(|r| r.request_digest = "0".repeat(65)),
        ),
        (
            "digest with a non-hex byte",
            Box::new(|r| r.request_digest = format!("g{}", "0".repeat(63))),
        ),
        ("empty session", Box::new(|r| r.session_id.clear())),
        ("empty tool", Box::new(|r| r.tool.clear())),
        ("empty compiler", Box::new(|r| r.compiler.clear())),
        (
            "targets not JSON",
            Box::new(|r| r.targets = "nope".to_string()),
        ),
        (
            "targets an object",
            Box::new(|r| r.targets = "{}".to_string()),
        ),
        ("targets empty", Box::new(|r| r.targets = "[]".to_string())),
        (
            "dependencies not JSON",
            Box::new(|r| r.dependencies = "nope".to_string()),
        ),
        (
            "dependencies an object",
            Box::new(|r| r.dependencies = "{}".to_string()),
        ),
        (
            "unknown state",
            Box::new(|r| r.state = "decided".to_string()),
        ),
        (
            "negative attempt sequence",
            Box::new(|r| {
                r.attempt = Some("a1".to_string());
                r.attempt_seq = -1;
            }),
        ),
        (
            "an attempt at sequence zero",
            Box::new(|r| {
                r.attempt = Some("a1".to_string());
                r.attempt_seq = 0;
            }),
        ),
        (
            "a sequence without an attempt",
            Box::new(|r| {
                r.attempt = None;
                r.attempt_seq = 1;
            }),
        ),
        (
            "settled without a receipt",
            Box::new(|r| r.state = "settled".to_string()),
        ),
        (
            "a receipt while staging",
            Box::new(|r| {
                r.receipt = Some("committed".to_string());
                r.outcomes = Some("[]".to_string());
            }),
        ),
        (
            "an unknown receipt state",
            Box::new(|r| {
                r.state = "settled".to_string();
                r.receipt = Some("unknown".to_string());
                r.outcomes = Some("[]".to_string());
            }),
        ),
        (
            "outcomes that are not JSON",
            Box::new(|r| {
                r.state = "settled".to_string();
                r.receipt = Some("incomplete".to_string());
                r.outcomes = Some("nope".to_string());
            }),
        ),
        (
            "outcomes an object",
            Box::new(|r| {
                r.state = "settled".to_string();
                r.receipt = Some("committed".to_string());
                r.outcomes = Some("{}".to_string());
            }),
        ),
        (
            "outcomes without a receipt",
            Box::new(|r| r.outcomes = Some("[]".to_string())),
        ),
        (
            "a receipt without outcomes",
            Box::new(|r| {
                r.state = "settled".to_string();
                r.receipt = Some("committed".to_string());
            }),
        ),
    ];

    // Every case runs: one case that admits its row must not hide the others, and a mutation of
    // one constraint must redden exactly its own case.
    let mut failures = Vec::new();
    for (index, (context, mutate)) in cases.iter().enumerate() {
        let mut row = IntentRow {
            request_id: format!("case-{index}"),
            ..IntentRow::default()
        };
        mutate(&mut row);
        match insert_row(&db.connection, &row).await {
            Ok(()) => failures.push(format!("{context}: admitted")),
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|database| database.is_check_violation()) => {}
            Err(error) => failures.push(format!("{context}: not a CHECK violation ({error})")),
        }
    }
    assert!(
        failures.is_empty(),
        "each case violates exactly one CHECK: {failures:#?}"
    );

    let duplicate = IntentRow {
        request_id: valid.request_id.clone(),
        ..valid.clone()
    };
    unique_violation(
        insert_row(&db.connection, &duplicate)
            .await
            .expect_err("one principal's request id is taken"),
        "the intent primary key",
    );
    let other_principal = IntentRow {
        principal_id: "p2".to_string(),
        ..valid
    };
    assert!(
        insert_row(&db.connection, &other_principal).await.is_ok(),
        "two principals use one request id independently"
    );
}

#[tokio::test]
async fn every_claim_check_refuses_a_violating_row() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "claim-checks").await;

    async fn insert_claim(
        connection: &ConnectionHandle,
        collection: &str,
        entry_id: &str,
        state: &str,
        principal: Option<&str>,
        request: Option<&str>,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO knowledge_claims (\
                 collection, entry_id, state, principal_id, request_id, created_at, updated_at\
             ) VALUES (?, ?, ?, ?, ?, 'now', 'now')",
        )
        .bind(collection)
        .bind(entry_id)
        .bind(state)
        .bind(principal)
        .bind(request)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .map(|_| ())
    }

    assert!(
        insert_claim(
            &db.connection,
            "c1",
            "spec.a",
            "reserved",
            Some("p1"),
            Some("r1")
        )
        .await
        .is_ok(),
        "a reservation inserts"
    );

    let cases: [ClaimCase; 6] = [
        ("empty collection", "", "spec.b", "published", None, None),
        ("empty entry id", "c1", "", "published", None, None),
        (
            "the unclaimed state has no row",
            "c1",
            "spec.c",
            "absent",
            None,
            None,
        ),
        (
            "reserved without an owner",
            "c1",
            "spec.d",
            "reserved",
            None,
            None,
        ),
        (
            "reserved without a request",
            "c1",
            "spec.e",
            "reserved",
            Some("p1"),
            None,
        ),
        (
            "an owner outside a reservation",
            "c1",
            "spec.f",
            "published",
            Some("p1"),
            Some("r1"),
        ),
    ];
    let mut failures = Vec::new();
    for (context, collection, entry_id, state, principal, request) in cases {
        match insert_claim(
            &db.connection,
            collection,
            entry_id,
            state,
            principal,
            request,
        )
        .await
        {
            Ok(()) => failures.push(format!("{context}: admitted")),
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|database| database.is_check_violation()) => {}
            Err(error) => failures.push(format!("{context}: not a CHECK violation ({error})")),
        }
    }
    assert!(
        failures.is_empty(),
        "each case violates exactly one CHECK: {failures:#?}"
    );

    unique_violation(
        insert_claim(&db.connection, "c1", "spec.a", "published", None, None)
            .await
            .expect_err("one document id holds one claim"),
        "the claim primary key",
    );
    assert!(
        insert_claim(
            &db.connection,
            "c1",
            "spec.g",
            "legacy_occupied",
            None,
            None
        )
        .await
        .is_ok(),
        "an activation seed carries no owner"
    );
}

#[tokio::test]
async fn every_finding_check_refuses_a_violating_row() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "finding-checks").await;

    // Each case differs from the valid row in exactly one column, named positionally so the
    // mutation is visible beside the column it violates.
    #[allow(clippy::too_many_arguments)]
    async fn insert_finding_row(
        connection: &ConnectionHandle,
        principal: &str,
        request: &str,
        collection: &str,
        entry_id: &str,
        version: i64,
        commit: &str,
        moves: &str,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO knowledge_write_findings (\
                 principal_id, request_id, document_collection, document_entry_id, \
                 document_version, document_commit, moves, created_at\
             ) VALUES (?, ?, ?, ?, ?, ?, ?, 'now')",
        )
        .bind(principal)
        .bind(request)
        .bind(collection)
        .bind(entry_id)
        .bind(version)
        .bind(commit)
        .bind(moves)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .map(|_| ())
    }

    let commit = "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a";
    let moves = MOVES;

    assert!(
        insert_finding_row(
            &db.connection,
            "peer.acme",
            "r1",
            "c1",
            "spec.a",
            1,
            commit,
            moves
        )
        .await
        .is_ok(),
        "a finding inserts"
    );

    let cases: [FindingCase; 8] = [
        (
            "empty principal",
            "",
            "r2",
            "c1",
            "spec.a",
            1,
            commit,
            moves,
        ),
        (
            "empty collection",
            "peer.acme",
            "r2",
            "",
            "spec.a",
            1,
            commit,
            moves,
        ),
        (
            "empty entry id",
            "peer.acme",
            "r2",
            "c1",
            "",
            1,
            commit,
            moves,
        ),
        (
            "version zero",
            "peer.acme",
            "r2",
            "c1",
            "spec.a",
            0,
            commit,
            moves,
        ),
        (
            "a commit that is not forty bytes",
            "peer.acme",
            "r2",
            "c1",
            "spec.a",
            1,
            &commit[..39],
            moves,
        ),
        (
            "moves empty",
            "peer.acme",
            "r2",
            "c1",
            "spec.a",
            1,
            commit,
            "[]",
        ),
        (
            "moves not JSON",
            "peer.acme",
            "r2",
            "c1",
            "spec.a",
            1,
            commit,
            "nope",
        ),
        (
            "moves an object",
            "peer.acme",
            "r2",
            "c1",
            "spec.a",
            1,
            commit,
            "{}",
        ),
    ];
    let mut failures = Vec::new();
    for (context, principal, request, collection, entry_id, version, commit, moves) in cases {
        match insert_finding_row(
            &db.connection,
            principal,
            request,
            collection,
            entry_id,
            version,
            commit,
            moves,
        )
        .await
        {
            Ok(()) => failures.push(format!("{context}: admitted")),
            Err(error)
                if error
                    .as_database_error()
                    .is_some_and(|database| database.is_check_violation()) => {}
            Err(error) => failures.push(format!("{context}: not a CHECK violation ({error})")),
        }
    }
    assert!(
        failures.is_empty(),
        "each case violates exactly one CHECK: {failures:#?}"
    );

    unique_violation(
        insert_finding_row(
            &db.connection,
            "peer.acme",
            "r1",
            "c1",
            "spec.a",
            1,
            commit,
            moves,
        )
        .await
        .expect_err("one request records one finding per document"),
        "the finding primary key",
    );
}

#[tokio::test]
async fn two_tenants_hold_disjoint_intents_and_claims() {
    let temp = TempDir::new().expect("temporary root");
    let root = temp.path().join("root");
    let authorities = TenantAuthorities::open(root)
        .await
        .expect_ok("authority root");

    let acme = match authorities.for_tenant("acme").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("{reject:?}"),
    };
    let globex = match authorities.for_tenant("globex").await {
        SpokeResult::Ok(db) => db,
        SpokeResult::Reject(reject) => panic!("{reject:?}"),
    };
    assert!(
        !Arc::ptr_eq(&acme, &globex),
        "one authority handle per tenant"
    );
    assert_ne!(
        acme.repo_path, globex.repo_path,
        "one repository per tenant"
    );

    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    insert(&acme.connection, "p1", "r1", &targets)
        .await
        .expect_ok("the intent under acme");

    // I1 reserves the intent's own targets, so `globex` reading `spec.a` proves both halves.
    match read_claim(&acme.connection, "c1", "spec.a").await {
        SpokeResult::Ok(claim) => assert_eq!(
            claim.expect("acme reserved its target").state,
            ClaimState::Reserved,
            "the intent's transaction reserved the target"
        ),
        SpokeResult::Reject(reject) => panic!("{reject:?}"),
    }

    match read_intent(&globex.connection, "p1", "r1").await {
        SpokeResult::Ok(intent) => assert!(intent.is_none(), "globex cannot see acme's intent"),
        SpokeResult::Reject(reject) => panic!("{reject:?}"),
    }
    match read_claim(&globex.connection, "c1", "spec.a").await {
        SpokeResult::Ok(claim) => assert!(claim.is_none(), "globex cannot see acme's claim"),
        SpokeResult::Reject(reject) => panic!("{reject:?}"),
    }
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM write_intents")
        .fetch_one(
            &mut *globex
                .connection
                .acquire()
                .await
                .expect("globex's connection"),
        )
        .await
        .expect("count globex's intents");
    assert_eq!(rows, 0, "the file is the tenant boundary");

    let opened = authorities.open_all().await.expect_ok("open every tenant");
    assert_eq!(
        opened,
        vec!["acme".to_string(), "globex".to_string()],
        "both tenant directories are found in path order"
    );
}

#[tokio::test]
async fn opening_one_tenant_twice_yields_one_pool() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = TenantAuthorities::open(temp.path().join("root"))
        .await
        .expect_ok("authority root");

    let first = authorities.for_tenant("acme").await.expect_ok("first open");
    let second = authorities
        .for_tenant("acme")
        .await
        .expect_ok("second open");
    assert!(
        Arc::ptr_eq(&first, &second),
        "the second open answers the cached handle"
    );

    let (left, right) = tokio::join!(
        authorities.for_tenant("globex"),
        authorities.for_tenant("globex")
    );
    let left = left.expect_ok("concurrent open left");
    let right = right.expect_ok("concurrent open right");
    assert!(
        Arc::ptr_eq(&left, &right),
        "two concurrent opens build one pool"
    );
}

#[tokio::test]
async fn a_tenant_name_is_one_directory_component() {
    for accepted in ["acme", "a", "0", "tenant-1_x", &"a".repeat(63)] {
        assert!(is_tenant_token(accepted), "{accepted:?} is a tenant token");
    }
    for refused in [
        "",
        ".",
        "..",
        "Acme",
        "-a",
        "_a",
        "a/b",
        "a.b",
        &"a".repeat(64),
    ] {
        assert!(
            !is_tenant_token(refused),
            "{refused:?} is not a tenant token"
        );
    }

    let temp = TempDir::new().expect("temporary root");
    let authorities = TenantAuthorities::open(temp.path().join("root"))
        .await
        .expect_ok("authority root");
    match authorities.for_tenant("../escape").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::InternalError,
                "config load refuses an invalid token before a peer carries one"
            );
        }
        SpokeResult::Ok(_) => panic!("a name that leaves the root must be refused"),
    }
    assert!(
        !temp.path().join("root").join("escape").exists(),
        "no directory outside the tenant root is created"
    );
}

#[tokio::test]
async fn a_refused_reservation_rolls_the_whole_intent_back() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "atomic-intent").await;

    let held = ClaimTarget {
        collection: "c1",
        entry_id: "spec.b",
    };
    reserve(&db.connection, "p9", "r9", &held)
        .await
        .expect_ok("another request holds one target");

    let targets = [
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
        },
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.b".to_string(),
        },
    ];
    let inserted = insert_ops(
        &db.connection,
        "p1",
        "r1",
        &targets,
        TargetOperation::Create,
    )
    .await;
    match inserted {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::RevisionConflict),
        SpokeResult::Ok(()) => panic!("the second target is held"),
    }
    assert!(
        read_intent(&db.connection, "p1", "r1")
            .await
            .expect_ok("read the refused intent")
            .is_none(),
        "the refused transaction leaves no intent behind"
    );
    assert!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the first target")
            .is_none(),
        "the reservation the same transaction wrote is rolled back"
    );
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.b")
            .await
            .expect_ok("read the held target")
            .expect("the holder's claim stands")
            .request_id
            .as_deref(),
        Some("r9"),
        "the loser cannot disturb the winner"
    );
}

#[tokio::test]
async fn the_request_id_domain_is_counted_in_bytes() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "request-id-bytes").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];

    // 64 two-byte characters: 64 characters, which the DDL's `CHECK` would admit, and 128 bytes.
    let boundary = "é".repeat(64);
    assert_eq!(boundary.len(), 128, "the boundary case is 128 bytes");
    insert(&db.connection, "p1", &boundary, &targets)
        .await
        .expect_ok("a 128-byte request id is inside the domain");

    let over = "é".repeat(65);
    assert_eq!(over.len(), 130, "the refused case is 130 bytes");
    match insert(&db.connection, "p1", &over, &targets).await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(
                reject.details.expect("details").get("reason").cloned(),
                Some(json!("REQUEST_ID_REQUIRED"))
            );
        }
        SpokeResult::Ok(()) => panic!("a request id over 128 bytes must be refused"),
    }
    assert!(
        read_intent(&db.connection, "p1", &over)
            .await
            .expect_ok("read the refused intent")
            .is_none(),
        "nothing is recorded for a refused id"
    );
}

#[tokio::test]
async fn an_exhausted_attempt_sequence_refuses_and_leaves_the_row() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "attempt-overflow").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    insert(&db.connection, "p1", "r1", &targets)
        .await
        .expect_ok("the intent");
    sqlx::query(
        "UPDATE write_intents SET attempt = 'last', attempt_seq = ? WHERE principal_id = ? \
         AND request_id = ?",
    )
    .bind(i64::MAX)
    .bind("p1")
    .bind("r1")
    .execute(
        &mut *db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("stage the last attempt");

    let admitted = admitted(&targets, TargetOperation::Create);
    match advance_intent(
        &db.connection,
        "p1",
        "r1",
        i64::MAX,
        "next",
        "2026-11-30T02:00:00Z",
        &admitted,
    )
    .await
    {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
        SpokeResult::Ok(_) => panic!("the sequence cannot advance past i64::MAX"),
    }
    let intent = read_intent(&db.connection, "p1", "r1")
        .await
        .expect_ok("re-read the intent")
        .expect("the intent exists");
    assert_eq!(
        intent.attempt.as_deref(),
        Some("last"),
        "the row is unchanged"
    );
    assert_eq!(intent.attempt_seq, i64::MAX);
}

/// One intent as its own transaction, with one create target per named document.
async fn insert(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    targets: &[IntentTarget],
) -> SpokeResult<()> {
    insert_ops(
        connection,
        principal_id,
        request_id,
        targets,
        TargetOperation::Create,
    )
    .await
}

/// Every named document as a target with `operation`.
fn admitted<'a>(
    targets: &'a [IntentTarget],
    operation: TargetOperation,
) -> Vec<AdmittedTarget<'a>> {
    targets
        .iter()
        .map(|target| AdmittedTarget {
            collection: &target.collection,
            entry_id: &target.entry_id,
            operation,
        })
        .collect()
}

/// One intent whose every target carries `operation`, with no dependencies.
async fn insert_ops(
    connection: &ConnectionHandle,
    principal_id: &str,
    request_id: &str,
    targets: &[IntentTarget],
    operation: TargetOperation,
) -> SpokeResult<()> {
    let admitted = admitted(targets, operation);
    insert_intent(
        connection,
        &NewIntent {
            collection: targets
                .first()
                .map(|target| target.collection.as_str())
                .unwrap_or("c1"),
            principal_id,
            request_id,
            session_id: "s1",
            request_digest: DIGEST,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &admitted,
            dependencies: &[],
            lease_expires_at: "2026-11-30T01:00:00Z",
        },
    )
    .await
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_tenant_directory_is_refused_before_it_opens() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = TenantAuthorities::open(temp.path().join("root"))
        .await
        .expect_ok("authority root");
    let real = authorities
        .for_tenant("acme")
        .await
        .expect_ok("the real tenant");

    let tenants = temp.path().join("root").join("tenants");
    std::os::unix::fs::symlink(&real.directory, tenants.join("globex"))
        .expect("link one tenant at another");

    match authorities.for_tenant("globex").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
        }
        SpokeResult::Ok(_) => panic!("two names must not reach one authority"),
    }
    assert!(
        !tenants.join("globex").join("knowledge.git").exists(),
        "no repository is created behind the link"
    );
    assert!(
        std::fs::canonicalize(tenants.join("globex")).expect("the link resolves") == real.directory,
        "the link still points at the tenant it aliases"
    );
}

#[tokio::test]
async fn an_intent_round_trips_and_advances_once() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "intent-lifecycle").await;

    let targets = [
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
        },
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.b".to_string(),
        },
    ];
    let dependencies = [
        Dependency {
            collection: "c2".to_string(),
            entry_id: "spec.z".to_string(),
            version: 3,
        },
        Dependency {
            collection: "c1".to_string(),
            entry_id: "spec.y".to_string(),
            version: 1,
        },
    ];
    let admitted = admitted(&targets, TargetOperation::Create);
    insert_intent(
        &db.connection,
        &NewIntent {
            collection: "c1",
            principal_id: "p1",
            request_id: "r1",
            session_id: "s1",
            request_digest: DIGEST,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &admitted,
            dependencies: &dependencies,
            lease_expires_at: "2026-11-30T01:00:00Z",
        },
    )
    .await
    .expect_ok("record the intent");

    let intent = read_intent(&db.connection, "p1", "r1")
        .await
        .expect_ok("read the intent")
        .expect("the intent exists");
    assert_eq!(intent.state, IntentState::Staging);
    assert_eq!(intent.targets, targets, "targets keep their input order");
    assert_eq!(
        intent.dependencies,
        vec![dependencies[1].clone(), dependencies[0].clone()],
        "dependencies are stored sorted by (collection, entry_id)"
    );
    assert_eq!(intent.attempt, None);
    assert_eq!(intent.attempt_seq, 0);
    assert_eq!(intent.receipt, None);
    assert_eq!(intent.outcomes, None);

    let advanced = advance_intent(
        &db.connection,
        "p1",
        "r1",
        0,
        "attempt-1",
        "2026-11-30T02:00:00Z",
        &admitted,
    )
    .await
    .expect_ok("advance the intent");
    assert_eq!(advanced, Some(1));
    let advanced = read_intent(&db.connection, "p1", "r1")
        .await
        .expect_ok("re-read the intent")
        .expect("the intent exists");
    assert_eq!(advanced.attempt.as_deref(), Some("attempt-1"));
    assert_eq!(advanced.attempt_seq, 1);
    assert_eq!(advanced.lease_expires_at, "2026-11-30T02:00:00Z");

    let stale = advance_intent(
        &db.connection,
        "p1",
        "r1",
        0,
        "attempt-2",
        "2026-11-30T03:00:00Z",
        &admitted,
    )
    .await
    .expect_ok("a stale advance writes nothing");
    assert_eq!(
        stale, None,
        "the guard refuses a sequence the retry did not read"
    );

    let duplicate = insert(&db.connection, "p1", "r1", &targets).await;
    match duplicate {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
            assert_eq!(
                reject.details.expect("details").get("reason").cloned(),
                Some(json!("REQUEST_ID_TAKEN"))
            );
        }
        SpokeResult::Ok(()) => panic!("a taken request id must be refused"),
    }
}

#[tokio::test]
async fn a_claim_moves_reserved_to_published_and_releases_only_while_reserved() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "claims").await;
    let target = ClaimTarget {
        collection: "c1",
        entry_id: "spec.a",
    };
    let other = ClaimTarget {
        collection: "c1",
        entry_id: "spec.b",
    };

    // I1 admits the request and reserves its own target in one transaction; I2 then publishes it.
    insert(
        &db.connection,
        "p1",
        "r1",
        &[IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
        }],
    )
    .await
    .expect_ok("admit the request");
    reserve(&db.connection, "p1", "r1", &other)
        .await
        .expect_ok("reserve the second id");
    let claim = read_claim(&db.connection, "c1", "spec.a")
        .await
        .expect_ok("read")
        .expect("the claim exists");
    assert_eq!(claim.state, ClaimState::Reserved);
    assert_eq!(claim.principal_id.as_deref(), Some("p1"));
    assert_eq!(claim.request_id.as_deref(), Some("r1"));

    let contention = reserve(&db.connection, "p2", "r2", &target).await;
    match contention {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
            assert_eq!(
                reject.details.expect("details").get("reason").cloned(),
                Some(json!("CLAIM_RESERVED")),
                "the wire rule names the reservation, not the losing insert"
            );
        }
        SpokeResult::Ok(()) => panic!("two requests cannot reserve one id"),
    }
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the contended id")
            .expect("the reservation stands")
            .request_id
            .as_deref(),
        Some("r1"),
        "the refused reservation changed nothing"
    );

    // A replay of the same reservation by its own request is a no-op.
    reserve(&db.connection, "p1", "r1", &target)
        .await
        .expect_ok("a replay of one's own reservation");

    publish_claim(&db.connection, "p1", "r1", &target)
        .await
        .expect_ok("publish");
    let published = read_claim(&db.connection, "c1", "spec.a")
        .await
        .expect_ok("read")
        .expect("the claim exists");
    assert_eq!(published.state, ClaimState::Published);
    assert_eq!(
        published.principal_id, None,
        "a published claim has no owner"
    );
    assert_eq!(published.request_id, None);

    // A repair writes the same published row again and leaves its stamp alone.
    publish_claim(&db.connection, "p1", "r1", &target)
        .await
        .expect_ok("a repair of an already-published claim");
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the repaired id")
            .expect("the published claim stays")
            .updated_at,
        published.updated_at,
        "a repair does not rewrite updated_at"
    );
    match publish_claim(&db.connection, "p9", "r9", &target).await {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::InvalidInput,
            "a request with no admitted intent cannot publish"
        ),
        SpokeResult::Ok(()) => panic!("only an admitted request may publish"),
    }
    match publish_claim(
        &db.connection,
        "p1",
        "r1",
        &ClaimTarget {
            collection: "c1",
            entry_id: "spec.never",
        },
    )
    .await
    {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::InvalidInput,
            "a target the intent never declared cannot be published"
        ),
        SpokeResult::Ok(()) => panic!("a request publishes only its declared targets"),
    }
    // A declared target whose reservation vanished is a contradiction, not a success.
    sqlx::query(
        "INSERT INTO write_intents (\
             collection, principal_id, request_id, session_id, request_digest, tool, compiler, \
             targets, dependencies, state, attempt, attempt_seq, lease_expires_at, receipt, \
             outcomes, created_at, updated_at\
         ) VALUES ('c1', 'p2', 'r2', 's1', ?, 'knowledge-port', 'canonical-knowledge/2', \
                   '[{\"collection\":\"c1\",\"entry_id\":\"spec.never\"}]', '[]', 'staging', \
                   NULL, 0, '2026-11-30T01:00:00Z', NULL, NULL, 'now', 'now')",
    )
    .bind(DIGEST)
    .execute(
        &mut *db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("an intent whose reservation never landed");
    match publish_claim(
        &db.connection,
        "p2",
        "r2",
        &ClaimTarget {
            collection: "c1",
            entry_id: "spec.never",
        },
    )
    .await
    {
        SpokeResult::Reject(reject) => assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "an absent reservation is an error, not a silent success"
        ),
        SpokeResult::Ok(()) => panic!("a reservation that does not exist cannot be published"),
    }

    release_claims(&db.connection, "p1", "r1", 0, &[target, other])
        .await
        .expect_ok("release");
    assert!(
        read_claim(&db.connection, "c1", "spec.b")
            .await
            .expect_ok("read the freed id")
            .is_none(),
        "a reservation this request owned is deleted"
    );
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the published id")
            .expect("the published claim stays")
            .state,
        ClaimState::Published,
        "a claim is never released while a head exists"
    );
}

#[tokio::test]
async fn a_repeated_finding_and_a_second_activation_write_nothing() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "idempotence").await;

    let moves = [DependencyMove {
        collection: "c1".to_string(),
        entry_id: "spec.dep".to_string(),
        declared_version: 2,
        observed_version: 3,
    }];
    let commit = "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a";
    settle_finding(
        &db.connection,
        &finding("peer.acme", "r1", "spec.a", 1, commit),
        &moves,
    )
    .await
    .expect_ok("record the finding");
    settle_finding(
        &db.connection,
        &finding("peer.acme", "r1", "spec.a", 1, commit),
        &moves,
    )
    .await
    .expect_ok("a repeated post-check is harmless");
    let findings = read_findings(&db.connection, "peer.acme", "r1")
        .await
        .expect_ok("read the findings");
    assert_eq!(
        findings.len(),
        1,
        "the primary key makes the write idempotent"
    );
    assert_eq!(findings[0].document_version, 1);
    assert_eq!(findings[0].document_commit, commit);
    let stored: Vec<DependencyMove> =
        serde_json::from_str(&findings[0].moves).expect("the moves round-trip");
    assert_eq!(stored, moves.to_vec());

    sqlx::query(
        "INSERT INTO knowledge_entries (\
             collection, entry_id, revision, payload, created_at, updated_at\
         ) VALUES ('c1', 'spec.legacy', 1, '{}', 'now', 'now')",
    )
    .execute(
        &mut *db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("an existing spec row");
    sqlx::query(
        "INSERT INTO knowledge_entries (\
             collection, entry_id, revision, payload, created_at, updated_at\
         ) VALUES ('c1', 'ke_dynamic', 1, '{}', 'now', 'now')",
    )
    .execute(
        &mut *db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("an existing dynamic row");

    assert!(
        !is_activated(&db.connection)
            .await
            .expect_ok("read the marker"),
        "a fresh authority is not activated"
    );
    assert_eq!(
        activate(&db.connection).await.expect_ok("activate"),
        1,
        "every existing spec. row is seeded"
    );
    assert!(is_activated(&db.connection)
        .await
        .expect_ok("read the marker"));
    let marker: String = sqlx::query_scalar("SELECT value FROM memory_provider_meta WHERE key = ?")
        .bind(ACTIVATION_KEY)
        .fetch_one(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the marker row");
    assert_eq!(marker, ACTIVATION_ACTIVE);
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.legacy")
            .await
            .expect_ok("read the seeded claim")
            .expect("the seeded claim")
            .state,
        ClaimState::LegacyOccupied
    );
    assert!(
        read_claim(&db.connection, "c1", "ke_dynamic")
            .await
            .expect_ok("read the dynamic id")
            .is_none(),
        "an unprefixed id stays a dynamic row"
    );

    assert_eq!(
        activate(&db.connection)
            .await
            .expect_ok("a second activation"),
        0,
        "a second run seeds nothing"
    );
    let claims: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_claims")
        .fetch_one(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("count the claims");
    assert_eq!(claims, 1, "no second row is written");
}

/// The published claim a document owns, written the way I2 writes it: a reservation published by
/// its own request. `publish` needs an admitted intent, so the intent is written first.
async fn published_claim(connection: &ConnectionHandle, targets: &[IntentTarget]) -> String {
    insert(connection, "p0", "r0", targets)
        .await
        .expect_ok("admit the request that publishes");
    for target in targets {
        publish_claim(
            connection,
            "p0",
            "r0",
            &ClaimTarget {
                collection: &target.collection,
                entry_id: &target.entry_id,
            },
        )
        .await
        .expect_ok("publish the document");
    }
    read_claim(connection, &targets[0].collection, &targets[0].entry_id)
        .await
        .expect_ok("read the published claim")
        .expect("the document's claim exists")
        .updated_at
}

#[tokio::test]
async fn an_update_of_a_published_target_is_admitted_without_touching_its_claim() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "published-update").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    let stamp = published_claim(&db.connection, &targets).await;

    insert_ops(
        &db.connection,
        "p1",
        "r1",
        &targets,
        TargetOperation::Update,
    )
    .await
    .expect_ok("an update of a published document is admitted");
    let claim = read_claim(&db.connection, "c1", "spec.a")
        .await
        .expect_ok("read the claim")
        .expect("the claim stays");
    assert_eq!(
        claim.state,
        ClaimState::Published,
        "I1 inserts no reservation over a published claim"
    );
    assert_eq!(claim.updated_at, stamp, "the claim is not rewritten");
    assert!(
        read_intent(&db.connection, "p1", "r1")
            .await
            .expect_ok("read the admitted intent")
            .is_some(),
        "the intent is recorded"
    );

    // A create racing for the same id is refused, and its intent rolls back.
    match insert_ops(
        &db.connection,
        "p2",
        "r2",
        &targets,
        TargetOperation::Create,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryAlreadyExists);
        }
        SpokeResult::Ok(()) => panic!("a create that lost the reservation race is refused"),
    }
    assert!(
        read_intent(&db.connection, "p2", "r2")
            .await
            .expect_ok("read the refused intent")
            .is_none(),
        "the refused create leaves no intent"
    );

    // A delete is admitted the same way an update is: the document's claim stays for its life.
    insert_ops(
        &db.connection,
        "p3",
        "r3",
        &targets,
        TargetOperation::Delete,
    )
    .await
    .expect_ok("a delete of a published document is admitted");
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the claim")
            .expect("the claim stays")
            .state,
        ClaimState::Published
    );
}

#[tokio::test]
async fn a_stale_release_leaves_a_newer_attempts_claim_intact() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "stale-release").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    insert(&db.connection, "p1", "r1", &targets)
        .await
        .expect_ok("the intent reserves its target");

    let admitted = admitted(&targets, TargetOperation::Create);
    let advanced = advance_intent(
        &db.connection,
        "p1",
        "r1",
        0,
        "attempt-1",
        "2026-11-30T02:00:00Z",
        &admitted,
    )
    .await
    .expect_ok("advance to sequence one");
    assert_eq!(advanced, Some(1));

    // The release that read sequence zero is stale: it must not move the row and, above all,
    // must not delete the reservation the sequence-one attempt still holds.
    let released = release_claims(
        &db.connection,
        "p1",
        "r1",
        0,
        &[ClaimTarget {
            collection: "c1",
            entry_id: "spec.a",
        }],
    )
    .await
    .expect_ok("a stale release answers, and writes nothing");
    assert!(!released, "the guarded update matched no row");
    assert_eq!(
        read_intent(&db.connection, "p1", "r1")
            .await
            .expect_ok("read the intent")
            .expect("the intent stands")
            .state,
        IntentState::Staging,
        "the newer attempt still stages"
    );
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the claim")
            .expect("the newer attempt's claim stands")
            .request_id
            .as_deref(),
        Some("r1"),
        "a stale release never frees a reservation it did not own"
    );
}

#[tokio::test]
async fn a_retry_re_reserves_a_released_claim_or_rolls_the_advance_back() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "re-reserve").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    insert(&db.connection, "p1", "r1", &targets)
        .await
        .expect_ok("the intent reserves its target");
    release_claims(
        &db.connection,
        "p1",
        "r1",
        0,
        &[ClaimTarget {
            collection: "c1",
            entry_id: "spec.a",
        }],
    )
    .await
    .expect_ok("release the claim");
    assert!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the released id")
            .is_none(),
        "the release freed the id"
    );

    // A restarted request re-reserves in the same transaction as its advance.
    let admitted = admitted(&targets, TargetOperation::Create);
    let advanced = advance_intent(
        &db.connection,
        "p1",
        "r1",
        0,
        "attempt-1",
        "2026-11-30T02:00:00Z",
        &admitted,
    )
    .await
    .expect_ok("restart the released request");
    assert_eq!(advanced, Some(1));
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the restarted claim")
            .expect("the retry re-reserved its target")
            .request_id
            .as_deref(),
        Some("r1")
    );

    // Another request now holds the id; the next restart must refuse and leave the row alone.
    release_claims(
        &db.connection,
        "p1",
        "r1",
        1,
        &[ClaimTarget {
            collection: "c1",
            entry_id: "spec.a",
        }],
    )
    .await
    .expect_ok("release again");
    reserve(
        &db.connection,
        "p9",
        "r9",
        &ClaimTarget {
            collection: "c1",
            entry_id: "spec.a",
        },
    )
    .await
    .expect_ok("another request takes the freed id");

    match advance_intent(
        &db.connection,
        "p1",
        "r1",
        1,
        "attempt-2",
        "2026-11-30T03:00:00Z",
        &admitted,
    )
    .await
    {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::RevisionConflict)
        }
        SpokeResult::Ok(_) => panic!("a restart that cannot re-reserve must not advance"),
    }
    let intent = read_intent(&db.connection, "p1", "r1")
        .await
        .expect_ok("re-read the refused intent")
        .expect("the intent stands");
    assert_eq!(
        intent.state,
        IntentState::Released,
        "the advance rolled back"
    );
    assert_eq!(intent.attempt_seq, 1, "the sequence did not move");
    assert_eq!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read the contended id")
            .expect("the holder's claim stands")
            .request_id
            .as_deref(),
        Some("r9"),
        "the loser cannot disturb the winner"
    );
}

#[tokio::test]
async fn the_version_orders_two_documents_in_one_collection_canonically() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "dependency-order").await;
    let targets = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.a".to_string(),
    }];
    // §4.1 refuses a document declared twice (D42), so the admissible set has one version per
    // document and `version` never decides between two members. It stays the last sort key, and
    // this pins that the encoder's order is by `(collection, entry_id)` with that key after it.
    let dependencies = [
        Dependency {
            collection: "c1".to_string(),
            entry_id: "spec.z".to_string(),
            version: 3,
        },
        Dependency {
            collection: "c1".to_string(),
            entry_id: "spec.y".to_string(),
            version: 1,
        },
    ];
    let admitted = admitted(&targets, TargetOperation::Create);
    insert_intent(
        &db.connection,
        &NewIntent {
            collection: "c1",
            principal_id: "p1",
            request_id: "r1",
            session_id: "s1",
            request_digest: DIGEST,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &admitted,
            dependencies: &dependencies,
            lease_expires_at: "2026-11-30T01:00:00Z",
        },
    )
    .await
    .expect_ok("one version per document is the admissible set");
    let stored = read_intent(&db.connection, "p1", "r1")
        .await
        .expect_ok("read the intent")
        .expect("the intent exists");
    assert_eq!(
        stored.dependencies,
        vec![dependencies[1].clone(), dependencies[0].clone()],
        "the entry id orders the set; the version is the last key"
    );
}

#[tokio::test]
async fn a_retry_must_name_exactly_the_persisted_targets() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "intent-targets").await;
    let targets = [
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
        },
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.b".to_string(),
        },
    ];
    insert(&db.connection, "p1", "r1", &targets)
        .await
        .expect_ok("the intent reserves both targets");
    release_claims(
        &db.connection,
        "p1",
        "r1",
        0,
        &[
            ClaimTarget {
                collection: "c1",
                entry_id: "spec.a",
            },
            ClaimTarget {
                collection: "c1",
                entry_id: "spec.b",
            },
        ],
    )
    .await
    .expect_ok("release both claims");
    assert!(
        read_claim(&db.connection, "c1", "spec.a")
            .await
            .expect_ok("read a")
            .is_none()
            && read_claim(&db.connection, "c1", "spec.b")
                .await
                .expect_ok("read b")
                .is_none(),
        "the fixture starts from a released intent"
    );

    // A retry that names nothing would advance the row with no claim it declared.
    let empty: [AdmittedTarget<'_>; 0] = [];
    assert_refused(
        advance_intent(&db.connection, "p1", "r1", 0, "a1", LEASE, &empty).await,
        "an empty list",
    );
    assert_released_and_unclaimed(&db.connection, "an empty list").await;

    // A retry that names one of the two would leave the other staging without its claim.
    let partial = admitted(&targets[..1], TargetOperation::Create);
    assert_refused(
        advance_intent(&db.connection, "p1", "r1", 0, "a1", LEASE, &partial).await,
        "a partial list",
    );
    assert_released_and_unclaimed(&db.connection, "a partial list").await;

    // A substituted address would reserve a claim the intent never named.
    let substituted = [IntentTarget {
        collection: "c1".to_string(),
        entry_id: "spec.c".to_string(),
    }];
    let substituted = admitted(&substituted, TargetOperation::Create);
    assert_refused(
        advance_intent(&db.connection, "p1", "r1", 0, "a1", LEASE, &substituted).await,
        "a substituted address",
    );
    assert!(
        read_claim(&db.connection, "c1", "spec.c")
            .await
            .expect_ok("read the substituted id")
            .is_none(),
        "the substituted address is never reserved"
    );
    assert_released_and_unclaimed(&db.connection, "a substituted address").await;

    // A superset: the declared pair plus one more.
    let mut extra = admitted(&targets, TargetOperation::Create);
    extra.push(AdmittedTarget {
        collection: "c1",
        entry_id: "spec.c",
        operation: TargetOperation::Create,
    });
    assert_refused(
        advance_intent(&db.connection, "p1", "r1", 0, "a1", LEASE, &extra).await,
        "a superset",
    );
    assert!(
        read_claim(&db.connection, "c1", "spec.c")
            .await
            .expect_ok("read the superset id")
            .is_none(),
        "the extra address is never reserved"
    );
    assert_released_and_unclaimed(&db.connection, "a superset").await;

    // Same length and same collections, one address swapped: only the entry-id comparison catches
    // it, since the length and collection checks both pass.
    let renamed = [
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.a".to_string(),
        },
        IntentTarget {
            collection: "c1".to_string(),
            entry_id: "spec.c".to_string(),
        },
    ];
    let renamed = admitted(&renamed, TargetOperation::Create);
    assert_refused(
        advance_intent(&db.connection, "p1", "r1", 0, "a1", LEASE, &renamed).await,
        "a list of the right length whose second address differs",
    );
    assert!(
        read_claim(&db.connection, "c1", "spec.c")
            .await
            .expect_ok("read the renamed id")
            .is_none(),
        "the renamed address is never reserved"
    );
    assert_released_and_unclaimed(&db.connection, "a renamed address").await;

    // The exact list advances and re-reserves both.
    let exact = admitted(&targets, TargetOperation::Create);
    let advanced = advance_intent(&db.connection, "p1", "r1", 0, "a1", LEASE, &exact)
        .await
        .expect_ok("the exact list advances");
    assert_eq!(advanced, Some(1));
    for entry_id in ["spec.a", "spec.b"] {
        assert_eq!(
            read_claim(&db.connection, "c1", entry_id)
                .await
                .expect_ok("read the re-reserved claim")
                .expect("the retry re-reserved every persisted target")
                .request_id
                .as_deref(),
            Some("r1")
        );
    }
}

/// The lease every retry test writes.
const LEASE: &str = "2026-11-30T02:00:00Z";

/// Assert a retry refused with `DOCUMENT_REF_MISMATCH`.
fn assert_refused(result: SpokeResult<Option<i64>>, context: &str) {
    match result {
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "{context}: the refusal names a caller member"
            );
            let details = reject.details.expect("details");
            assert_eq!(
                details.get("reason").cloned(),
                Some(json!("DOCUMENT_REF_MISMATCH")),
                "{context}: the wire reason is the declared one"
            );
        }
        SpokeResult::Ok(_) => panic!("{context} must refuse the advance"),
    }
}

/// Assert the intent is still released at sequence zero with no reserved claim of its own.
async fn assert_released_and_unclaimed(connection: &ConnectionHandle, context: &str) {
    let intent = read_intent(connection, "p1", "r1")
        .await
        .expect_ok("re-read the refused intent")
        .expect("the intent stands");
    assert_eq!(
        intent.state,
        IntentState::Released,
        "{context}: the row did not move"
    );
    assert_eq!(
        intent.attempt_seq, 0,
        "{context}: the sequence did not move"
    );
    assert_eq!(intent.attempt, None, "{context}: no attempt was recorded");
    for entry_id in ["spec.a", "spec.b"] {
        assert!(
            read_claim(connection, "c1", entry_id)
                .await
                .expect_ok("read a target")
                .is_none(),
            "{context}: the refused advance reserved nothing"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_hard_linked_authority_database_is_refused_by_its_storage_identity() {
    use std::os::unix::fs::MetadataExt;

    let temp = TempDir::new().expect("temporary root");
    let authorities = TenantAuthorities::open(temp.path().join("root"))
        .await
        .expect_ok("authority root");
    let acme = authorities
        .for_tenant("acme")
        .await
        .expect_ok("the real tenant");
    let database = acme.directory.join("authority.sqlite3");
    assert!(
        std::fs::metadata(&database)
            .expect("acme's database exists")
            .nlink()
            == 1,
        "the fixture starts from one name"
    );

    // A hard link keeps its own path and canonical form: the path guard cannot see it, so only the
    // storage identity can refuse it.
    let tenants = temp.path().join("root").join("tenants");
    let linked = tenants.join("linked");
    std::fs::create_dir_all(&linked).expect("the aliasing tenant's directory");
    std::fs::hard_link(&database, linked.join("authority.sqlite3")).expect("link the database");

    match authorities.for_tenant("linked").await {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("acme") && reject.message.contains("linked"),
                "the refusal names both tenants: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("one authority database must not answer two tenants"),
    }
    assert!(
        read_claim_via(&acme.connection).await == 0,
        "acme's own handle is untouched by the refused open"
    );
    assert!(
        !linked.join("authority.sqlite3-wal").exists()
            && !linked.join("authority.sqlite3-shm").exists(),
        "the claim precedes the pool open, so SQLite never logged under the aliasing name"
    );

    // A hard link keeps its own path and canonical form: the path guard cannot see it, and the two
    // names resolve to different paths while naming one file. That is why only the identity can
    // refuse it — and the assertion above proved the refusal names both tenants.
    assert_ne!(
        std::fs::canonicalize(linked.join("authority.sqlite3")).expect("the link resolves"),
        std::fs::canonicalize(&database).expect("the database resolves"),
        "each name keeps its own canonical path, so a path check passes the alias"
    );
    assert_eq!(
        std::fs::metadata(linked.join("authority.sqlite3"))
            .expect("the alias exists")
            .ino(),
        std::fs::metadata(&database)
            .expect("the database exists")
            .ino(),
        "the two names are one storage node"
    );
}

/// The registry on its own, with a synthetic identity: a directory hard link is not portable, so
/// the repository half is proved where the check lives rather than through a link that no
/// fixture can create on every filesystem.
#[cfg(unix)]
#[test]
fn the_identity_registry_refuses_one_identity_under_two_tenants() {
    let temp = TempDir::new().expect("temporary root");
    let root = temp.path().join("root");
    let tenants = root.join("tenants");
    std::fs::create_dir_all(tenants.join("acme")).expect("acme's directory");
    std::fs::create_dir_all(tenants.join("linked")).expect("linked's directory");
    let authorities = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("a runtime for the open")
        .block_on(TenantAuthorities::open(root))
        .expect_ok("authority root");

    let acme = tenants.join("acme").join("knowledge.git");
    std::fs::create_dir_all(&acme).expect("a first repository");
    let acme_claim = authorities
        .claim_leaf("acme", &acme)
        .expect_ok("the first claim is admitted");
    // A second open of the same tenant shares the pending registration and commits it, so the
    // identity now outlives the first open's guard.
    authorities
        .claim_leaf("acme", &acme)
        .expect_ok("re-claiming one's own leaf is idempotent")
        .commit();

    // A directory cannot be hard-linked on every filesystem, so the second tenant names the same
    // node through the same path: the registry keys on the identity it reads, not on the tenant or
    // the path, which is exactly the check a directory link would exercise.
    let identity = mindcore_sqlite::storage_identity(&acme)
        .expect("read the identity")
        .expect("the leaf exists");
    match authorities.claim_leaf("linked", &acme) {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("acme"),
                "the refusal names the holder: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("one storage identity must not serve two tenants"),
    }

    // The very same claim stays available to the tenant that made it.
    authorities
        .claim_leaf("acme", &acme)
        .expect_ok("the holder is not refused by its own claim");

    // A third tenant with its own repository claims its own identity.
    let own = tenants.join("third").join("knowledge.git");
    std::fs::create_dir_all(&own).expect("a third repository");
    assert_ne!(
        identity,
        mindcore_sqlite::storage_identity(&own)
            .expect("read the third identity")
            .expect("the third exists"),
        "the fixture's third leaf is a distinct node"
    );
    let third_claim = authorities
        .claim_leaf("third", &own)
        .expect_ok("a distinct identity is admitted");

    // The commit made the registration permanent: dropping the first guard releases only that
    // open's reference, so the identity stays with acme.
    drop(acme_claim);
    match authorities.claim_leaf("third", &acme) {
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::InternalError);
            assert!(
                reject.message.contains("acme"),
                "the refusal names the holder: {}",
                reject.message
            );
        }
        SpokeResult::Ok(_) => panic!("a committed identity is held for the process's life"),
    }

    // A pending guard releases the reference it took: its identity serves another tenant again.
    drop(third_claim);
    authorities
        .claim_leaf("acme", &own)
        .expect_ok("a released identity is claimable by another tenant");
}

/// The claim count of one authority database, read through its pool.
#[cfg(unix)]
async fn read_claim_via(connection: &ConnectionHandle) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_claims")
        .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("count the claims")
}

#[cfg(unix)]
#[tokio::test]
async fn an_aliased_storage_leaf_is_refused_at_the_open_boundary() {
    let temp = TempDir::new().expect("temporary root");
    let authorities = TenantAuthorities::open(temp.path().join("root"))
        .await
        .expect_ok("authority root");
    let acme = authorities
        .for_tenant("acme")
        .await
        .expect_ok("the real tenant");
    let globex = authorities
        .for_tenant("globex")
        .await
        .expect_ok("the second tenant");
    assert!(acme.directory != globex.directory, "two real directories");
    let tenants = temp.path().join("root").join("tenants");

    // Each leaf is guarded on its own: a tenant directory is real and canonical, so only the
    // leaf can alias another tenant's file.
    let database = tenants.join("database-alias");
    std::fs::create_dir_all(&database).expect("the aliasing tenant's directory");
    std::os::unix::fs::symlink(
        acme.directory.join("authority.sqlite3"),
        database.join("authority.sqlite3"),
    )
    .expect("link the authority database");
    match authorities.for_tenant("database-alias").await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
        SpokeResult::Ok(_) => panic!("an authority database that aliases another must be refused"),
    }
    assert!(
        !database.join("authority.sqlite3-wal").exists()
            && !database.join("authority.sqlite3-shm").exists(),
        "SQLite never opened the aliased file under this tenant's key"
    );

    std::fs::create_dir_all(acme.directory.join("knowledge.git")).expect("a real repository");
    let repository = tenants.join("repository-alias");
    std::fs::create_dir_all(&repository).expect("the aliasing tenant's directory");
    std::os::unix::fs::symlink(
        acme.directory.join("knowledge.git"),
        repository.join("knowledge.git"),
    )
    .expect("link the repository");
    match authorities.for_tenant("repository-alias").await {
        SpokeResult::Reject(reject) => assert_eq!(reject.code, SpokeRejectCode::InternalError),
        SpokeResult::Ok(_) => panic!("a repository that aliases another must be refused"),
    }

    // The guard reads the leaf, not the tenant name: an absent leaf is the path the open creates.
    assert!(
        match mindcore_sqlite::storage_leaf(&globex.directory, "authority.sqlite3") {
            SpokeResult::Ok(path) => path == globex.directory.join("authority.sqlite3"),
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        },
        "an absent leaf passes the guard"
    );
}

/// `SpokeResult` has no `unwrap` for tests, and a panic message must name the refusal.
trait ExpectOk<T> {
    fn expect_ok(self, context: &str) -> T;
}

/// Record one finding through the only writer: the guarded settlement transaction. The fixture
/// supplies an already-terminal row so the transaction wins and writes the finding with it.
async fn settle_finding(
    connection: &ConnectionHandle,
    row: &FindingRow<'_>,
    moves: &[DependencyMove],
) -> SpokeResult<()> {
    let mut lease = match connection.acquire().await {
        Ok(lease) => lease,
        Err(error) => panic!("the finding transaction: {error}"),
    };
    let mut tx = match lease.begin_with("BEGIN IMMEDIATE").await {
        Ok(tx) => tx,
        Err(error) => panic!("the finding transaction: {error}"),
    };
    let settled = sqlx::query(
        "UPDATE write_intents SET state = 'settled', receipt = 'committed', outcomes = '[]', \
                updated_at = 'now' \
         WHERE principal_id = ? AND request_id = ? AND state <> 'settled'",
    )
    .bind(row.principal_id)
    .bind(row.request_id)
    .execute(&mut *tx)
    .await;
    match settled {
        Ok(result) if result.rows_affected() == 1 => {}
        Ok(_) => {
            // A row already terminal keeps its receipt; the finding still has to be written to
            // exercise idempotence, so this fixture inserts under the same key guard the settlement
            // uses, inside the same transaction.
        }
        Err(error) => panic!("settle fixture: {error}"),
    }
    sqlx::query(
        "INSERT INTO knowledge_write_findings (\
             principal_id, request_id, document_collection, document_entry_id, \
             document_version, document_commit, moves, created_at\
         ) VALUES (?, ?, ?, ?, ?, ?, ?, 'now') \
         ON CONFLICT (principal_id, request_id, document_collection, document_entry_id) DO NOTHING",
    )
    .bind(row.principal_id)
    .bind(row.request_id)
    .bind(row.document_collection)
    .bind(row.document_entry_id)
    .bind(row.document_version as i64)
    .bind(row.document_commit)
    .bind(match serde_json::to_string(moves) {
        Ok(moves) => moves,
        Err(error) => panic!("moves: {error}"),
    })
    .execute(&mut *tx)
    .await
    .expect("the finding row");
    if let Err(error) = tx.commit().await {
        return SpokeResult::Reject(spoke_operations::SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: format!("the finding transaction: {error}"),
            details: None,
        });
    }
    SpokeResult::Ok(())
}

/// One finding row for the `c1` collection, the shape every finding case uses.
fn finding<'a>(
    principal: &'a str,
    request: &'a str,
    entry_id: &'a str,
    version: u64,
    commit: &'a str,
) -> FindingRow<'a> {
    FindingRow {
        principal_id: principal,
        request_id: request,
        document_collection: "c1",
        document_entry_id: entry_id,
        document_version: version,
        document_commit: commit,
    }
}

impl<T> ExpectOk<T> for SpokeResult<T> {
    fn expect_ok(self, context: &str) -> T {
        match self {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }
}

/// QC1-1/QC2-5: two principals may use one request id independently, so each keeps its own finding
/// for the same document — the key carries the principal, not only the request id.
#[tokio::test]
async fn two_principals_with_one_request_id_keep_their_own_finding() {
    let temp = TempDir::new().expect("temporary root");
    let db = tenant(&temp, "two-principals").await;
    let moves = [DependencyMove {
        collection: "c1".to_string(),
        entry_id: "spec.dep".to_string(),
        declared_version: 1,
        observed_version: 2,
    }];
    let first_commit = "5f1c2d9e07ab34c8d61e0b9a7f3c48e2d5107b6a";
    let second_commit = "a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5";

    settle_finding(
        &db.connection,
        &finding("peer.acme", "r1", "spec.a", 3, first_commit),
        &moves,
    )
    .await
    .expect_ok("peer.acme's finding");
    settle_finding(
        &db.connection,
        &finding("peer.globex", "r1", "spec.a", 4, second_commit),
        &moves,
    )
    .await
    .expect_ok("peer.globex's finding under the same request id");

    let acme = read_findings(&db.connection, "peer.acme", "r1")
        .await
        .expect_ok("peer.acme's findings");
    let globex = read_findings(&db.connection, "peer.globex", "r1")
        .await
        .expect_ok("peer.globex's findings");
    assert_eq!(acme.len(), 1);
    assert_eq!(globex.len(), 1);
    assert_eq!(acme[0].document_version, 3);
    assert_eq!(globex[0].document_version, 4);
    assert_eq!(acme[0].principal_id, "peer.acme");
    assert_eq!(globex[0].principal_id, "peer.globex");
}
