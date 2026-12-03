//! The product batch contract (`2026-12-02-batch-production-and-capability-degrade.md`): one
//! identity per family, one receipt, and the four additive entry points driven end to end.
//!
//! The fixtures use the real tenant authority, the real bare repository and the real write
//! boundaries, so a case pins durable state rather than a decision table.

use mindcore_spoke::entry::batch::{
    item_list_digest, validate_identity, validate_items, BatchIdentity, BatchReceipt, BatchState,
    Family, ListItem, Mode, BATCH_IDENTITY_INVALID,
};
use serde_json::Value;
use spoke_operations::{SpokeReject, SpokeResult};

fn identity(batch_id: &str, family: Family, round: u32) -> BatchIdentity {
    BatchIdentity {
        batch_id: batch_id.to_owned(),
        family,
        correction_round: round,
    }
}

trait SpokeOk<T> {
    fn unwrap_ok(self, context: &str) -> T;
}

impl<T> SpokeOk<T> for SpokeResult<T> {
    fn unwrap_ok(self, context: &str) -> T {
        match self {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    result.unwrap_ok(context)
}

fn reason(reject: &SpokeReject) -> Option<&str> {
    reject.details.as_ref()?.get("reason")?.as_str()
}

fn item(position: usize, id: &str, digest: Option<&str>, skip: Option<&str>) -> ListItem {
    ListItem {
        position,
        item_id: id.to_owned(),
        digest: digest.map(str::to_owned),
        skip: skip.map(str::to_owned),
    }
}

#[test]
fn the_same_identity_and_item_id_derive_one_request_id() {
    let batch = identity("flush-1", Family::Facts, 0);
    let first = batch.request_id("mind_one", "f-1").unwrap_ok("digest");
    let second = batch.request_id("mind_one", "f-1").unwrap_ok("digest");
    assert_eq!(first, second);
    assert!(first.starts_with("b."));
    assert_eq!(first.len(), 66, "b. plus 64 lowercase hex");
    assert!(first[2..]
        .chars()
        .all(|character| character.is_ascii_hexdigit() && !character.is_ascii_uppercase()));
}

#[test]
fn every_identity_component_changes_the_request_id() {
    let base = identity("flush-1", Family::Facts, 0);
    let reference = base.request_id("mind_one", "f-1").unwrap_ok("digest");
    assert_ne!(
        base.request_id("mind_two", "f-1").unwrap_ok("digest"),
        reference,
        "the Mind is part of the identity"
    );
    assert_ne!(
        base.request_id("mind_one", "f-2").unwrap_ok("digest"),
        reference,
        "the item is part of the identity"
    );
    assert_ne!(
        identity("flush-1", Family::Facts, 1)
            .request_id("mind_one", "f-1")
            .unwrap_ok("digest"),
        reference,
        "the correction round is part of the identity"
    );
    assert_ne!(
        identity("flush-1", Family::Cognition, 0)
            .request_id("mind_one", "f-1")
            .unwrap_ok("digest"),
        reference,
        "the family is part of the identity"
    );
    assert_ne!(
        identity("flush-2", Family::Facts, 0)
            .request_id("mind_one", "f-1")
            .unwrap_ok("digest"),
        reference,
        "the caller's token is part of the identity"
    );
}

#[test]
fn an_out_of_domain_identity_or_item_list_is_refused_by_name() {
    for batch in [
        identity("", Family::Facts, 0),
        identity(&"a".repeat(129), Family::Facts, 0),
        identity("has\u{7}control", Family::Facts, 0),
    ] {
        match validate_identity(&batch) {
            SpokeResult::Reject(reject) => {
                assert_eq!(reason(&reject), Some(BATCH_IDENTITY_INVALID))
            }
            SpokeResult::Ok(()) => panic!("{batch:?} must be refused"),
        }
    }
    for items in [vec![""], vec![&"a".repeat(129)[..]], vec!["dup", "dup"]] {
        match validate_items(items) {
            SpokeResult::Reject(reject) => {
                assert_eq!(reason(&reject), Some(BATCH_IDENTITY_INVALID))
            }
            SpokeResult::Ok(()) => panic!("the item list must be refused"),
        }
    }
    assert!(matches!(validate_items(["a", "b"]), SpokeResult::Ok(())));
}

#[test]
fn item_list_digest_is_replay_equal_and_names_order_and_skips() {
    let declared = vec![
        item(0, "a", Some("aa"), None),
        item(1, "b", None, Some("empty item")),
        item(2, "c", Some("cc"), None),
    ];
    let first = item_list_digest(Family::Facts, 0, &declared).unwrap_ok("digest");
    let second = item_list_digest(Family::Facts, 0, &declared).unwrap_ok("digest");
    assert_eq!(first, second, "the same inputs answer the same digest");

    let mut reordered = declared.clone();
    reordered.swap(0, 2);
    assert_ne!(
        item_list_digest(Family::Facts, 0, &reordered).unwrap_ok("digest"),
        first,
        "a reordered list is different bytes"
    );

    let mut reskipped = declared.clone();
    reskipped[1].skip = Some("a different reason".to_owned());
    assert_ne!(
        item_list_digest(Family::Facts, 0, &reskipped).unwrap_ok("digest"),
        first,
        "the skip set and its reasons are part of the digest"
    );

    assert_ne!(
        item_list_digest(Family::Cognition, 0, &declared).unwrap_ok("digest"),
        first,
        "the family is part of the digest"
    );
}

#[test]
fn the_receipt_partitions_the_list_and_derives_its_state() {
    let batch = identity("flush-1", Family::Facts, 0);
    let digest = "0".repeat(64);
    let committed = BatchReceipt::derive(
        &batch,
        Mode::Sequential,
        2,
        digest.clone(),
        vec![
            mindcore_spoke::entry::batch::CommittedItem {
                position: 1,
                item_id: "b".to_owned(),
                identity: mindcore_spoke::entry::batch::CommittedIdentity::Fact {
                    collection: "mind:m".to_owned(),
                    entry_id: "b".to_owned(),
                    revision: 1,
                },
            },
            mindcore_spoke::entry::batch::CommittedItem {
                position: 0,
                item_id: "a".to_owned(),
                identity: mindcore_spoke::entry::batch::CommittedIdentity::Fact {
                    collection: "mind:m".to_owned(),
                    entry_id: "a".to_owned(),
                    revision: 1,
                },
            },
        ],
        vec![],
        vec![],
        mindcore_spoke::entry::batch::GateAnswer::Decided,
    )
    .unwrap_ok("receipt");
    assert_eq!(committed.state, BatchState::Committed);
    assert_eq!(committed.committed[0].position, 0, "declared order");

    let incomplete = BatchReceipt::derive(
        &batch,
        Mode::Sequential,
        2,
        digest.clone(),
        vec![mindcore_spoke::entry::batch::CommittedItem {
            position: 0,
            item_id: "a".to_owned(),
            identity: mindcore_spoke::entry::batch::CommittedIdentity::Fact {
                collection: "mind:m".to_owned(),
                entry_id: "a".to_owned(),
                revision: 1,
            },
        }],
        vec![mindcore_spoke::entry::batch::RefusedItem {
            position: 1,
            item_id: "b".to_owned(),
            code: Some("SOURCE_ANCHOR_REQUIRED".to_owned()),
            reason: "anchor".to_owned(),
            retry: mindcore_spoke::entry::batch::Retry::Alone,
        }],
        vec![],
        mindcore_spoke::entry::batch::GateAnswer::Decided,
    )
    .unwrap_ok("receipt");
    assert_eq!(incomplete.state, BatchState::Incomplete);

    let broken = BatchReceipt::derive(
        &batch,
        Mode::Sequential,
        2,
        digest,
        vec![],
        vec![],
        vec![],
        mindcore_spoke::entry::batch::GateAnswer::Decided,
    );
    match broken {
        SpokeResult::Reject(reject) => assert_eq!(reason(&reject), Some(BATCH_IDENTITY_INVALID)),
        SpokeResult::Ok(_) => panic!("a receipt that partitions nothing must be refused"),
    }
}

#[test]
fn the_document_gate_answers_carry_their_own_state() {
    let batch = identity("flush-1", Family::Documents, 0);
    for (answer, state) in [
        (
            mindcore_spoke::entry::batch::GateAnswer::InFlight,
            BatchState::InFlight,
        ),
        (
            mindcore_spoke::entry::batch::GateAnswer::Unknown,
            BatchState::Unknown,
        ),
    ] {
        let receipt = BatchReceipt::derive(
            &batch,
            Mode::Gate,
            1,
            "0".repeat(64),
            vec![],
            vec![],
            vec![],
            answer,
        )
        .unwrap_ok("receipt");
        assert_eq!(receipt.state, state);
        assert!(receipt.committed.is_empty() && receipt.incomplete.is_empty());
    }
}

#[test]
fn a_receipt_serializes_with_the_delivered_state_names() {
    let batch = identity("flush-1", Family::Memory, 0);
    let receipt = BatchReceipt::derive(
        &batch,
        Mode::Sequential,
        0,
        "0".repeat(64),
        vec![],
        vec![],
        vec![],
        mindcore_spoke::entry::batch::GateAnswer::Decided,
    )
    .unwrap_ok("receipt");
    let wire: Value = serde_json::to_value(&receipt).expect("json");
    assert_eq!(wire["family"], "memory");
    assert_eq!(wire["mode"], "sequential");
    assert_eq!(wire["state"], "committed");
}

mod facts {
    use super::*;

    use std::sync::Arc;

    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_spoke::entry::batch::{facts, BatchIdentity, FactItem};
    use mindcore_spoke::entry::split::SplitKnowledgePort;
    use mindcore_spoke::entry::TenantRepos;
    use mindcore_spoke::MindKnowledgePort;
    use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
    use mindcore_sqlite::{bind_caller, RoutedKnowledgeStore, TenantAuthorities, TenantDb};
    use spoke_operations::{ScopedKnowledgePort, SpokeReject};
    use spoke_schemas::{KnowledgeEntry, Scope};
    use sqlx::SqlitePool;
    use tempfile::TempDir;

    const MIND: &str = "spc_batch_facts";
    const TENANT: &str = "acme";
    const PRINCIPAL: &str = "p_batch";
    const SESSION: &str = "1733020800000000000-1";

    struct Fixture {
        _dir: TempDir,
        db: Arc<TenantDb>,
        pool: SqlitePool,
        port: MindKnowledgePort,
    }

    async fn open() -> Fixture {
        let dir = TempDir::new().expect("temporary directory");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("authority")).await,
            "authority root",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "tenant");
        let mut transaction = db.pool.begin().await.expect("begin");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut transaction,
                &CreateMind {
                    mind_id: Some(MindId::new(MIND)),
                    display_name: None,
                    owner: CallerId::new(PRINCIPAL),
                },
            )
            .await,
            "the Mind",
        );
        transaction.commit().await.expect("commit");
        seed_grant(&db.pool, &["knowledge_read", "knowledge_write"]).await;
        let legacy = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy.clone(),
            Arc::clone(&repos),
        ));
        let store: Arc<dyn ScopedKnowledgePort + Send + Sync> = split;
        let port = MindKnowledgePort::new(
            Arc::clone(&authorities),
            repos,
            store,
            legacy,
        );
        Fixture {
            _dir: dir,
            pool: db.pool.clone(),
            db,
            port,
        }
    }

    async fn seed_grant(pool: &SqlitePool, capabilities: &[&str]) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
        )
        .bind(format!("grt_{PRINCIPAL}"))
        .bind(MIND)
        .bind(PRINCIPAL)
        .bind(serde_json::to_string(capabilities).expect("capabilities"))
        .bind("2026-12-03T00:00:00.000Z")
        .execute(pool)
        .await
        .expect("the grant");
    }

    fn scope() -> Scope {
        let mut scope: Scope =
            serde_json::from_value(serde_json::json!({ "scope_id": MIND })).expect("scope");
        bind_caller(&mut scope, PRINCIPAL, TENANT, SESSION);
        scope
    }

    fn fact(entry_id: &str, summary: &str, anchored: bool) -> KnowledgeEntry {
        let anchor = if anchored {
            serde_json::json!({ "mindcore": {} })
        } else {
            serde_json::json!({})
        };
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "fact",
            "canonical_name": format!("{entry_id} name"),
            "status": "confirmed",
            "body": { "summary": summary },
            "extensions": {},
            "source_anchor": {
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": anchor,
            },
        }))
        .expect("fact")
    }

    fn identity(batch_id: &str) -> BatchIdentity {
        BatchIdentity {
            batch_id: batch_id.to_owned(),
            family: Family::Facts,
            correction_round: 0,
        }
    }

    fn item(id: &str, summary: &str, anchored: bool) -> FactItem {
        FactItem {
            item_id: id.to_owned(),
            entry: fact(&format!("spec.fact_{id}"), summary, anchored),
            base: None,
        }
    }

    async fn revisions(fixture: &Fixture, ids: &[&str]) -> Vec<i64> {
        let mut revisions = Vec::new();
        for id in ids {
            let revision: i64 = sqlx::query_scalar(
                "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
            )
            .bind(knowledge_collection_of(&MindId::new(MIND)))
            .bind(id)
            .fetch_one(&fixture.pool)
            .await
            .expect("the stored revision");
            revisions.push(revision);
        }
        revisions
    }

    fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(value) => panic!("{context}: accepted with {value:?}"),
        }
    }

    #[tokio::test]
    async fn three_creates_commit_under_one_identity_in_declared_order() {
        let fixture = open().await;
        let items = vec![
            item("f1", "one", true),
            item("f2", "two", true),
            item("f3", "three", true),
        ];
        let receipt = expect_ok(
            facts(&fixture.port, &fixture.db, PRINCIPAL, &scope(), &identity("flush-facts-create"), &items)
                .await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Committed);
        assert_eq!(receipt.mode, Mode::Sequential);
        assert_eq!(receipt.n, 3);
        assert_eq!(receipt.committed.len(), 3);
        assert!(receipt.incomplete.is_empty() && receipt.skipped.is_empty());
        let positions: Vec<usize> = receipt.committed.iter().map(|item| item.position).collect();
        assert_eq!(positions, [0, 1, 2]);
        for (index, entry_id) in ["spec.fact_f1", "spec.fact_f2", "spec.fact_f3"]
            .iter()
            .enumerate()
        {
            match &receipt.committed[index].identity {
                mindcore_spoke::entry::batch::CommittedIdentity::Fact {
                    entry_id: stored,
                    revision,
                    ..
                } => {
                    assert_eq!(stored, entry_id);
                    assert_eq!(*revision, 1);
                }
                other => panic!("unexpected identity {other:?}"),
            }
        }
        assert_eq!(
            revisions(&fixture, &["spec.fact_f1", "spec.fact_f2", "spec.fact_f3"]).await,
            [1, 1, 1]
        );
    }

    #[tokio::test]
    async fn an_anchorless_item_is_attempted_alone_and_reported() {
        let fixture = open().await;
        let items = vec![
            item("f1", "one", true),
            item("f2", "two", false),
            item("f3", "three", true),
        ];
        let receipt = expect_ok(
            facts(&fixture.port, &fixture.db, PRINCIPAL, &scope(), &identity("flush-facts-anchor"), &items)
                .await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        let refused = &receipt.incomplete[0];
        assert_eq!(refused.position, 1, "declared order");
        assert_eq!(refused.retry, mindcore_spoke::entry::batch::Retry::Alone);
        assert_eq!(refused.code.as_deref(), Some("INVALID_INPUT"));
        assert_eq!(
            revisions(&fixture, &["spec.fact_f1", "spec.fact_f3"]).await,
            [1, 1]
        );

        // A replay answers 1 and 3 from their rows and resubmits 2 alone.
        let replay = expect_ok(
            facts(&fixture.port, &fixture.db, PRINCIPAL, &scope(), &identity("flush-facts-conflict"), &items)
                .await,
            "the replay",
        );
        assert_eq!(replay.incomplete.len(), 1);
        assert_eq!(replay.incomplete[0].position, 1);
        assert_eq!(
            revisions(&fixture, &["spec.fact_f1", "spec.fact_f3"]).await,
            [1, 1],
            "settled items are never re-executed"
        );
    }

    #[tokio::test]
    async fn the_same_identity_with_different_bytes_writes_nothing() {
        let fixture = open().await;
        let items = vec![item("f1", "one", true), item("f2", "two", true)];
        expect_ok(
            facts(&fixture.port, &fixture.db, PRINCIPAL, &scope(), &identity("flush"), &items)
                .await,
            "the batch",
        );
        let mut changed = items.clone();
        changed[1].entry.body.summary = Some("different".to_owned());
        let reject = expect_reject(
            facts(
                &fixture.port,
                &fixture.db,
                PRINCIPAL,
                &scope(),
                &identity("flush"),
                &changed,
            )
            .await,
            "the conflicting batch",
        );
        assert_eq!(
            (reject.code, reason(&reject)),
            (
                spoke_operations::SpokeRejectCode::IdempotencyConflict,
                Some("REQUEST_DIGEST_MISMATCH")
            ),
            "{reject:?}"
        );
        assert_eq!(
            revisions(&fixture, &["spec.fact_f1", "spec.fact_f2"]).await,
            [1, 1],
            "nothing was written"
        );
    }
}
