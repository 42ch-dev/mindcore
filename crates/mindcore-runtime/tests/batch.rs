//! The product batch contract (`2026-12-02-batch-production-and-capability-degrade.md`): one
//! identity per family, one receipt, and the four additive entry points driven end to end.
//!
//! The fixtures use the real tenant authority, the real bare repository and the real write
//! boundaries, so a case pins durable state rather than a decision table.

use mindcore_runtime::spoke::entry::batch::{
    item_list_digest, validate_identity, validate_items, BatchIdentity, BatchReceipt, BatchState,
    Family, ListItem, Mode, BATCH_IDENTITY_INVALID,
};
use mindcore_runtime::spoke::ScopedKnowledgeBoundary;
use serde_json::Value;
use spoke_operations::{SpokeReject, SpokeResult};
use sqlx::Connection as _;

/// The explicit runtime-free services a fixture composes: inline work, no thread.
fn bare_services() -> &'static mindcore_spi::HostServices {
    static SERVICES: std::sync::LazyLock<mindcore_spi::HostServices> =
        std::sync::LazyLock::new(mindcore_spi::HostServices::single_threaded);
    &SERVICES
}

fn bare_caps() -> mindcore_spi::MindCapabilities<'static> {
    mindcore_spi::MindCapabilities {
        embedder: None,
        reasoner: None,
        router: None,
        policy_hook: None,
        prompt_extensions: &[],
        services: bare_services(),
        judge: None,
    }
}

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
            mindcore_runtime::spoke::entry::batch::CommittedItem {
                position: 1,
                item_id: "b".to_owned(),
                identity: mindcore_runtime::spoke::entry::batch::CommittedIdentity::Fact {
                    collection: "mind:m".to_owned(),
                    entry_id: "b".to_owned(),
                    revision: 1,
                },
            },
            mindcore_runtime::spoke::entry::batch::CommittedItem {
                position: 0,
                item_id: "a".to_owned(),
                identity: mindcore_runtime::spoke::entry::batch::CommittedIdentity::Fact {
                    collection: "mind:m".to_owned(),
                    entry_id: "a".to_owned(),
                    revision: 1,
                },
            },
        ],
        vec![],
        vec![],
        mindcore_runtime::spoke::entry::batch::GateAnswer::Decided,
    )
    .unwrap_ok("receipt");
    assert_eq!(committed.state, BatchState::Committed);
    assert_eq!(committed.committed[0].position, 0, "declared order");

    let incomplete = BatchReceipt::derive(
        &batch,
        Mode::Sequential,
        2,
        digest.clone(),
        vec![mindcore_runtime::spoke::entry::batch::CommittedItem {
            position: 0,
            item_id: "a".to_owned(),
            identity: mindcore_runtime::spoke::entry::batch::CommittedIdentity::Fact {
                collection: "mind:m".to_owned(),
                entry_id: "a".to_owned(),
                revision: 1,
            },
        }],
        vec![mindcore_runtime::spoke::entry::batch::RefusedItem {
            position: 1,
            item_id: "b".to_owned(),
            code: Some("SOURCE_ANCHOR_REQUIRED".to_owned()),
            reason: "anchor".to_owned(),
            retry: mindcore_runtime::spoke::entry::batch::Retry::Alone,
        }],
        vec![],
        mindcore_runtime::spoke::entry::batch::GateAnswer::Decided,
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
        mindcore_runtime::spoke::entry::batch::GateAnswer::Decided,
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
            mindcore_runtime::spoke::entry::batch::GateAnswer::InFlight,
            BatchState::InFlight,
        ),
        (
            mindcore_runtime::spoke::entry::batch::GateAnswer::Unknown,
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
        mindcore_runtime::spoke::entry::batch::GateAnswer::Decided,
    )
    .unwrap_ok("receipt");
    let wire: Value = serde_json::to_value(&receipt).expect("json");
    assert_eq!(wire["family"], "memory");
    assert_eq!(wire["mode"], "sequential");
    assert_eq!(wire["state"], "committed");
}

#[test]
fn backfill_coverage_reports_the_four_states_and_grants_nothing() {
    use mindcore_runtime::spoke::entry::batch::{
        backfill_coverage, BackfillCoverage, CommittedIdentity, CommittedItem, GateAnswer,
        RefusedItem, Retry,
    };

    // One receipt per declared list: `produced` items committed, the rest refused with a code, so
    // the receipt partitions `n` the way a real batch does.
    let receipt = |n: usize, produced: usize| {
        let batch = identity("coverage", Family::Facts, 0);
        let committed: Vec<CommittedItem> = (0..produced)
            .map(|index| CommittedItem {
                position: index,
                item_id: format!("i-{index}"),
                identity: CommittedIdentity::Fact {
                    collection: "c".to_owned(),
                    entry_id: format!("e-{index}"),
                    revision: 1,
                },
            })
            .collect();
        let incomplete: Vec<RefusedItem> = (produced..n)
            .map(|index| RefusedItem {
                position: index,
                item_id: format!("i-{index}"),
                code: Some(BATCH_IDENTITY_INVALID.to_owned()),
                reason: "refused".to_owned(),
                retry: Retry::Alone,
            })
            .collect();
        BatchReceipt::derive(
            &batch,
            Mode::Sequential,
            n,
            "0".repeat(64),
            committed,
            incomplete,
            vec![],
            GateAnswer::Decided,
        )
        .unwrap_ok("receipt")
    };
    // Nothing intended, and nothing produced though items were declared and refused.
    assert_eq!(backfill_coverage([], &[]), BackfillCoverage::None);
    assert_eq!(
        backfill_coverage([("specs", &[receipt(3, 0)][..])], &["specs"]),
        BackfillCoverage::None
    );
    // Every declared item produced.
    assert_eq!(
        backfill_coverage(
            [
                ("specs", &[receipt(3, 3)][..]),
                ("knowledge", &[receipt(2, 2)][..])
            ],
            &["specs"],
        ),
        BackfillCoverage::Complete
    );
    // The hot classes done, the rest lagging: the hot state, not a partial share.
    assert_eq!(
        backfill_coverage(
            [
                ("specs", &[receipt(3, 3)][..]),
                ("knowledge", &[receipt(4, 1)][..])
            ],
            &["specs"],
        ),
        BackfillCoverage::Tier1Hot
    );
    // A hot class with no declared item is not covered progress: the share is reported instead.
    assert_eq!(
        backfill_coverage([("knowledge", &[receipt(4, 1)][..])], &["specs"]),
        BackfillCoverage::Partial(0.25)
    );
    // Skipped and incomplete items are declared, not produced.
    assert_eq!(
        backfill_coverage([("specs", &[receipt(4, 4), receipt(4, 0)][..])], &[]),
        BackfillCoverage::Partial(0.5)
    );
    // The metric is a pure function of receipts: no autonomy level, gate or permission exists on
    // the value to grant.
}

#[test]
fn the_declared_digest_is_replay_equal_over_the_declared_items() {
    use mindcore_runtime::spoke::entry::batch::{documents_declared_digest, DocumentItem};
    use spoke_schemas::KnowledgeEntry;

    // The digest a producer records for its declared set (BPD "Replay equality"): one pipeline
    // over the canonical bytes in declared order. The `bucket-100` row that compares it with the
    // Stage 1 fixture producer's own load stays open until that producer exists; this pins the
    // product side of the comparison.
    fn declared_item(
        collection: &'static str,
        entry_id: &str,
        body: &str,
        base: Option<u64>,
    ) -> DocumentItem<'static> {
        let bytes: Vec<u8> = format!(
            "---\ncanonical_path: {collection}/{entry_id}\nsummary: Test\n---\n\n\
             # Test\n\n## rule {{#rule kind=note}}\n\n{body}\n"
        )
        .into_bytes();
        let entry: KnowledgeEntry = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "spec",
            "canonical_name": format!("{entry_id} name"),
            "status": "confirmed",
            "body": {},
            "extensions": {},
        }))
        .expect("entry");
        DocumentItem {
            item_id: entry_id.to_owned(),
            entry,
            collection: Some(collection),
            base,
            bytes: Some(bytes),
        }
    }
    let batch = identity("bucket-100", Family::Documents, 0);
    // The four bucket collections, in the manifest's declared order.
    let manifest = [
        ("adr", "architecture/batch", "adr bytes"),
        ("derived", "d-0001", "derived bytes"),
        ("knowledge", "00-intro", "knowledge bytes"),
        ("specs", "architecture/batch", "spec bytes"),
    ];
    let loaded: Vec<DocumentItem> = manifest
        .iter()
        .map(|(collection, entry_id, body)| declared_item(collection, entry_id, body, None))
        .collect();
    let recorded = documents_declared_digest(&batch, &loaded).unwrap_ok("declared digest");
    // The same declared list answers the same digest on every load.
    assert_eq!(
        documents_declared_digest(&batch, &loaded).unwrap_ok("replayed digest"),
        recorded
    );
    // The digest names the canonical bytes.
    let mut altered = loaded.clone();
    altered[0].bytes = Some(b"changed bytes".to_vec());
    assert_ne!(
        documents_declared_digest(&batch, &altered).unwrap_ok("altered digest"),
        recorded
    );
    // It names the declared order.
    let mut reordered = loaded.clone();
    reordered.swap(0, 3);
    assert_ne!(
        documents_declared_digest(&batch, &reordered).unwrap_ok("reordered digest"),
        recorded
    );
    // It names the target and the caller's fence.
    let mut retargeted = loaded.clone();
    retargeted[2].collection = Some("docs");
    assert_ne!(
        documents_declared_digest(&batch, &retargeted).unwrap_ok("retargeted digest"),
        recorded
    );
    let mut rebased = loaded.clone();
    rebased[1].base = Some(1);
    assert_ne!(
        documents_declared_digest(&batch, &rebased).unwrap_ok("rebased digest"),
        recorded
    );
    // And the correction round is part of the identity: a corrected set is a new digest.
    assert_ne!(
        documents_declared_digest(&identity("bucket-100", Family::Documents, 1), &loaded)
            .unwrap_ok("corrected digest"),
        recorded
    );
    // Another family has no declared document list.
    match documents_declared_digest(&identity("bucket-100", Family::Memory, 0), &loaded) {
        SpokeResult::Reject(reject) => assert_eq!(reason(&reject), Some(BATCH_IDENTITY_INVALID)),
        SpokeResult::Ok(_) => panic!("another family answered a document digest"),
    }
}

mod facts {
    use super::*;

    use std::sync::Arc;

    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_runtime::spoke::entry::batch::{facts, BatchIdentity, FactItem};
    use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
    use mindcore_runtime::spoke::entry::TenantRepos;
    use mindcore_runtime::spoke::MindKnowledgePort;
    use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
    use mindcore_sqlite::ConnectionHandle;
    use mindcore_sqlite::{bind_caller, RoutedKnowledgeStore, TenantAuthorities};
    use spoke_operations::SpokeReject;
    use spoke_schemas::{KnowledgeEntry, Scope};
    use tempfile::TempDir;

    const MIND: &str = "spc_batch_facts";
    const TENANT: &str = "acme";
    const PRINCIPAL: &str = "p_batch";
    const SESSION: &str = "1733020800000000000-1";

    struct Fixture {
        _dir: TempDir,
        connection: ConnectionHandle,
        port: MindKnowledgePort,
    }

    async fn open() -> Fixture {
        let dir = TempDir::new().expect("temporary directory");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("authority")).await,
            "authority root",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "tenant");
        let mut lease = db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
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
        drop(lease);
        seed_grant(&db.connection, &["knowledge_read", "knowledge_write"]).await;
        let legacy = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy.clone(),
            Arc::clone(&repos),
        ));
        let store: Arc<dyn ScopedKnowledgeBoundary> = split;
        let port = MindKnowledgePort::new(Arc::clone(&authorities), repos, store, legacy);
        Fixture {
            _dir: dir,
            connection: db.connection.clone(),
            port,
        }
    }

    async fn seed_grant(connection: &ConnectionHandle, capabilities: &[&str]) {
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
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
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
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the stored revision");
            revisions.push(revision);
        }
        revisions
    }

    fn scope_as(principal: &str) -> Scope {
        let mut scope: Scope =
            serde_json::from_value(serde_json::json!({ "scope_id": MIND })).expect("scope");
        bind_caller(&mut scope, principal, TENANT, SESSION);
        scope
    }

    async fn grant_for(connection: &ConnectionHandle, principal: &str) {
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES (?, ?, NULL, ?, '[\"knowledge_read\", \"knowledge_write\"]', '[]', 0, NULL, \
                     NULL, 1, '2026-12-03T00:00:00.000Z')",
        )
        .bind(format!("grt_{principal}"))
        .bind(MIND)
        .bind(principal)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("grant");
    }

    fn fact_as(entry_id: &str, summary: &str) -> KnowledgeEntry {
        fact(entry_id, summary, true)
    }

    fn item_with(entry_id: &str, summary: &str, base: Option<u64>) -> FactItem {
        FactItem {
            item_id: entry_id.to_owned(),
            entry: fact_as(entry_id, summary),
            base,
        }
    }

    #[tokio::test]
    async fn an_empty_facts_batch_is_refused() {
        let fixture = open().await;
        let reject = expect_reject(
            facts(&fixture.port, &scope(), &identity("facts-empty"), &[]).await,
            "the empty batch",
        );
        assert_eq!(reject.code, spoke_operations::SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&reject), Some("BATCH_EMPTY"));
    }

    #[tokio::test]
    async fn a_correction_round_is_a_new_identity_and_the_old_one_still_conflicts() {
        let fixture = open().await;
        let base = identity("facts-correction");
        let first = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &base,
                &[item("a", "one", true), item("b", "one", true)],
            )
            .await,
            "round 0",
        );
        assert_eq!(first.state, BatchState::Committed);
        assert_eq!(first.correction_round, 0);
        // The correction is a new identity: the caller's token with the next round and the
        // corrected bytes, never a retry under the old one.
        let corrected = BatchIdentity {
            batch_id: "facts-correction".to_owned(),
            family: Family::Facts,
            correction_round: 1,
        };
        let second = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &corrected,
                &[item_with("spec.fact_b", "corrected", Some(1))],
            )
            .await,
            "round 1",
        );
        assert_eq!(second.state, BatchState::Committed);
        assert_eq!(second.correction_round, 1);
        // The rounds keep separate journal rows under one batch id.
        let rounds: Vec<i64> = sqlx::query_scalar(
            "SELECT DISTINCT correction_round FROM batch_items \
             WHERE batch_id = ? ORDER BY correction_round",
        )
        .bind("facts-correction")
        .fetch_all(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the journal rows");
        assert_eq!(rounds, [0, 1]);
        // The predecessor's identity with the corrected bytes is a conflict: the same
        // identity never names two byte sequences.
        let conflicting = vec![
            item("a", "one", true),
            item_with("spec.fact_b", "corrected", Some(1)),
        ];
        let reject = expect_reject(
            facts(&fixture.port, &scope(), &base, &conflicting).await,
            "round 0 with new bytes",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        // And the round-0 replay, original bytes, still answers the original receipt.
        let replay = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &base,
                &[item("a", "one", true), item("b", "one", true)],
            )
            .await,
            "round 0 replay",
        );
        assert_eq!(replay, first);
        assert_eq!(revisions(&fixture, &["spec.fact_b"]).await, [2]);
    }

    #[tokio::test]
    async fn an_update_commits_at_the_next_revision() {
        let fixture = open().await;
        let created = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &identity("facts-create"),
                &[item_with("spec.fact_a", "one", None)],
            )
            .await,
            "the create",
        );
        assert_eq!(created.committed.len(), 1);
        let updated = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &identity("facts-update"),
                &[item_with("spec.fact_a", "two", Some(1))],
            )
            .await,
            "the update",
        );
        assert_eq!(updated.state, BatchState::Committed, "{updated:?}");
        match &updated.committed[0].identity {
            mindcore_runtime::spoke::entry::batch::CommittedIdentity::Fact { revision, .. } => {
                assert_eq!(*revision, 2)
            }
            other => panic!("unexpected identity {other:?}"),
        }
        assert_eq!(
            revisions(&fixture, &["spec.fact_a"]).await,
            [2],
            "the update advanced the row"
        );
    }

    #[tokio::test]
    async fn a_changed_base_with_the_same_content_conflicts() {
        let fixture = open().await;
        expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &identity("facts-base"),
                &[item_with("spec.fact_a", "one", None)],
            )
            .await,
            "the create",
        );
        let reject = expect_reject(
            facts(
                &fixture.port,
                &scope(),
                &identity("facts-base"),
                &[item_with("spec.fact_a", "one", Some(1))],
            )
            .await,
            "the changed base",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some("REQUEST_DIGEST_MISMATCH"));
        assert_eq!(revisions(&fixture, &["spec.fact_a"]).await, [1]);
    }

    #[tokio::test]
    async fn another_principal_never_reads_this_journals_rows() {
        let fixture = open().await;
        grant_for(&fixture.connection, "p_other").await;
        let first = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &identity("shared"),
                &[item_with("spec.fact_a", "one", None)],
            )
            .await,
            "the first principal",
        );
        assert_eq!(first.committed.len(), 1);
        let other = expect_ok(
            facts(
                &fixture.port,
                &scope_as("p_other"),
                &identity("shared"),
                &[item_with("spec.fact_b", "two", None)],
            )
            .await,
            "the second principal",
        );
        // The second principal answers its own item, never the first principal's receipt.
        match &other.committed[0].identity {
            mindcore_runtime::spoke::entry::batch::CommittedIdentity::Fact { entry_id, .. } => {
                assert_eq!(entry_id, "spec.fact_b")
            }
            other => panic!("unexpected identity {other:?}"),
        }
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM batch_items WHERE batch_id = 'shared'")
                .fetch_one(
                    &mut *fixture
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("rows");
        assert_eq!(rows, 2, "each principal has its own journal row");
    }

    #[tokio::test]
    async fn a_batch_journals_only_on_the_ports_own_authority() {
        // Two roots with identical tenant, Mind and principal names: the journal and the Fact
        // must follow the port that admitted the batch, not a caller-passed handle.
        let a = open().await;
        let b = open().await;
        let receipt = expect_ok(
            facts(
                &a.port,
                &scope(),
                &identity("roots"),
                &[item_with("spec.fact_a", "one", None)],
            )
            .await,
            "the batch on root A",
        );
        assert_eq!(receipt.committed.len(), 1);
        let a_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM batch_items WHERE batch_id = 'roots'")
                .fetch_one(
                    &mut *a
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("A rows");
        let b_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM batch_items WHERE batch_id = 'roots'")
                .fetch_one(
                    &mut *b
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("B rows");
        assert_eq!(a_rows, 1);
        assert_eq!(b_rows, 0, "root B's journal must be untouched");
        let a_fact: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.fact_a'",
        )
        .bind(knowledge_collection_of(&MindId::new(MIND)))
        .fetch_optional(&mut *a.connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("A fact");
        let b_fact: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.fact_a'",
        )
        .bind(knowledge_collection_of(&MindId::new(MIND)))
        .fetch_optional(&mut *b.connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("B fact");
        assert_eq!(a_fact, Some(1));
        assert_eq!(b_fact, None, "root B holds no row from this batch");
        // The same identity through the other root is a new batch there, never A's receipt.
        let other = expect_ok(
            facts(
                &b.port,
                &scope(),
                &identity("roots"),
                &[item_with("spec.fact_a", "one", None)],
            )
            .await,
            "the batch on root B",
        );
        assert_eq!(other.committed.len(), 1);
        assert_eq!(
            other.item_list_digest, receipt.item_list_digest,
            "the same declared list is the same digest"
        );
    }

    #[tokio::test]
    async fn a_revoked_grant_does_not_answer_an_old_receipt() {
        let fixture = open().await;
        let batch = identity("facts-revoked");
        let items = vec![item_with("spec.fact_a", "one", None)];
        expect_ok(
            facts(&fixture.port, &scope(), &batch, &items).await,
            "the batch",
        );
        sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-03T00:00:00.000Z'")
            .execute(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("revoke");
        let reject = expect_reject(
            facts(&fixture.port, &scope(), &batch, &items).await,
            "the revoked replay",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::NotAuthorized
        );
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
            facts(
                &fixture.port,
                &scope(),
                &identity("flush-facts-create"),
                &items,
            )
            .await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Committed, "{receipt:?}");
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
                mindcore_runtime::spoke::entry::batch::CommittedIdentity::Fact {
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
            facts(
                &fixture.port,
                &scope(),
                &identity("flush-facts-anchor"),
                &items,
            )
            .await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        let refused = &receipt.incomplete[0];
        assert_eq!(refused.position, 1, "declared order");
        assert_eq!(
            refused.retry,
            mindcore_runtime::spoke::entry::batch::Retry::Alone
        );
        assert_eq!(refused.code.as_deref(), Some("INVALID_INPUT"));
        assert_eq!(
            revisions(&fixture, &["spec.fact_f1", "spec.fact_f3"]).await,
            [1, 1]
        );

        // A replay answers 1 and 3 from their rows and resubmits 2 alone.
        let replay = expect_ok(
            facts(
                &fixture.port,
                &scope(),
                &identity("flush-facts-anchor"),
                &items,
            )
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
            facts(&fixture.port, &scope(), &identity("flush"), &items).await,
            "the batch",
        );
        let mut changed = items.clone();
        changed[1].entry.body.summary = Some("different".to_owned());
        let reject = expect_reject(
            facts(&fixture.port, &scope(), &identity("flush"), &changed).await,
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

mod documents {
    use super::*;

    use std::sync::Arc;

    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_runtime::spoke::entry::batch::{
        documents, documents_declared_digest, documents_fallback, BatchIdentity, BatchRequirement,
        CommittedIdentity, DocumentItem, Retry, ATOMIC_CAPABILITY, BATCH_CAPABILITY,
        BATCH_IN_FLIGHT, BATCH_MECHANISM_MISMATCH,
    };
    use mindcore_runtime::spoke::entry::intent::REQUEST_DIGEST_MISMATCH;
    use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
    use mindcore_runtime::spoke::entry::TenantRepos;
    use mindcore_spi::DocumentStore;
    use mindcore_sqlite::minds::CreateMind;
    use mindcore_sqlite::ConnectionHandle;
    use mindcore_sqlite::{bind_caller, RoutedKnowledgeStore, TenantAuthorities};
    use spoke_operations::ScopedKnowledgePort;
    use spoke_schemas::{KnowledgeEntry, Scope};
    use tempfile::TempDir;

    const MIND: &str = "spc_batch_docs";
    const TENANT: &str = "acme";
    const PRINCIPAL: &str = "p_docs";
    const SESSION: &str = "1733020800000000000-1";

    struct Fixture {
        _dir: TempDir,
        connection: ConnectionHandle,
        split: Arc<SplitKnowledgePort>,
        repos: Arc<TenantRepos>,
        repo_path: std::path::PathBuf,
    }

    async fn open() -> Fixture {
        let dir = TempDir::new().expect("temporary directory");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("authority")).await,
            "authority root",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "tenant");
        let mut lease = db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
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
        drop(lease);
        seed_grant(&db.connection, &["knowledge_read", "knowledge_write"]).await;
        expect_ok(
            mindcore_sqlite::entry::activate(&db.connection).await,
            "activation",
        );
        let legacy: Arc<dyn ScopedKnowledgeBoundary> =
            Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy,
            Arc::clone(&repos),
        ));
        Fixture {
            _dir: dir,
            repo_path: db.repo_path.clone(),
            connection: db.connection.clone(),
            split,
            repos,
        }
    }

    async fn seed_grant(connection: &ConnectionHandle, capabilities: &[&str]) {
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
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the grant");
    }

    fn scope() -> Scope {
        let mut scope: Scope =
            serde_json::from_value(serde_json::json!({ "scope_id": MIND })).expect("scope");
        bind_caller(&mut scope, PRINCIPAL, TENANT, SESSION);
        scope
    }

    fn entry(entry_id: &str) -> KnowledgeEntry {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": entry_id,
            "entry_type": "spec",
            "canonical_name": format!("{entry_id} name"),
            "status": "confirmed",
            "body": {},
            "extensions": {},
        }))
        .expect("entry")
    }

    fn bytes(entry_id: &str, body: &str) -> Vec<u8> {
        format!(
            "---\ncanonical_path: docs/{entry_id}\nsummary: Test\n---\n\n# Test\n\n\
             ## rule {{#rule kind=note}}\n\n{body}\n"
        )
        .into_bytes()
    }

    fn identity(batch_id: &str) -> BatchIdentity {
        BatchIdentity {
            batch_id: batch_id.to_owned(),
            family: Family::Documents,
            correction_round: 0,
        }
    }

    fn item(entry_id: &str, body: &str) -> DocumentItem<'static> {
        DocumentItem {
            item_id: entry_id.trim_start_matches("spec.").to_owned(),
            entry: entry(entry_id),
            collection: None,
            base: None,
            bytes: Some(bytes(entry_id, body)),
        }
    }

    async fn revisions_of(fixture: &Fixture, entry_ids: &[&str]) -> Vec<u64> {
        let mut versions = Vec::with_capacity(entry_ids.len());
        for entry_id in entry_ids {
            versions.push(
                head(fixture, entry_id)
                    .await
                    .expect("a published document")
                    .version,
            );
        }
        versions
    }

    async fn intent_rows(fixture: &Fixture, request_id: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM write_intents WHERE principal_id = ? AND request_id = ?",
        )
        .bind(PRINCIPAL)
        .bind(request_id)
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the intent rows")
    }

    async fn head(
        fixture: &Fixture,
        entry_id: &str,
    ) -> Option<mindcore_spi::knowledge::DocumentHead> {
        let store = fixture.repos.for_tenant(TENANT).await;
        let store = match store {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => panic!("{reject:?}"),
        };
        let document = mindcore_spi::knowledge::DocumentRef {
            collection: format!("mind:{MIND}"),
            entry_id: entry_id.to_owned(),
        };
        store.head(&document).await.expect("head")
    }

    #[tokio::test]
    async fn three_documents_publish_through_one_gate_decision() {
        let fixture = open().await;
        let items = vec![
            item("spec.alpha", "one"),
            item("spec.beta", "two"),
            item("spec.gamma", "three"),
        ];
        let batch = identity("docs-one");
        let receipt = expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Committed);
        assert_eq!(receipt.mode, Mode::Gate);
        assert_eq!(receipt.committed.len(), 3);
        let positions: Vec<usize> = receipt.committed.iter().map(|item| item.position).collect();
        assert_eq!(positions, [0, 1, 2]);

        let request_id = batch.request_id(MIND, "").unwrap_ok("digest");
        assert_eq!(intent_rows(&fixture, &request_id).await, 1);
        let targets: String =
            sqlx::query_scalar("SELECT targets FROM write_intents WHERE request_id = ?")
                .bind(&request_id)
                .fetch_one(
                    &mut *fixture
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("the intent");
        let targets: Value = serde_json::from_str(&targets).expect("targets json");
        assert_eq!(targets.as_array().map(Vec::len), Some(3));
        for entry_id in ["spec.alpha", "spec.beta", "spec.gamma"] {
            assert!(head(&fixture, entry_id).await.is_some(), "{entry_id}");
        }
    }

    #[tokio::test]
    async fn a_replay_answers_from_the_gate_without_staging_again() {
        let fixture = open().await;
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let batch = identity("docs-replay");
        let first = expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the batch",
        );
        let second = expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the replay",
        );
        assert_eq!(first, second);
        let request_id = batch.request_id(MIND, "").unwrap_ok("digest");
        assert_eq!(intent_rows(&fixture, &request_id).await, 1);
    }

    #[tokio::test]
    async fn the_same_identity_with_different_bytes_writes_nothing() {
        let fixture = open().await;
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let batch = identity("docs-conflict");
        expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the batch",
        );
        let changed = vec![
            item("spec.alpha", "one"),
            item("spec.beta", "different bytes"),
        ];
        let reject = match documents(&fixture.split, &scope(), &batch, &changed, None).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the conflicting batch was accepted"),
        };
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some("REQUEST_DIGEST_MISMATCH"));
        let head = head(&fixture, "spec.beta").await.expect("head");
        assert_eq!(head.version, 1, "the head did not move");
    }

    fn encode(component: &str) -> String {
        component
            .bytes()
            .map(|byte| match byte {
                b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => char::from(byte).to_string(),
                other => format!("%{other:02X}"),
            })
            .collect()
    }

    /// Hold one document's head ref, the way a concurrent writer's lock does.
    fn lock_head(fixture: &Fixture, entry_id: &str) -> std::path::PathBuf {
        let lock = fixture.repo_path.join(format!(
            "refs/mindcore/docs/{}/{}/head.lock",
            encode(&format!("mind:{MIND}")),
            encode(entry_id)
        ));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");
        lock
    }

    #[tokio::test]
    async fn a_busy_target_answers_in_flight_and_settles_on_replay() {
        let fixture = open().await;
        // Open the tenant's repository first: the lock lives inside it, and a non-empty
        // directory cannot be initialized as a bare repository.
        expect_ok(fixture.repos.for_tenant(TENANT).await, "the store");
        let lock = lock_head(&fixture, "spec.beta");
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let batch = identity("docs-busy");
        let first = expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the batch",
        );
        assert_eq!(
            first.state,
            BatchState::InFlight,
            "a busy target leaves the batch decided and unsettled"
        );
        assert!(first.committed.is_empty() && first.incomplete.is_empty());
        std::fs::remove_file(&lock).expect("release the lock");
        let replay = expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the replay",
        );
        assert_eq!(replay.state, BatchState::Committed);
        assert_eq!(replay.committed.len(), 2);
    }

    #[tokio::test]
    async fn an_unpublished_item_has_a_single_item_retry_identity() {
        let fixture = open().await;
        expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &identity("docs-seed"),
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the seed",
        );
        // A single-item retry uses the item's own request id, never the batch's.
        let batch = identity("docs-retry");
        let batch_key = batch.request_id(MIND, "").unwrap_ok("digest");
        let item_key = batch.request_id(MIND, "alpha").unwrap_ok("digest");
        assert_ne!(batch_key, item_key);
        let mut retry = entry("spec.alpha");
        retry.extensions = serde_json::from_value(serde_json::json!({
            "mindcore": {
                "request_id": item_key,
                "document": String::from_utf8(bytes("spec.alpha", "retried")).expect("bytes"),
            }
        }))
        .expect("extensions");
        let updated = expect_ok(
            fixture
                .split
                .put_scoped_knowledge_entry(&scope(), retry, Some(1))
                .await,
            "the retry",
        );
        assert_eq!(updated.revision, Some(2));
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 2);
    }

    /// One declaration reports one request digest: the same list answers the same digest on a
    /// replay, and a different declared order is a different operation under the same identity.
    #[tokio::test]
    async fn the_batch_reports_one_request_digest_per_declaration() {
        use mindcore_runtime::spoke::entry::batch::documents_with_request_digest;

        let fixture = open().await;
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let batch = identity("docs-digest");
        let (receipt, bound) =
            match documents_with_request_digest(&fixture.split, &scope(), &batch, &items, None)
                .await
            {
                SpokeResult::Ok(bound) => bound,
                SpokeResult::Reject(reject) => panic!("the batch: {reject:?}"),
            };
        assert_eq!(receipt.state, BatchState::Committed);
        assert_eq!(bound.len(), 64, "a request digest is 64 hex characters");

        let (replayed, replayed_digest) =
            match documents_with_request_digest(&fixture.split, &scope(), &batch, &items, None)
                .await
            {
                SpokeResult::Ok(bound) => bound,
                SpokeResult::Reject(reject) => panic!("the replay: {reject:?}"),
            };
        assert_eq!(
            replayed.state,
            BatchState::Committed,
            "the replay answers the journaled receipt"
        );
        assert_eq!(
            replayed_digest, bound,
            "a replay reports the digest the declaration bound"
        );

        // Reordering the same items is a different operation digest, so the declared order is part
        // of the identity a receipt is written under: the declaration refuses it and writes nothing.
        let reordered = vec![item("spec.beta", "two"), item("spec.alpha", "one")];
        let reject =
            match documents_with_request_digest(&fixture.split, &scope(), &batch, &reordered, None)
                .await
            {
                SpokeResult::Reject(reject) => reject,
                SpokeResult::Ok(_) => panic!("the reordered batch answered the old receipt"),
            };
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some("REQUEST_DIGEST_MISMATCH"));
    }

    /// The gate's own admission verdict: the call that published is fresh, and the identical resend
    /// that answers the retained terminal receipt is a replay. The legacy tuple entry point keeps
    /// answering the same receipt and digest.
    #[tokio::test]
    async fn the_batch_reports_whether_the_gate_published_or_replayed() {
        use mindcore_runtime::spoke::entry::batch::{
            documents_with_admission, documents_with_request_digest,
        };

        let fixture = open().await;
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let batch = identity("docs-admission");
        let (fresh, fresh_digest, replayed) =
            match documents_with_admission(&fixture.split, &scope(), &batch, &items, None).await {
                SpokeResult::Ok(bound) => bound,
                SpokeResult::Reject(reject) => panic!("the batch: {reject:?}"),
            };
        assert_eq!(fresh.state, BatchState::Committed);
        assert!(!replayed, "the call that published is not a replay");

        let (replayed_receipt, replayed_digest, replayed_flag) =
            match documents_with_admission(&fixture.split, &scope(), &batch, &items, None).await {
                SpokeResult::Ok(bound) => bound,
                SpokeResult::Reject(reject) => panic!("the replay: {reject:?}"),
            };
        assert_eq!(replayed_receipt, fresh, "the retained receipt answers");
        assert_eq!(replayed_digest, fresh_digest);
        assert!(replayed_flag, "the identical resend is a replay");

        let (legacy, legacy_digest) =
            match documents_with_request_digest(&fixture.split, &scope(), &batch, &items, None)
                .await
            {
                SpokeResult::Ok(bound) => bound,
                SpokeResult::Reject(reject) => panic!("the legacy replay: {reject:?}"),
            };
        assert_eq!(legacy, fresh);
        assert_eq!(legacy_digest, fresh_digest);
    }

    #[tokio::test]
    async fn an_empty_documents_batch_is_refused() {
        let fixture = open().await;
        let reject =
            match documents(&fixture.split, &scope(), &identity("docs-empty"), &[], None).await {
                SpokeResult::Reject(reject) => reject,
                SpokeResult::Ok(_) => panic!("the empty batch was accepted"),
            };
        assert_eq!(reject.code, spoke_operations::SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&reject), Some("BATCH_EMPTY"));
    }

    #[tokio::test]
    async fn changed_dependencies_conflict_under_the_same_identity() {
        let fixture = open().await;
        let batch = identity("docs-deps");
        let items = vec![item("spec.alpha", "one")];
        expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the batch",
        );
        let dependencies = serde_json::json!([{
            "collection": format!("mind:{MIND}"),
            "entry_id": "spec.other",
            "version": 1
        }]);
        let reject = match documents(
            &fixture.split,
            &scope(),
            &batch,
            &items,
            Some(&dependencies),
        )
        .await
        {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the changed dependencies answered the old receipt"),
        };
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some("REQUEST_DIGEST_MISMATCH"));
        assert_eq!(
            head(&fixture, "spec.alpha").await.expect("head").version,
            1,
            "nothing moved"
        );
    }

    #[tokio::test]
    async fn a_duplicate_authority_create_refuses_the_whole_batch() {
        let fixture = open().await;
        // Seed one document through the batch path.
        expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &identity("docs-seed"),
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the seed",
        );
        // A second create over the occupied id with different bytes, beside a fresh target.
        let items = vec![item("spec.fresh", "new"), item("spec.alpha", "replacement")];
        let duplicate = identity("docs-duplicate");
        let reject = match documents(&fixture.split, &scope(), &duplicate, &items, None).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the duplicate create was accepted"),
        };
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::KnowledgeEntryAlreadyExists
        );
        assert!(
            head(&fixture, "spec.fresh").await.is_none(),
            "the batch published nothing"
        );
        let request_id = duplicate.request_id(MIND, "").unwrap_ok("digest");
        let state: String =
            sqlx::query_scalar("SELECT state FROM write_intents WHERE request_id = ?")
                .bind(&request_id)
                .fetch_one(
                    &mut *fixture
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("the refused intent");
        assert_eq!(state, "released", "the refusal released its reservation");
    }

    /// One item whose canonical path does not carry its entry id: the gate refuses it at
    /// validation, which is a total pre-decision refusal of the whole batch.
    fn mismatched_item(entry_id: &str) -> DocumentItem<'static> {
        let bytes: Vec<u8> = "---\ncanonical_path: docs/mismatch\nsummary: Test\n---\n\n# Test\n\n\
             ## rule {#rule kind=note}\n\nbody\n"
            .as_bytes()
            .to_vec();
        DocumentItem {
            item_id: entry_id.trim_start_matches("spec.").to_owned(),
            entry: entry(entry_id),
            collection: None,
            base: None,
            bytes: Some(bytes),
        }
    }

    #[tokio::test]
    async fn the_gate_refusal_stays_total_and_the_sequence_publishes_one() {
        let fixture = open().await;
        let items = vec![item("spec.alpha", "one"), mismatched_item("spec.beta")];
        // The gate run answers the refusal as the refusal it is: nothing publishes, no
        // receipt, and nothing downgrades the request on the caller's behalf.
        match documents(
            &fixture.split,
            &scope(),
            &identity("docs-strict"),
            &items,
            None,
        )
        .await
        {
            SpokeResult::Reject(_) => {}
            SpokeResult::Ok(_) => panic!("the strict refusal answered a receipt"),
        }
        assert!(
            head(&fixture, "spec.alpha").await.is_none(),
            "nothing published"
        );
        // The fallback is a separate entry point the caller takes itself; a sequence honours
        // weaker semantics and so publishes the valid item and reports the invalid one alone.
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("docs-loose"),
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the fallback",
        );
        assert_eq!(receipt.mode, Mode::Sequential);
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 1);
        assert_eq!(receipt.committed[0].item_id, "alpha");
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].item_id, "beta");
        assert_eq!(receipt.incomplete[0].retry, Retry::Alone);
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn the_fallback_matches_the_gate_item_for_item_on_admitted_items() {
        // Two fresh stores, one mechanism each: the equivalence claim is about per-item
        // outcomes on admitted items, and each store sees the batch exactly once.
        let sequential_fixture = open().await;
        let gate_fixture = open().await;
        let items = vec![
            item("spec.alpha", "one"),
            item("spec.beta", "two"),
            item("spec.gamma", "three"),
        ];
        let sequential = expect_ok(
            documents_fallback(
                &sequential_fixture.split,
                &scope(),
                &identity("equivalence-seq"),
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the fallback run",
        );
        let gate = expect_ok(
            documents(
                &gate_fixture.split,
                &scope(),
                &identity("equivalence-gate"),
                &items,
                None,
            )
            .await,
            "the gate run",
        );
        assert_eq!(gate.state, BatchState::Committed);
        assert_eq!(sequential.state, gate.state);
        // Matched outcome domain: same declared digest, same per-item identities. The commit
        // ids are each store's own; the published version and address are the item's.
        assert_eq!(sequential.item_list_digest, gate.item_list_digest);
        assert_eq!(sequential.n, gate.n);
        assert_eq!(sequential.committed.len(), gate.committed.len());
        for (sequential_item, gate_item) in sequential.committed.iter().zip(&gate.committed) {
            assert_eq!(sequential_item.position, gate_item.position);
            assert_eq!(sequential_item.item_id, gate_item.item_id);
            match (&sequential_item.identity, &gate_item.identity) {
                (
                    CommittedIdentity::Document {
                        collection: sequential_collection,
                        entry_id: sequential_entry,
                        version: sequential_version,
                        ..
                    },
                    CommittedIdentity::Document {
                        collection: gate_collection,
                        entry_id: gate_entry,
                        version: gate_version,
                        ..
                    },
                ) => {
                    assert_eq!(sequential_collection, gate_collection);
                    assert_eq!(sequential_entry, gate_entry);
                    assert_eq!(sequential_version, gate_version);
                }
                (one, other) => panic!("identity kinds differ: {one:?} vs {other:?}"),
            }
        }
    }

    #[tokio::test]
    async fn a_fallback_replay_never_rewrites_a_committed_item() {
        let fixture = open().await;
        let batch = identity("fallback-replay");
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let first = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the fallback",
        );
        assert_eq!(first.state, BatchState::Committed);
        let replay = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the replay",
        );
        assert_eq!(replay, first, "the replay answers the recorded outcomes");
        for entry_id in ["spec.alpha", "spec.beta"] {
            assert_eq!(head(&fixture, entry_id).await.expect("head").version, 1);
        }
        // Each item keeps exactly one intent: the replay is the decider's answer, not a
        // second write.
        for item_id in ["alpha", "beta"] {
            let request_id = batch.request_id(MIND, item_id).unwrap_ok("digest");
            assert_eq!(intent_rows(&fixture, &request_id).await, 1);
        }
    }

    #[tokio::test]
    async fn a_busy_sequence_item_is_refused_alone_and_never_in_flight() {
        let fixture = open().await;
        expect_ok(fixture.repos.for_tenant(TENANT).await, "the store");
        let lock = lock_head(&fixture, "spec.beta");
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("fallback-busy"),
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the fallback",
        );
        assert_eq!(receipt.mode, Mode::Sequential);
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 1);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].item_id, "beta");
        // A sequence has no decided-but-unsettled batch: the busy item is answered with the
        // store's own reason, retryable alone, and the receipt never says in_flight.
        assert!(
            receipt.incomplete[0].reason.contains("ref lock is busy"),
            "the store's own reason: {:?}",
            receipt.incomplete[0]
        );
        assert_eq!(receipt.incomplete[0].retry, Retry::Alone);
        std::fs::remove_file(&lock).expect("release the lock");
        let replay = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("fallback-busy"),
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the replay",
        );
        assert_eq!(replay.state, BatchState::Committed);
        assert_eq!(replay.committed.len(), 2);
    }

    #[tokio::test]
    async fn the_gate_run_and_the_declared_digest_pipeline_answer_one_digest() {
        let fixture = open().await;
        let batch = identity("docs-digest");
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let receipt = expect_ok(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the batch",
        );
        assert_eq!(
            receipt.item_list_digest,
            documents_declared_digest(&batch, &items).unwrap_ok("digest"),
            "the declared pipeline a producer records is the digest the receipt publishes"
        );
    }

    fn expect_refused<T: std::fmt::Debug>(
        result: SpokeResult<T>,
        context: &str,
    ) -> spoke_operations::SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(value) => panic!("{context}: accepted with {value:?}"),
        }
    }

    #[tokio::test]
    async fn a_changed_fence_is_a_changed_declaration() {
        let fixture = open().await;
        let batch = identity("fallback-deps");
        let items = vec![item("spec.alpha", "one")];
        expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the unfenced sequence",
        );
        // The fence is part of the declared operation, exactly as it is on the batch path: the
        // same identity under other preconditions is another declaration, not a silent replay.
        let dependencies = serde_json::json!([{
            "collection": format!("mind:{MIND}"),
            "entry_id": "spec.other",
            "version": 1
        }]);
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                Some(&dependencies),
                BatchRequirement::PerItem,
            )
            .await,
            "the fenced replay",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn a_strict_requirement_is_refused_before_any_write() {
        let fixture = open().await;
        let items = vec![item("spec.alpha", "one")];
        for (requirement, capability) in [
            (BatchRequirement::Atomic, ATOMIC_CAPABILITY),
            (BatchRequirement::TotalRefusal, BATCH_CAPABILITY),
        ] {
            // The degrade is explicit in both directions: the caller names what it requires, and a
            // requirement a sequence cannot honour is refused with the capability it needs — never
            // run under weaker semantics, and never written first.
            let reject = expect_refused(
                documents_fallback(
                    &fixture.split,
                    &scope(),
                    &identity("fallback-strict"),
                    &items,
                    None,
                    requirement,
                )
                .await,
                "the strict sequence",
            );
            assert_eq!(
                reject.code,
                spoke_operations::SpokeRejectCode::CapabilityPortMissing
            );
            assert_eq!(reason(&reject), Some(capability));
            assert!(
                head(&fixture, "spec.alpha").await.is_none(),
                "the strict refusal wrote nothing"
            );
        }
        let declared: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM batch_declarations \
             WHERE principal_id = ? AND scope_id = ? AND batch_id = ?",
        )
        .bind(PRINCIPAL)
        .bind(MIND)
        .bind("fallback-strict")
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the declarations");
        assert_eq!(declared, 0, "a strict refusal never pins the identity");
        // The same identity is still available to a PerItem run.
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("fallback-strict"),
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the same identity as PerItem",
        );
        assert_eq!(receipt.state, BatchState::Committed);
    }

    #[tokio::test]
    async fn a_non_document_item_is_refused_alone_and_the_sequence_continues() {
        let fixture = open().await;
        let mut non_document = item("spec.alpha", "one");
        non_document.item_id = "nondoc".to_owned();
        non_document.entry = serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "entry_id": "fact_legacy",
            "entry_type": "fact",
            "canonical_name": "a legacy fact",
            "status": "confirmed",
            "body": { "summary": "legacy" },
            "extensions": {},
        }))
        .expect("entry");
        let items = vec![
            item("spec.alpha", "one"),
            non_document,
            item("spec.gamma", "three"),
        ];
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("fallback-nondoc"),
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence",
        );
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].position, 1);
        assert_eq!(receipt.incomplete[0].reason, "DOCUMENT_ITEM_INVALID");
        assert_eq!(
            receipt.incomplete[0].retry,
            Retry::Never,
            "a non-document label is terminal, not retryable alone"
        );
        let legacy: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM knowledge_entries WHERE entry_id = 'fact_legacy'",
        )
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("legacy rows");
        assert_eq!(legacy, 0, "no legacy row was committed");
        assert!(head(&fixture, "spec.alpha").await.is_some());
        assert!(
            head(&fixture, "spec.gamma").await.is_some(),
            "the item after the refusal was still attempted"
        );
    }

    #[tokio::test]
    async fn present_but_empty_bytes_never_delete() {
        let fixture = open().await;
        // Seed one published document at version 1.
        expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &identity("empty-seed"),
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the seed",
        );
        let empty = DocumentItem {
            item_id: "alpha-empty".to_owned(),
            entry: entry("spec.alpha"),
            collection: None,
            base: Some(1),
            bytes: Some(Vec::new()),
        };
        let reject = expect_refused(
            documents(
                &fixture.split,
                &scope(),
                &identity("empty-gate"),
                std::slice::from_ref(&empty),
                None,
            )
            .await,
            "the gate over empty bytes",
        );
        assert_eq!(reason(&reject), Some("EMPTY_DOCUMENT"));
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("empty-sequence"),
                &[empty],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence over empty bytes",
        );
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].reason, "EMPTY_DOCUMENT");
        assert_eq!(
            head(&fixture, "spec.alpha").await.expect("head").version,
            1,
            "neither path moved the head"
        );
    }

    #[tokio::test]
    async fn an_unpaired_split_refuses_both_document_entries_without_opening_the_tenant() {
        // Two different authority roots: the split constructor's pair rule rejects this port, so
        // neither entry may reach `for_tenant`, which would create the tenant directory,
        // database and migrations for a composition the port can never serve.
        let dir = TempDir::new().expect("temporary directory");
        let root = dir.path().to_path_buf();
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(root.join("a")).await,
            "authority root A",
        ));
        let other = expect_ok(
            TenantAuthorities::open(root.join("b")).await,
            "authority root B",
        );
        let legacy: Arc<dyn ScopedKnowledgeBoundary> =
            Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let split = SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy,
            Arc::new(TenantRepos::new(Arc::new(other))),
        );
        let mut cold: Scope =
            serde_json::from_value(serde_json::json!({ "scope_id": MIND })).expect("scope");
        bind_caller(&mut cold, PRINCIPAL, "cold", SESSION);
        let gate = expect_refused(
            documents(
                &split,
                &cold,
                &identity("cold-gate"),
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the gate over an unpaired split",
        );
        assert_eq!(gate.code, spoke_operations::SpokeRejectCode::InternalError);
        assert!(
            gate.message.contains("another authority root"),
            "the refusal names the composition fault: {gate:?}"
        );
        let sequence = expect_refused(
            documents_fallback(
                &split,
                &cold,
                &identity("cold-sequence"),
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence over an unpaired split",
        );
        assert_eq!(
            sequence.code,
            spoke_operations::SpokeRejectCode::InternalError
        );
        assert!(
            sequence.message.contains("another authority root"),
            "the refusal names the composition fault: {sequence:?}"
        );
        // Tenants live under `<root>/tenants/<name>`; either root gaining one would mean the
        // guard resolved through `for_tenant` before the pair rule refused.
        assert!(
            !root.join("a").join("tenants").join("cold").exists(),
            "no tenant was created under the split's root"
        );
        assert!(
            !root.join("b").join("tenants").join("cold").exists(),
            "no tenant was created under the store's root"
        );
    }

    #[tokio::test]
    async fn a_changed_declaration_conflicts_before_any_item_is_written() {
        let fixture = open().await;
        let batch = identity("fallback-declaration");
        expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the declaration",
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        // The same identity with one more item is another declaration. The conflict answers at the
        // batch level, before the new item's first write: nothing under this identity moves, and
        // the caller corrects under a new identity.
        let grown = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &grown,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the grown declaration",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert!(
            head(&fixture, "spec.beta").await.is_none(),
            "the added item was not written"
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn a_reordered_declaration_conflicts_before_any_item_is_written() {
        let fixture = open().await;
        let batch = identity("fallback-order");
        let items = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the declared order",
        );
        // The order is the declaration: the same items in another order under one identity is
        // another batch, refused before either item could move.
        let mut reordered = items.clone();
        reordered.swap(0, 1);
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &reordered,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the reordered declaration",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert_eq!(
            revisions_of(&fixture, &["spec.alpha", "spec.beta"]).await,
            [1, 1]
        );
    }

    #[tokio::test]
    async fn a_gate_batch_declares_the_identity_the_sequence_runs_under() {
        let fixture = open().await;
        let batch = identity("cross-gate-first");
        expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the gate run",
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        // The gate's run bound the identity: the same identity with another item on the sequence is
        // the same declaration breach, refused before the added item's first write.
        let grown = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &grown,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the grown sequence",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert!(
            head(&fixture, "spec.beta").await.is_none(),
            "the added item was not written"
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn a_sequence_declares_the_identity_the_gate_run_respects() {
        let fixture = open().await;
        let batch = identity("cross-seq-first");
        expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence",
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        // The reverse direction: a gate run of the grown list under the same identity refuses on
        // the same declaration, before its decision point — nothing stages, nothing publishes.
        let grown = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let reject = expect_refused(
            documents(&fixture.split, &scope(), &batch, &grown, None).await,
            "the grown gate run",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert!(
            head(&fixture, "spec.beta").await.is_none(),
            "the added item was not published"
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn the_same_identity_with_changed_item_bytes_conflicts_before_any_write() {
        // The bytes of an existing item are part of the declared operation: the same identity with
        // one item's bytes changed is another declaration, whichever mechanism runs it.
        let fixture = open().await;
        let batch = identity("cross-bytes");
        expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the batch",
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        let changed = vec![item("spec.alpha", "one, corrected")];
        let reject = expect_refused(
            documents(&fixture.split, &scope(), &batch, &changed, None).await,
            "the changed bytes on the gate run",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        // The sequence refuses the same changed bytes the same way.
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &changed,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the changed bytes on the sequence",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn concurrent_submissions_run_one_identity_one_mechanism_at_a_time() {
        let fixture = open().await;
        let batch = identity("cross-concurrent");
        let items = vec![item("spec.alpha", "one")];
        let split = fixture.split.clone();
        let scope_a = scope();
        let gate_batch = batch.clone();
        let gate_items = items.clone();
        // The same identity, the same declaration, one gate run and one sequence, submitted as two
        // live tasks: the identity is one execution at a time, so exactly one mechanism runs it and
        // the other is refused before it can bind or write — whatever the interleaving, including
        // between the winner's declaration and its admission.
        let gate = tokio::spawn(async move {
            documents(&split, &scope_a, &gate_batch, &gate_items, None).await
        });
        let split = fixture.split.clone();
        let scope_b = scope();
        let sequence = tokio::spawn(async move {
            documents_fallback(
                &split,
                &scope_b,
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await
        });
        let (gate, sequence) = tokio::join!(gate, sequence);
        let gate = gate.expect("the gate task");
        let sequence = sequence.expect("the sequence task");
        let gate_won = matches!(gate, SpokeResult::Ok(_));
        let sequence_won = matches!(sequence, SpokeResult::Ok(_));
        assert!(
            gate_won ^ sequence_won,
            "exactly one submission executes the identity: gate {gate_won:?}, sequence {sequence_won:?}"
        );
        let loser = match (gate, sequence) {
            (_, SpokeResult::Reject(reject)) | (SpokeResult::Reject(reject), _) => reject,
            _ => unreachable!("checked above"),
        };
        assert_eq!(
            loser.code,
            spoke_operations::SpokeRejectCode::RevisionConflict
        );
        // The loser is refused by one of the delivered fences: the execution guard, the
        // ownership rule, or the target claim another mechanism's write holds.
        assert_eq!(
            loser.code,
            spoke_operations::SpokeRejectCode::RevisionConflict
        );
        assert!(
            matches!(
                reason(&loser),
                Some(BATCH_IN_FLIGHT) | Some(BATCH_MECHANISM_MISMATCH) | Some("CLAIM_RESERVED")
            ),
            "the loser is refused by the execution guard, the ownership rule, or the delivered claim fence: {loser:?}"
        );
        // The winner wrote the document exactly once — never a second version from the loser.
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn a_released_identity_is_retried_by_one_mechanism_at_a_time() {
        let fixture = open().await;
        let batch = identity("released-race");
        let items = vec![item("spec.alpha", "one"), mismatched_item("spec.beta")];
        // The gate refuses and releases; both mechanisms may legitimately want the identity now.
        expect_refused(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the refused gate run",
        );
        assert!(
            head(&fixture, "spec.alpha").await.is_none(),
            "the refusal published nothing"
        );
        let split = fixture.split.clone();
        let scope_a = scope();
        let retry_batch = batch.clone();
        let retry_items = items.clone();
        let gate_retry = tokio::spawn(async move {
            documents(&split, &scope_a, &retry_batch, &retry_items, None).await
        });
        let split = fixture.split.clone();
        let scope_b = scope();
        let reissue = tokio::spawn(async move {
            documents_fallback(
                &split,
                &scope_b,
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await
        });
        let (gate_retry, reissue) = tokio::join!(gate_retry, reissue);
        let gate_retry = gate_retry.expect("the gate retry task");
        let reissue = reissue.expect("the reissue task");
        // Whatever the ordering, the released identity is executed by one mechanism: the gate
        // retry that re-admits the released intent still refuses at the mismatched item's
        // validation and publishes nothing, and the sequence's answer is then the only write —
        // or the execution guard refuses the second caller outright. No ordering writes twice.
        let committed = |answer: &SpokeResult<BatchReceipt>| {
            matches!(
                answer,
                SpokeResult::Ok(receipt) if !receipt.committed.is_empty()
            )
        };
        assert!(
            !(committed(&gate_retry) && committed(&reissue)),
            "both mechanisms wrote the same identity: {gate_retry:?} | {reissue:?}"
        );
        for answer in [&gate_retry, &reissue] {
            if let SpokeResult::Ok(receipt) = answer {
                assert_eq!(receipt.state, BatchState::Incomplete);
            }
        }
        // The document is written at most once, never rewritten.
        if let Some(head) = head(&fixture, "spec.alpha").await {
            assert_eq!(head.version, 1);
        }
    }

    /// The store an upgrade inherits: the declaration rows of this round did not exist when the
    /// gate's batches ran, so a constructed upgrade forgets them and leaves the gate's own
    /// intent as the only record.
    async fn forget_declarations(fixture: &Fixture, batch_id: &str) {
        sqlx::query("DELETE FROM batch_declarations WHERE batch_id = ?")
            .bind(batch_id)
            .execute(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("forget the declarations");
    }

    #[tokio::test]
    async fn a_gate_bound_identity_without_an_intent_stays_the_gates() {
        let fixture = open().await;
        let batch = identity("absent-intent-window");
        let items = vec![item("spec.alpha", "one")];
        // The real absent-intent window: another writer's live reservation on the target makes
        // the gate's claim half refuse before its own admission, so the declaration this run
        // binds carries no intent and nothing is published.
        sqlx::query(
            "INSERT INTO knowledge_claims \
             (collection, entry_id, state, principal_id, request_id, created_at, updated_at) \
             VALUES (?, 'spec.alpha', 'reserved', 'p_other_writer', 'b.other', \
                     '2026-12-03T00:00:00.000Z', '2026-12-03T00:00:00.000Z')",
        )
        .bind(format!("mind:{MIND}"))
        .execute(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("the held claim");
        let gate_run = expect_refused(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the gate run against the held claim",
        );
        assert_eq!(
            gate_run.code,
            spoke_operations::SpokeRejectCode::RevisionConflict
        );
        assert!(head(&fixture, "spec.alpha").await.is_none());
        // The declaration is bound with no intent: absence proves nothing — a gate invocation may
        // still be between its declaration and its admission — so the identical sequence refuses
        // by the ownership rule instead of taking the identity over, and nothing is written.
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the identical sequence",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::RevisionConflict
        );
        assert_eq!(reason(&reject), Some(BATCH_MECHANISM_MISMATCH));
        assert!(head(&fixture, "spec.alpha").await.is_none());
    }

    #[tokio::test]
    async fn an_upgraded_store_refuses_a_changed_declaration_against_its_gate_intent() {
        let fixture = open().await;
        let batch = identity("upgrade-changed");
        let first = expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the pre-upgrade gate run",
        );
        forget_declarations(&fixture, &batch.batch_id).await;
        // The fallback binds no declaration over the recorded one: the same identity with another
        // item refuses against the gate's intent, and the added item is never written.
        let grown = vec![item("spec.alpha", "one"), item("spec.beta", "two")];
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &grown,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the grown sequence after the upgrade",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert!(
            head(&fixture, "spec.beta").await.is_none(),
            "the added item was not written"
        );
        // A changed gate submission refuses too — and the identity is not pinned to the refused
        // bytes: the original declaration still answers its recorded receipt.
        let reject = expect_refused(
            documents(&fixture.split, &scope(), &batch, &grown, None).await,
            "the grown gate run after the upgrade",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        let replay = expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the original replay after the upgrade",
        );
        assert_eq!(replay, first, "the recorded receipt answers the replay");
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn an_upgraded_store_sequence_does_not_rerun_a_gate_submitted_identity() {
        let fixture = open().await;
        let batch = identity("upgrade-sequence");
        expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the pre-upgrade gate run",
        );
        forget_declarations(&fixture, &batch.batch_id).await;
        // The sequence may not take an identity the gate submitted and published: the declaration
        // is adopted from the gate's intent, and the other mechanism refuses by name instead of
        // writing over the published document.
        let reject = expect_refused(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence over the gate identity",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::RevisionConflict
        );
        assert_eq!(reason(&reject), Some(BATCH_MECHANISM_MISMATCH));
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn an_identity_runs_on_the_mechanism_that_bound_it() {
        let fixture = open().await;
        let batch = identity("cross-owner");
        // The sequence binds the identity; a gate run of the same list refuses instead of
        // publishing a second version over the sequence's document.
        expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence",
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        let reject = expect_refused(
            documents(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
            )
            .await,
            "the gate re-run",
        );
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::RevisionConflict
        );
        assert_eq!(reason(&reject), Some(BATCH_MECHANISM_MISMATCH));
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        // The bound mechanism keeps the identity: its own replay answers as before.
        let replay = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence replay",
        );
        assert_eq!(replay.state, BatchState::Committed);
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
    }

    #[tokio::test]
    async fn a_refused_gate_run_releases_the_identity_to_the_identical_sequence() {
        let fixture = open().await;
        let batch = identity("released-transfer");
        // The gate run refuses before its decision point and releases its reservation: nothing
        // publishes, and the declaration the gate bound stays.
        let items = vec![item("spec.alpha", "one"), mismatched_item("spec.beta")];
        expect_refused(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the refused gate run",
        );
        assert!(
            head(&fixture, "spec.alpha").await.is_none(),
            "the refusal published nothing"
        );
        // The caller explicitly reissues the identical operation as PerItem under the same
        // identity: the released intent transfers the identity to the sequence, which publishes
        // the valid item and reports the invalid one alone.
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the identical sequence",
        );
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 1);
        assert_eq!(receipt.committed[0].item_id, "alpha");
        assert_eq!(receipt.incomplete[0].item_id, "beta");
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        // The identity now belongs to the sequence: the gate refuses it by name, and the
        // sequence's own replay answers as before.
        let reject = expect_refused(
            documents(&fixture.split, &scope(), &batch, &items, None).await,
            "the gate over the transferred identity",
        );
        assert_eq!(reason(&reject), Some(BATCH_MECHANISM_MISMATCH));
        // The gate's request for this identity answers no fabricated settlement: the transfer
        // took the identity without manufacturing a receipt, so the lookup says unknown — the
        // delivered state in which nothing was published under the operation.
        let store = expect_ok(fixture.repos.for_tenant(TENANT).await, "the store");
        let batch_request_id = batch.request_id(MIND, "").unwrap_ok("digest");
        let batch_collection =
            mindcore_sqlite::minds::knowledge_collection_of(&mindcore_base::ids::MindId::new(MIND));
        let lookup = mindcore_runtime::spoke::entry::receipt::receipt(
            &fixture.connection,
            &store,
            &batch_collection,
            PRINCIPAL,
            &batch_request_id,
        )
        .await
        .unwrap_ok("the receipt lookup");
        assert_eq!(
            lookup,
            mindcore_runtime::spoke::entry::receipt::Receipt::Unknown
        );
        let replay = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &items,
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the sequence replay",
        );
        assert_eq!(replay, receipt, "the replay answers the recorded outcomes");
    }

    #[tokio::test]
    async fn a_tombstone_clears_stale_intent_members() {
        let fixture = open().await;
        let batch = identity("fallback-tombstone");
        expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &batch,
                &[item("spec.alpha", "one")],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the create",
        );
        assert_eq!(head(&fixture, "spec.alpha").await.expect("head").version, 1);
        // The item declares a delete, while the caller's entry still carries the members of an
        // earlier request: bytes, a foreign ref and another fence. None of them may survive into
        // the write — the tombstone stays a tombstone, and the receipt describes the operation
        // that actually ran.
        let mut deleting = item("spec.alpha", "stale bytes");
        deleting.item_id = "delete-alpha".to_owned();
        deleting.bytes = None;
        deleting.base = Some(1);
        deleting.entry.extensions = serde_json::from_value(serde_json::json!({
            "mindcore": {
                "document": "stale bytes",
                "document_ref": {
                    "collection": "mind:another",
                    "entry_id": "spec.alpha"
                },
                "dependencies": [{
                    "collection": "mind:another",
                    "entry_id": "spec.other",
                    "version": 3
                }]
            }
        }))
        .expect("the stale extensions");
        let receipt = expect_ok(
            documents_fallback(
                &fixture.split,
                &scope(),
                &identity("fallback-tombstone-delete"),
                &[deleting],
                None,
                BatchRequirement::PerItem,
            )
            .await,
            "the declared delete",
        );
        assert_eq!(receipt.state, BatchState::Committed, "{receipt:?}");
        let head = head(&fixture, "spec.alpha").await.expect("head");
        assert_eq!(head.version, 2);
        assert!(head.deleted, "the declared tombstone deleted the document");
    }
}

mod memory {
    use super::*;

    use mindcore_runtime::spoke::entry::batch::{memory, BatchIdentity, MemoryItem};
    use mindcore_runtime::spoke::{MemoryAdapter, MemoryStage};
    use mindcore_sqlite::ConnectionHandle;
    use mindcore_sqlite::MindStore;
    use spoke_schemas::Principal;
    use tempfile::TempDir;

    const SPACE: &str = "spc_batch_memory";
    const SUBJECT: &str = "subj_batch";
    const PRINCIPAL: &str = "p_memory";
    const NOW: &str = "2026-12-03T00:00:00.000Z";

    struct Fixture {
        _dir: TempDir,
        connection: ConnectionHandle,
    }

    async fn open() -> Fixture {
        let dir = TempDir::new().expect("temporary directory");
        let connection = MindStore::open(&dir.path().join("memory.db"))
            .await
            .expect("store")
            .connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        mindcore_sqlite::SqliteMemoryRepository
            .insert_space(
                &mut transaction,
                &mindcore_base::ir::MemorySpaceRow {
                    space_id: mindcore_base::ids::SpaceId::new(SPACE),
                    display_name: Some("space".to_owned()),
                    authority_host_id: "host".to_owned(),
                    authority_generation: 1,
                    status: "active".to_owned(),
                    revision: serde_json::Number::from(1),
                    created_at: NOW.to_owned(),
                    pending_receipts: 0,
                },
            )
            .await
            .expect("space");
        transaction.commit().await.expect("commit the space");
        drop(lease);
        sqlx::query(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) \
             VALUES (?, ?, NULL, NULL, 'active', '[]', 1, ?)",
        )
        .bind(SPACE)
        .bind(SUBJECT)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("subject");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('grt_capture', ?, NULL, ?, '[\"capture\", \"review\", \"records_write\"]', '[]', 1, NULL, NULL, 1, ?)",
        )
        .bind(SPACE)
        .bind(PRINCIPAL)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("grant");
        Fixture {
            _dir: dir,
            connection,
        }
    }

    fn principal() -> Principal {
        serde_json::from_value(serde_json::json!({ "principal_id": PRINCIPAL, "extensions": {} }))
            .expect("principal")
    }

    fn identity(batch_id: &str) -> BatchIdentity {
        BatchIdentity {
            batch_id: batch_id.to_owned(),
            family: Family::Memory,
            correction_round: 0,
        }
    }

    fn item(id: &str, text: &str) -> MemoryItem {
        MemoryItem {
            item_id: id.to_owned(),
            content: serde_json::json!({ "text": text }),
            kind_hint: Some(serde_json::json!("episode")),
            occurred_at: None,
            source_id: format!("docs/{id}"),
            quote_span: serde_json::json!({ "start": 0, "end": text.len() }),
        }
    }

    async fn candidates(fixture: &Fixture) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("candidates")
    }

    async fn receipts(fixture: &Fixture) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts WHERE op = 'memory.capture'")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("receipts")
    }

    async fn run(
        fixture: &Fixture,
        batch: &BatchIdentity,
        items: &[MemoryItem],
    ) -> SpokeResult<BatchReceipt> {
        let adapter = MemoryAdapter::new(true);
        let mut lease_of_tx = fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let answer = memory(
            &adapter,
            &mut tx,
            &principal(),
            batch,
            SPACE,
            SUBJECT,
            &serde_json::json!({ "visibility": "shared" }),
            items,
        )
        .await;
        match &answer {
            SpokeResult::Ok(_) => tx.commit().await.expect("commit"),
            SpokeResult::Reject(_) => drop(tx),
        }
        answer
    }

    #[tokio::test]
    async fn three_items_stage_three_candidates_in_declared_order() {
        let fixture = open().await;
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            item("m-2", "wren keeps a ledger of visitors"),
            item("m-3", "the miller owns the east field"),
        ];
        let receipt = expect_ok(run(&fixture, &identity("mem-one"), &items).await, "batch");
        assert_eq!(receipt.state, BatchState::Committed, "{receipt:?}");
        assert_eq!(receipt.mode, Mode::Sequential);
        assert_eq!(receipt.committed.len(), 3);
        let positions: Vec<usize> = receipt.committed.iter().map(|item| item.position).collect();
        assert_eq!(positions, [0, 1, 2]);
        assert_eq!(candidates(&fixture).await, 3);
        assert_eq!(receipts(&fixture).await, 1);
    }

    #[tokio::test]
    async fn a_replay_answers_the_recorded_candidates() {
        let fixture = open().await;
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            item("m-2", "wren keeps a ledger of visitors"),
        ];
        let first = expect_ok(
            run(&fixture, &identity("mem-replay"), &items).await,
            "batch",
        );
        let second = expect_ok(
            run(&fixture, &identity("mem-replay"), &items).await,
            "replay",
        );
        assert_eq!(first, second);
        assert_eq!(candidates(&fixture).await, 2, "nothing was captured twice");
    }

    #[tokio::test]
    async fn an_anchorless_item_is_refused_alone() {
        let fixture = open().await;
        let mut anchorless = item("m-2", "wren keeps a ledger of visitors");
        anchorless.quote_span = serde_json::Value::Null;
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            anchorless,
            item("m-3", "the miller owns the east field"),
        ];
        let receipt = expect_ok(
            run(&fixture, &identity("mem-anchor"), &items).await,
            "batch",
        );
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].position, 1);
        assert_eq!(receipt.incomplete[0].reason, "SOURCE_ANCHOR_REQUIRED");
        assert_eq!(candidates(&fixture).await, 2);
    }

    #[tokio::test]
    async fn an_empty_item_is_refused_by_the_single_item_rule() {
        let fixture = open().await;
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            item("m-2", ""),
            item("m-3", "the miller owns the east field"),
        ];
        let receipt = expect_ok(run(&fixture, &identity("mem-empty"), &items).await, "batch");
        assert_eq!(receipt.state, BatchState::Incomplete);
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].position, 1);
        assert_eq!(receipt.incomplete[0].code.as_deref(), Some("INVALID_INPUT"));
        assert!(
            receipt.skipped.is_empty(),
            "a malformed item is never an empty skip"
        );
        assert_eq!(candidates(&fixture).await, 2);
    }

    #[tokio::test]
    async fn a_whitespace_item_is_a_skip_with_its_reason() {
        let fixture = open().await;
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            item("m-2", "   "),
            item("m-3", "the miller owns the east field"),
        ];
        let receipt = expect_ok(run(&fixture, &identity("mem-skip"), &items).await, "batch");
        assert_eq!(receipt.skipped.len(), 1);
        assert_eq!(receipt.skipped[0].position, 1);
        assert_eq!(receipt.skipped[0].reason, "drop");
        assert_eq!(receipt.state, BatchState::Committed);
        assert_eq!(candidates(&fixture).await, 2);
    }

    #[tokio::test]
    async fn a_malformed_middle_item_is_refused_and_the_batch_continues() {
        let fixture = open().await;
        let mut malformed = item("m-2", "unused");
        malformed.content = serde_json::json!({});
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            malformed,
            item("m-3", "the miller owns the east field"),
        ];
        let receipt = expect_ok(
            run(&fixture, &identity("mem-malformed"), &items).await,
            "batch",
        );
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].position, 1);
        assert_eq!(receipt.incomplete[0].code.as_deref(), Some("INVALID_INPUT"));
        assert_eq!(candidates(&fixture).await, 2);
    }

    #[tokio::test]
    async fn the_same_identity_with_different_bytes_is_an_idempotency_conflict() {
        let fixture = open().await;
        let items = vec![item("m-1", "the north gate is closed at dusk")];
        expect_ok(
            run(&fixture, &identity("mem-conflict"), &items).await,
            "batch",
        );
        let changed = vec![item("m-1", "the north gate is open at dawn")];
        let reject = match run(&fixture, &identity("mem-conflict"), &changed).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the conflicting batch was accepted"),
        };
        assert_eq!(
            reject.code,
            spoke_operations::SpokeRejectCode::IdempotencyConflict
        );
        assert_eq!(candidates(&fixture).await, 1);
    }

    async fn assert_refused_middle(
        fixture: &Fixture,
        batch: &BatchIdentity,
        items: &[MemoryItem],
        expected_reason: &str,
    ) {
        let receipt = expect_ok(run(fixture, batch, items).await, "the batch");
        assert_eq!(receipt.state, BatchState::Incomplete, "{receipt:?}");
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].position, 1);
        assert_eq!(
            receipt.incomplete[0].code.as_deref(),
            Some("INVALID_INPUT"),
            "{receipt:?}"
        );
        assert_eq!(receipt.incomplete[0].reason, expected_reason);
        assert_eq!(candidates(fixture).await, 2);
    }

    #[tokio::test]
    async fn an_invalid_occurred_at_is_refused_alone() {
        let fixture = open().await;
        let mut bad = item("m-2", "the second record");
        bad.occurred_at = Some(serde_json::json!(42));
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            bad,
            item("m-3", "the miller owns the east field"),
        ];
        assert_refused_middle(
            &fixture,
            &identity("mem-bad-occurred"),
            &items,
            "OCCURRED_AT_INVALID",
        )
        .await;
    }

    #[tokio::test]
    async fn an_invalid_kind_hint_is_refused_alone() {
        let fixture = open().await;
        let mut bad = item("m-2", "the second record");
        bad.kind_hint = Some(serde_json::json!({"kind": "episode"}));
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            bad,
            item("m-3", "the miller owns the east field"),
        ];
        assert_refused_middle(
            &fixture,
            &identity("mem-bad-kind"),
            &items,
            "KIND_HINT_INVALID",
        )
        .await;
    }

    #[tokio::test]
    async fn an_oversized_item_is_refused_alone() {
        let fixture = open().await;
        let mut oversized = item("m-2", "unused");
        oversized.content = serde_json::json!({ "text": "x".repeat(70_000) });
        let items = vec![
            item("m-1", "the north gate is closed at dusk"),
            oversized,
            item("m-3", "the miller owns the east field"),
        ];
        let receipt = expect_ok(
            run(&fixture, &identity("mem-oversized"), &items).await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Incomplete, "{receipt:?}");
        assert_eq!(receipt.committed.len(), 2);
        assert_eq!(receipt.incomplete.len(), 1);
        assert_eq!(receipt.incomplete[0].position, 1);
        assert_eq!(receipt.incomplete[0].code.as_deref(), Some("INVALID_INPUT"));
        assert_eq!(candidates(&fixture).await, 2);
    }

    #[tokio::test]
    async fn an_empty_memory_batch_is_refused() {
        let fixture = open().await;
        let reject = match run(&fixture, &identity("mem-empty-batch"), &[]).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the empty batch was accepted"),
        };
        assert_eq!(reject.code, spoke_operations::SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&reject), Some("BATCH_EMPTY"));
    }

    /// Run one raw capture and always roll its transaction back, so the count helpers read
    /// committed state only.
    async fn refuse_raw(fixture: &Fixture, request: serde_json::Value) -> SpokeReject {
        let adapter = MemoryAdapter::new(true);
        let mut lease_of_tx = fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let answer = adapter.capture(&mut tx, &principal(), request).await;
        tx.rollback()
            .await
            .expect("the refused transaction rolls back");
        match answer {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the request was accepted"),
        }
    }

    /// The committed counts in a fresh read transaction, never inside the refused one.
    async fn assert_nothing_committed(fixture: &Fixture) {
        let mut lease = fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut check = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("the verification transaction");
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
            .fetch_one(&mut *check)
            .await
            .expect("candidates");
        let receipts: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_receipts")
            .fetch_one(&mut *check)
            .await
            .expect("receipts");
        check.rollback().await.expect("the verification rollback");
        drop(lease);
        assert_eq!(stored, 0, "no candidate was committed");
        assert_eq!(receipts, 0, "no receipt was committed");
    }

    fn batch_request(batch_id: &str, items: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "space_id": SPACE,
            "subject_id": SUBJECT,
            "capture_scope": { "visibility": "shared" },
            "content": { "text": "" },
            "idempotency_key": batch_id,
            "extensions": {
                "mindcore": {
                    "batch": {
                        "batch_id": batch_id,
                        "correction_round": 0,
                        "items": items
                    }
                }
            }
        })
    }

    fn two_items() -> serde_json::Value {
        serde_json::json!([
            {
                "item_id": "m-1",
                "content": { "text": "the north gate is closed at dusk" },
                "source_id": "docs/x",
                "quote_span": { "start": 0, "end": 5 }
            },
            {
                "item_id": "m-2",
                "content": { "text": "the miller owns the east field" },
                "source_id": "docs/y",
                "quote_span": { "start": 0, "end": 5 }
            }
        ])
    }

    #[tokio::test]
    async fn a_bad_request_level_provenance_refuses_the_whole_batch() {
        let fixture = open().await;
        let mut request = batch_request("prov-bad", two_items());
        request["anchors"] = serde_json::json!("not-an-array");
        let reject = refuse_raw(&fixture, request).await;
        assert_eq!(
            (reject.code, reason(&reject)),
            (
                spoke_operations::SpokeRejectCode::InvalidInput,
                Some("PROVENANCE_INVALID")
            )
        );
        assert_nothing_committed(&fixture).await;
    }

    #[tokio::test]
    async fn an_invalid_anchor_element_refuses_the_whole_batch() {
        let fixture = open().await;
        let valid = serde_json::json!({
            "schema_version": 1,
            "source_id": "docs/ok",
            "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 1 } } }
        });
        let mut request = batch_request("prov-bad-anchor", two_items());
        request["anchors"] = serde_json::json!([
            valid.clone(),
            { "schema_version": 1, "source_id": "docs/missing-extensions" }
        ]);
        let reject = refuse_raw(&fixture, request).await;
        assert_eq!(
            (reject.code, reason(&reject)),
            (
                spoke_operations::SpokeRejectCode::InvalidInput,
                Some("PROVENANCE_INVALID")
            )
        );
        assert_nothing_committed(&fixture).await;

        let mut request = batch_request("prov-bad-context", two_items());
        request["anchors"] = serde_json::json!([valid]);
        request["source_context_ids"] = serde_json::json!(["ctx_ok", 42]);
        let reject = refuse_raw(&fixture, request).await;
        assert_eq!(
            (reject.code, reason(&reject)),
            (
                spoke_operations::SpokeRejectCode::InvalidInput,
                Some("PROVENANCE_INVALID")
            )
        );
        assert_nothing_committed(&fixture).await;
    }

    #[tokio::test]
    async fn a_malformed_batch_shape_is_refused() {
        let fixture = open().await;
        // `items` missing entirely is a shape fault.
        let mut request = batch_request("shape-missing", serde_json::json!([]));
        request["extensions"]["mindcore"]["batch"]
            .as_object_mut()
            .expect("batch object")
            .remove("items");
        let reject = refuse_raw(&fixture, request).await;
        assert_eq!(
            (reject.code, reason(&reject)),
            (
                spoke_operations::SpokeRejectCode::InvalidInput,
                Some("BATCH_SHAPE")
            )
        );
        assert_nothing_committed(&fixture).await;

        // A non-array `items` is a shape fault.
        let mut request = batch_request("shape-nonarray", serde_json::json!([]));
        request["extensions"]["mindcore"]["batch"]["items"] = serde_json::json!("not-an-array");
        let reject = refuse_raw(&fixture, request).await;
        assert_eq!(reason(&reject), Some("BATCH_SHAPE"));
        assert_nothing_committed(&fixture).await;

        // Only an empty array is "no item".
        let request = batch_request("shape-empty", serde_json::json!([]));
        let reject = refuse_raw(&fixture, request).await;
        assert_eq!(reason(&reject), Some("BATCH_EMPTY"));
        assert_nothing_committed(&fixture).await;
    }

    #[tokio::test]
    async fn a_batch_capture_preserves_the_requests_own_provenance() {
        let fixture = open().await;
        let adapter = MemoryAdapter::new(true);
        let request_anchor = serde_json::json!({
            "schema_version": 1,
            "source_id": "docs/other",
            "span": { "start": 0, "end": 1 },
            "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 1 } } }
        });
        let text = "the north gate is closed at dusk";
        let single = serde_json::json!({
            "space_id": SPACE,
            "subject_id": SUBJECT,
            "capture_scope": { "visibility": "shared" },
            "content": { "text": text },
            "anchors": [request_anchor.clone()],
            "source_context_ids": ["ctx_1", "ctx_2"],
            "extensions": {
                "mindcore": {
                    "source_id": "docs/x",
                    "quote_span": { "start": 0, "end": 5 }
                }
            },
            "idempotency_key": "prov-single",
        });
        let batch = serde_json::json!({
            "space_id": SPACE,
            "subject_id": SUBJECT,
            "capture_scope": { "visibility": "shared" },
            "content": { "text": "" },
            "anchors": [request_anchor],
            "source_context_ids": ["ctx_1", "ctx_2"],
            "idempotency_key": "prov-batch",
            "extensions": {
                "mindcore": {
                    "batch": {
                        "batch_id": "prov",
                        "correction_round": 0,
                        "items": [{
                            "item_id": "m-1",
                            "content": { "text": text },
                            "source_id": "docs/x",
                            "quote_span": { "start": 0, "end": 5 }
                        }]
                    }
                }
            },
        });
        for request in [single, batch] {
            let mut lease_of_tx = fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection");
            let mut tx = lease_of_tx
                .begin_with("BEGIN IMMEDIATE")
                .await
                .expect("begin");
            expect_ok(
                adapter.capture(&mut tx, &principal(), request).await,
                "the capture",
            );
            tx.commit().await.expect("commit");
            drop(lease_of_tx);
        }
        let provenances: Vec<String> =
            sqlx::query_scalar("SELECT provenance_json FROM memory_candidates")
                .fetch_all(
                    &mut *fixture
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("provenances");
        assert_eq!(provenances.len(), 2);
        let parsed: Vec<Value> = provenances
            .iter()
            .map(|value| serde_json::from_str(value).expect("provenance json"))
            .collect();
        assert_eq!(parsed[0]["anchors"], parsed[1]["anchors"]);
        assert_eq!(
            parsed[0]["source_context_ids"],
            parsed[1]["source_context_ids"]
        );
        assert_eq!(
            parsed[0]["source_context_ids"],
            serde_json::json!(["ctx_1", "ctx_2"])
        );
        assert_eq!(
            parsed[0]["anchors"].as_array().map(Vec::len),
            Some(2),
            "the request anchor is preserved and the item anchor is appended once"
        );
    }

    #[tokio::test]
    async fn a_candidate_review_replays_under_the_item_request_id() {
        let fixture = open().await;
        let batch = identity("mem-review");
        let items = vec![item("m-1", "the north gate is closed at dusk")];
        let receipt = expect_ok(run(&fixture, &batch, &items).await, "the batch");
        let candidate_id = match &receipt.committed[0].identity {
            mindcore_runtime::spoke::entry::batch::CommittedIdentity::Candidate {
                candidate_id,
            } => candidate_id.clone(),
            other => panic!("unexpected identity {other:?}"),
        };
        let review_key = batch.request_id(SPACE, "m-1").unwrap_ok("digest");
        let adapter = MemoryAdapter::new(true);
        let review = |candidate: String, key: String| {
            serde_json::json!({
                "space_id": SPACE,
                "candidate_id": candidate,
                "decision": { "action": "promote" },
                "expected_revision": 1,
                "idempotency_key": key,
            })
        };

        let mut lease_of_tx = fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let stage = expect_ok(
            adapter
                .review_candidate(
                    &mut tx,
                    &principal(),
                    review(candidate_id.clone(), review_key.clone()),
                )
                .await,
            "the review",
        );
        let (space, receipt_id) = match stage {
            MemoryStage::JournalPending { space, receipt_id } => (space, receipt_id),
            other => panic!("expected a journal-pending stage, got {other:?}"),
        };
        expect_ok(
            adapter.settle_journal(&mut tx, &space, &receipt_id).await,
            "the settlement",
        );
        tx.commit().await.expect("commit the review");
        drop(lease_of_tx);

        let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_records")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("records");
        assert_eq!(records, 1);

        let mut lease_of_tx = fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("replay begin");
        let replayed = expect_ok(
            adapter
                .review_candidate(&mut tx, &principal(), review(candidate_id, review_key))
                .await,
            "the replayed review",
        );
        tx.commit().await.expect("commit the replay");
        drop(lease_of_tx);
        assert!(
            matches!(replayed, MemoryStage::Ready(_)),
            "a replay answers the recorded settlement: {replayed:?}"
        );
        let after: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_records")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("records");
        assert_eq!(after, 1, "no second record");
    }

    #[tokio::test]
    async fn a_capture_without_the_batch_member_is_unchanged() {
        let fixture = open().await;
        let request: spoke_schemas::MemoryCaptureRequest = serde_json::from_value(serde_json::json!({
            "space_id": SPACE,
            "subject_id": SUBJECT,
            "capture_scope": { "visibility": "shared" },
            "content": { "text": "the north gate is closed at dusk" },
            "extensions": { "mindcore": { "source_id": "docs/one", "quote_span": { "start": 0, "end": 5 } } },
            "idempotency_key": "single",
        }))
        .expect("request");
        let adapter = MemoryAdapter::new(true);
        let mut lease_of_tx = fixture
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        let stage = expect_ok(
            adapter
                .capture(
                    &mut tx,
                    &principal(),
                    serde_json::to_value(request).expect("request json"),
                )
                .await,
            "the single capture",
        );
        tx.commit().await.expect("commit");
        drop(lease_of_tx);
        let MemoryStage::Ready(body) = stage else {
            panic!("the single capture staged an unserveable answer");
        };
        assert_eq!(
            body.get("result")
                .and_then(|result| result.get("candidate_ids"))
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(candidates(&fixture).await, 1);
    }
}

mod cognition {
    use super::*;

    use std::time::Duration;

    use async_trait::async_trait;
    use mindcore_runtime::spoke::entry::batch::{cognition, BatchIdentity, CognitionItem};
    use mindcore_runtime::spoke::MemoryWorkflowBinding;
    use mindcore_spi::{
        CognitiveTaskKind, MindCapabilities, PolicyDecision, PolicyHook, Reasoner, SettlementDraft,
        SpiError, SpiMindWorkflows, StructuredReasonRequest,
    };
    use mindcore_sqlite::ConnectionHandle;
    use mindcore_sqlite::MindStore;
    use serde_json::json;
    use spoke_schemas::Principal;
    use tempfile::TempDir;

    const SPACE: &str = "spc_batch_cognition";
    const SUBJECT: &str = "subj_batch";
    const PRINCIPAL: &str = "p_cognition";
    const CARRIER: &str = "ke_wren";
    const COLLECTION: &str = "wren";
    const NOW: &str = "2026-12-03T00:00:00.000Z";

    struct Fixture {
        _dir: TempDir,
        connection: ConnectionHandle,
    }

    async fn open() -> Fixture {
        let dir = TempDir::new().expect("temporary directory");
        let connection = MindStore::open(&dir.path().join("cognition.db"))
            .await
            .expect("store")
            .connection();
        let mut lease = connection.acquire().await.expect("the tenant's connection");
        let mut transaction = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
        mindcore_sqlite::SqliteMemoryRepository
            .insert_space(
                &mut transaction,
                &mindcore_base::ir::MemorySpaceRow {
                    space_id: mindcore_base::ids::SpaceId::new(SPACE),
                    display_name: Some("space".to_owned()),
                    authority_host_id: "host".to_owned(),
                    authority_generation: 1,
                    status: "active".to_owned(),
                    revision: serde_json::Number::from(1),
                    created_at: NOW.to_owned(),
                    pending_receipts: 0,
                },
            )
            .await
            .expect("space");
        transaction.commit().await.expect("commit the space");
        drop(lease);
        sqlx::query(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) \
             VALUES (?, ?, NULL, NULL, 'active', '[]', 1, ?)",
        )
        .bind(SPACE)
        .bind(SUBJECT)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("subject");
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(COLLECTION)
        .bind(CARRIER)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": CARRIER,
                "entry_type": "character",
                "canonical_name": "ke_wren carrier",
                "status": "confirmed",
                "revision": 1,
                "body": {},
                "extensions": {}
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("carrier");
        sqlx::query(
            "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
        )
        .bind(SPACE)
        .bind(COLLECTION)
        .bind(CARRIER)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("mind");
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
              scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
              revision, created_at, updated_at) \
             VALUES ('rec_gate', ?, ?, 'fact', ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
        )
        .bind(SPACE)
        .bind(SUBJECT)
        .bind(json!({ "text": "the gate test passed on this commit" }).to_string())
        .bind(
            json!({
                "source_context_ids": [],
                "anchors": [{
                    "schema_version": 1,
                    "source_id": "docs/gate",
                    "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 5 } } }
                }],
                "captured_by": "adapter",
                "captured_at": NOW
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("record");
        for (id, capability) in [
            ("grt_recall", "recall"),
            ("grt_knowledge", "knowledge_read"),
            ("grt_carrier", "knowledge_write"),
        ] {
            sqlx::query(
                "INSERT INTO memory_grants \
                 (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
                  shared_access, expires_at, revoked_at, revision, created_at) \
                 VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
            )
            .bind(id)
            .bind(SPACE)
            .bind(PRINCIPAL)
            .bind(json!([capability]).to_string())
            .bind(NOW)
            .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("grant");
        }
        Fixture {
            _dir: dir,
            connection,
        }
    }

    fn principal() -> Principal {
        serde_json::from_value(json!({ "principal_id": PRINCIPAL, "extensions": {} }))
            .expect("principal")
    }

    fn identity(batch_id: &str) -> BatchIdentity {
        BatchIdentity {
            batch_id: batch_id.to_owned(),
            family: Family::Cognition,
            correction_round: 0,
        }
    }

    fn reference(id: &str) -> serde_json::Value {
        json!({ "kind": "knowledge_entry", "namespace": "mindcore", "id": id })
    }

    fn verdict() -> serde_json::Value {
        json!({
            "recommendation": { "kind": "promote", "target_kind": "adr" },
            "rationale": "the gate test passed on the cited record",
            "evidence_ids": ["ev_gate"],
            "record_ids": ["rec_gate"],
            "record": {
                "kind": "belief",
                "order": 1,
                "q": {
                    "value": 0.8,
                    "assertion": "belief_attribution",
                    "method": "two_witness_reports",
                    "calibration": "uncalibrated"
                },
                "assessor_role": "holder_self_report",
                "basis": {
                    "kind": "evidence",
                    "evidence": [{ "kind": "memory_record", "namespace": "mindcore", "id": "rec_gate" }]
                }
            }
        })
    }

    struct FixedReasoner(serde_json::Value);

    #[async_trait]
    impl Reasoner for FixedReasoner {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<serde_json::Value, mindcore_spi::SpiError> {
            let _ = CognitiveTaskKind::Absorb;
            Ok(self.0.clone())
        }
    }

    struct AutoPolicy;

    #[async_trait]
    impl PolicyHook for AutoPolicy {
        async fn evaluate_settlement(
            &self,
            _draft: SettlementDraft<'_>,
        ) -> Result<PolicyDecision, SpiError> {
            Ok(PolicyDecision::AutoSettle)
        }
    }

    fn item<'a>(
        id: &str,
        holder: &'a spoke_schemas::data::cognition::CognitionReference,
        target: &'a spoke_schemas::data::cognition::CognitionTarget,
        evidence: &'a [mindcore_spi::Evidence<'a>],
    ) -> CognitionItem<'a> {
        CognitionItem {
            item_id: id.to_owned(),
            request: mindcore_spi::DeliberateRequest {
                space_id: SPACE,
                subject_id: Some(SUBJECT),
                assessment_context_id: None,
                holder,
                target,
                evidence,
                timeout: Duration::from_secs(30),
            },
        }
    }

    async fn run(
        fixture: &Fixture,
        identity: &BatchIdentity,
        items: &[CognitionItem<'_>],
    ) -> SpokeResult<BatchReceipt> {
        let workflows =
            SpiMindWorkflows::new(MemoryWorkflowBinding::new(fixture.connection.clone(), true));
        let reasoner = FixedReasoner(verdict());
        let policy = AutoPolicy;
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&reasoner),
            policy_hook: Some(&policy),
            ..bare_caps()
        };
        let authority = fixture_authority(fixture);
        cognition(
            &workflows,
            &authority,
            &principal(),
            identity,
            items,
            None,
            &caps,
        )
        .await
    }

    fn fixture_authority(fixture: &Fixture) -> mindcore_sqlite::TenantDb {
        // The cognition driver reads the journal and the carrier through the connection only, so the
        // tenant handle is built over the fixture's own database and directory.
        mindcore_sqlite::TenantDb {
            tenant: "acme".to_owned(),
            connection: fixture.connection.clone(),
            directory: fixture._dir.path().to_path_buf(),
            repo_path: fixture._dir.path().join("repo"),
        }
    }

    fn target(index: usize) -> spoke_schemas::data::cognition::CognitionTarget {
        serde_json::from_value(json!({
            "carrier": reference("ke_shared_gate"),
            "target_id": format!("prop_{index}"),
            "kind": "proposition",
        }))
        .expect("target")
    }

    #[tokio::test]
    async fn an_empty_cognition_batch_is_refused() {
        let fixture = open().await;
        let reject = match run(&fixture, &identity("cog-empty"), &[]).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the empty batch was accepted"),
        };
        assert_eq!(reject.code, spoke_operations::SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&reject), Some("BATCH_EMPTY"));
    }

    #[tokio::test]
    async fn three_appends_follow_declared_order() {
        let fixture = open().await;
        let holder: spoke_schemas::data::cognition::CognitionReference =
            serde_json::from_value(reference(CARRIER)).expect("holder");
        let targets: Vec<_> = (0..3).map(target).collect();
        let evidence = [mindcore_spi::Evidence {
            id: "ev_gate",
            text: "the gate test passed on this commit",
        }];
        let items: Vec<_> = targets
            .iter()
            .enumerate()
            .map(|(index, target)| item(&format!("c{index}"), &holder, target, &evidence))
            .collect();
        let receipt = expect_ok(
            run(&fixture, &identity("cog-order"), &items).await,
            "the batch",
        );
        assert_eq!(receipt.state, BatchState::Committed, "{receipt:?}");
        assert_eq!(receipt.mode, Mode::Sequential);
        let sequences: Vec<u64> = receipt
            .committed
            .iter()
            .map(|item| match &item.identity {
                mindcore_runtime::spoke::entry::batch::CommittedIdentity::Cognition {
                    append_seq,
                    ..
                } => *append_seq,
                other => panic!("unexpected identity {other:?}"),
            })
            .collect();
        assert_eq!(sequences, [1, 2, 3], "declared order is the append order");
        let positions: Vec<usize> = receipt.committed.iter().map(|item| item.position).collect();
        assert_eq!(positions, [0, 1, 2]);
        let records: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
        )
        .bind(COLLECTION)
        .bind(CARRIER)
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("records");
        assert_eq!(records, 3);
    }

    #[tokio::test]
    async fn the_same_identity_with_different_evidence_writes_nothing() {
        let fixture = open().await;
        let holder: spoke_schemas::data::cognition::CognitionReference =
            serde_json::from_value(reference(CARRIER)).expect("holder");
        let targets: Vec<_> = (0..1).map(target).collect();
        let first = [mindcore_spi::Evidence {
            id: "ev_gate",
            text: "the gate test passed on this commit",
        }];
        let items: Vec<_> = targets
            .iter()
            .enumerate()
            .map(|(index, target)| item(&format!("c{index}"), &holder, target, &first))
            .collect();
        expect_ok(
            run(&fixture, &identity("cog-conflict"), &items).await,
            "the batch",
        );
        let changed = [mindcore_spi::Evidence {
            id: "ev_gate",
            text: "a different observation",
        }];
        let diverged: Vec<_> = targets
            .iter()
            .enumerate()
            .map(|(index, target)| item(&format!("c{index}"), &holder, target, &changed))
            .collect();
        let reject = match run(&fixture, &identity("cog-conflict"), &diverged).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("the conflicting batch was accepted"),
        };
        assert_eq!(
            (reject.code, reason(&reject)),
            (
                spoke_operations::SpokeRejectCode::IdempotencyConflict,
                Some("REQUEST_DIGEST_MISMATCH")
            )
        );
        let records: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM cognition_records WHERE collection = ? AND entry_id = ?",
        )
        .bind(COLLECTION)
        .bind(CARRIER)
        .fetch_one(
            &mut *fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("records");
        assert_eq!(records, 1, "nothing was appended twice");
    }
}

mod cross {
    use super::*;

    use std::sync::Arc;
    use std::time::Duration;

    use async_trait::async_trait;
    use mindcore_base::boundary::CallerId;
    use mindcore_base::ids::MindId;
    use mindcore_runtime::spoke::entry::batch::{
        cognition, documents, facts, memory, BatchIdentity, CognitionItem, DocumentItem, FactItem,
        MemoryItem,
    };
    use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
    use mindcore_runtime::spoke::entry::TenantRepos;
    use mindcore_runtime::spoke::{MemoryAdapter, MemoryWorkflowBinding, MindKnowledgePort};
    use mindcore_spi::knowledge::DocumentStore;
    use mindcore_spi::{
        Evidence, MindCapabilities, PolicyDecision, PolicyHook, Reasoner, SettlementDraft,
        SpiError, SpiMindWorkflows, StructuredReasonRequest,
    };
    use mindcore_sqlite::minds::knowledge_collection_of;
    use mindcore_sqlite::ConnectionHandle;
    use mindcore_sqlite::{bind_caller, RoutedKnowledgeStore, TenantAuthorities, TenantDb};
    use serde_json::json;
    use spoke_schemas::{Principal, Scope};
    use tempfile::TempDir;

    const MIND: &str = "spc_batch_cross";
    const TENANT: &str = "acme";
    const PRINCIPAL: &str = "p_cross";
    const SESSION: &str = "1733020800000000000-1";
    const SUBJECT: &str = "subj_cross";
    const CARRIER: &str = "ke_cross";
    const NOW: &str = "2026-12-03T00:00:00.000Z";

    struct Fixture {
        _dir: TempDir,
        db: Arc<TenantDb>,
        connection: ConnectionHandle,
        port: MindKnowledgePort,
        split: Arc<SplitKnowledgePort>,
        repos: Arc<TenantRepos>,
        workflows: SpiMindWorkflows,
    }

    async fn open() -> Fixture {
        let dir = TempDir::new().expect("dir");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(dir.path().join("authority")).await,
            "authority",
        ));
        let db = expect_ok(authorities.for_tenant(TENANT).await, "tenant");
        let mut lease_of_tx = db
            .connection
            .acquire()
            .await
            .expect("the tenant's connection");
        let mut tx = lease_of_tx
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin");
        expect_ok(
            mindcore_sqlite::minds::create(
                &mut tx,
                &mindcore_sqlite::minds::CreateMind {
                    mind_id: Some(MindId::new(MIND)),
                    display_name: None,
                    owner: CallerId::new(PRINCIPAL),
                },
            )
            .await,
            "the Mind",
        );
        tx.commit().await.expect("commit");
        drop(lease_of_tx);
        let collection = knowledge_collection_of(&MindId::new(MIND));
        sqlx::query(
            "INSERT INTO memory_subjects \
             (space_id, subject_id, kind_ns, kind_id, status, fenced_contexts_json, revision, \
              created_at) VALUES (?, ?, NULL, NULL, 'active', '[]', 1, ?)",
        )
        .bind(MIND)
        .bind(SUBJECT)
        .bind(NOW)
        .execute(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("subject");
        sqlx::query(
            "INSERT INTO memory_records \
             (record_id, space_id, subject_id, kind, content_json, scope_visibility, \
              scope_context_id, provenance_json, import_ref_json, occurred_at, tombstone_json, \
              revision, created_at, updated_at) \
             VALUES ('rec_cross', ?, ?, 'fact', ?, 'shared', NULL, ?, NULL, NULL, NULL, 1, ?, ?)",
        )
        .bind(MIND)
        .bind(SUBJECT)
        .bind(json!({ "text": "the cross-family gate test passed" }).to_string())
        .bind(
            json!({
                "source_context_ids": [],
                "anchors": [{
                    "schema_version": 1,
                    "source_id": "docs/cross",
                    "extensions": { "mindcore": { "quote_span": { "start": 0, "end": 5 } } }
                }],
                "captured_by": "adapter",
                "captured_at": NOW
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("record");
        sqlx::query(
            "INSERT INTO knowledge_entries \
             (collection, entry_id, revision, payload, created_at, updated_at) \
             VALUES (?, ?, 1, ?, ?, ?)",
        )
        .bind(&collection)
        .bind(CARRIER)
        .bind(
            json!({
                "schema_version": 1,
                "entry_id": CARRIER,
                "entry_type": "character",
                "canonical_name": "ke_cross carrier",
                "status": "confirmed",
                "revision": 1,
                "body": {},
                "extensions": {}
            })
            .to_string(),
        )
        .bind(NOW)
        .bind(NOW)
        .execute(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("carrier");
        sqlx::query("UPDATE minds SET carrier_entry_id = ? WHERE space_id = ?")
            .bind(CARRIER)
            .bind(MIND)
            .execute(
                &mut *db
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("the carrier route");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
              shared_access, expires_at, revoked_at, revision, created_at) \
             VALUES ('grt_cross', ?, NULL, ?, ?, '[]', 1, NULL, NULL, 1, ?)",
        )
        .bind(MIND)
        .bind(PRINCIPAL)
        .bind(
            json!([
                "knowledge_read",
                "knowledge_write",
                "capture",
                "review",
                "records_write",
                "recall"
            ])
            .to_string(),
        )
        .bind(NOW)
        .execute(
            &mut *db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection"),
        )
        .await
        .expect("grant");
        expect_ok(
            mindcore_sqlite::entry::activate(&db.connection).await,
            "activation",
        );
        let legacy = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let legacy_store: Arc<dyn ScopedKnowledgeBoundary> = legacy.clone();
        let revocation: Arc<dyn mindcore_base::knowledge::KnowledgeRevocation + Send + Sync> =
            legacy.clone();
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            legacy_store,
            Arc::clone(&repos),
        ));
        let store: Arc<dyn ScopedKnowledgeBoundary> = split.clone();
        let port = MindKnowledgePort::new(
            Arc::clone(&authorities),
            Arc::clone(&repos),
            store,
            revocation,
        );
        let workflows =
            SpiMindWorkflows::new(MemoryWorkflowBinding::new(db.connection.clone(), true));
        Fixture {
            _dir: dir,
            connection: db.connection.clone(),
            db,
            port,
            split,
            repos,
            workflows,
        }
    }

    fn scope() -> Scope {
        let mut scope: Scope = serde_json::from_value(json!({ "scope_id": MIND })).expect("scope");
        bind_caller(&mut scope, PRINCIPAL, TENANT, SESSION);
        scope
    }

    fn principal() -> Principal {
        serde_json::from_value(json!({ "principal_id": PRINCIPAL, "extensions": {} }))
            .expect("principal")
    }

    fn batch(family: Family) -> BatchIdentity {
        BatchIdentity {
            batch_id: "cross".to_owned(),
            family,
            correction_round: 0,
        }
    }

    fn doc(entry_id: &str) -> DocumentItem<'static> {
        DocumentItem {
            item_id: "d-1".to_owned(),
            entry: serde_json::from_value(json!({
                "schema_version": 1,
                "entry_id": entry_id,
                "entry_type": "spec",
                "canonical_name": "cross document",
                "status": "confirmed",
                "body": {},
                "extensions": {},
            }))
            .expect("entry"),
            collection: None,
            base: None,
            bytes: Some(
                format!(
                    "---\ncanonical_path: docs/{entry_id}\nsummary: Cross\n---\n\n# Cross\n\n\
                     ## rule {{#rule kind=note}}\n\ncross-family\n"
                )
                .into_bytes(),
            ),
        }
    }

    fn fact() -> FactItem {
        FactItem {
            item_id: "f-1".to_owned(),
            entry: serde_json::from_value(json!({
                "schema_version": 1,
                "entry_id": "fact_cross",
                "entry_type": "fact",
                "canonical_name": "cross fact",
                "status": "confirmed",
                "body": { "summary": "cross" },
                "extensions": {},
                "source_anchor": {
                    "schema_version": 1,
                    "source_id": "docs/cross",
                    "extensions": { "mindcore": {} },
                },
            }))
            .expect("fact"),
            base: None,
        }
    }

    fn memory_item() -> MemoryItem {
        MemoryItem {
            item_id: "m-1".to_owned(),
            content: json!({ "text": "the cross-family gate is closed at dusk" }),
            kind_hint: Some(serde_json::json!("episode")),
            occurred_at: None,
            source_id: "docs/cross".to_owned(),
            quote_span: json!({ "start": 0, "end": 5 }),
        }
    }

    static EVIDENCE: [Evidence<'static>; 1] = [Evidence {
        id: "ev_cross",
        text: "the cross-family gate test passed",
    }];

    struct Reasoner0;

    #[async_trait]
    impl Reasoner for Reasoner0 {
        async fn reason_structured(
            &self,
            _request: StructuredReasonRequest<'_>,
        ) -> Result<serde_json::Value, SpiError> {
            Ok(json!({
                "recommendation": { "kind": "promote", "target_kind": "adr" },
                "rationale": "the cross-family gate test passed",
                "evidence_ids": ["ev_cross"],
                "record_ids": ["rec_cross"],
                "record": {
                    "kind": "belief",
                    "order": 1,
                    "q": {
                        "value": 0.7,
                        "assertion": "belief_attribution",
                        "method": "single_self_report",
                        "calibration": "uncalibrated"
                    },
                    "assessor_role": "holder_self_report",
                    "basis": {
                        "kind": "evidence",
                        "evidence": [{
                            "kind": "memory_record",
                            "namespace": "mindcore",
                            "id": "rec_cross"
                        }]
                    }
                }
            }))
        }
    }

    struct AutoPolicy;

    #[async_trait]
    impl PolicyHook for AutoPolicy {
        async fn evaluate_settlement(
            &self,
            _draft: SettlementDraft<'_>,
        ) -> Result<PolicyDecision, SpiError> {
            Ok(PolicyDecision::AutoSettle)
        }
    }

    #[tokio::test]
    async fn one_batch_id_answers_four_independent_receipts() {
        let fixture = open().await;

        let documents = expect_ok(
            documents(
                &fixture.split,
                &scope(),
                &batch(Family::Documents),
                &[doc("spec.cross")],
                None,
            )
            .await,
            "documents",
        );
        let facts = expect_ok(
            facts(&fixture.port, &scope(), &batch(Family::Facts), &[fact()]).await,
            "facts",
        );
        let adapter = MemoryAdapter::new(true);
        let memory = {
            let mut lease_of_tx = fixture
                .connection
                .acquire()
                .await
                .expect("the tenant's connection");
            let mut tx = lease_of_tx
                .begin_with("BEGIN IMMEDIATE")
                .await
                .expect("memory begin");
            let receipt = expect_ok(
                memory(
                    &adapter,
                    &mut tx,
                    &principal(),
                    &batch(Family::Memory),
                    MIND,
                    SUBJECT,
                    &json!({ "visibility": "shared" }),
                    &[memory_item()],
                )
                .await,
                "memory",
            );
            tx.commit().await.expect("memory commit");
            drop(lease_of_tx);
            receipt
        };
        let holder: spoke_schemas::data::cognition::CognitionReference =
            serde_json::from_value(json!({
                "kind": "knowledge_entry",
                "namespace": "mindcore",
                "id": CARRIER
            }))
            .expect("holder");
        let target: spoke_schemas::data::cognition::CognitionTarget =
            serde_json::from_value(json!({
                "carrier": { "kind": "knowledge_entry", "namespace": "mindcore", "id": CARRIER },
                "target_id": "prop_cross",
                "kind": "proposition"
            }))
            .expect("target");
        let items = vec![CognitionItem {
            item_id: "c-1".to_owned(),
            request: mindcore_spi::DeliberateRequest {
                space_id: MIND,
                subject_id: Some(SUBJECT),
                assessment_context_id: None,
                holder: &holder,
                target: &target,
                evidence: &EVIDENCE,
                timeout: Duration::from_secs(30),
            },
        }];
        let reasoner = Reasoner0;
        let policy = AutoPolicy;
        let caps = MindCapabilities {
            services: bare_services(),
            router: None,
            reasoner: Some(&reasoner),
            policy_hook: Some(&policy),
            ..bare_caps()
        };
        let cognition = expect_ok(
            cognition(
                &fixture.workflows,
                &fixture.db,
                &principal(),
                &batch(Family::Cognition),
                &items,
                None,
                &caps,
            )
            .await,
            "cognition",
        );

        for receipt in [&documents, &facts, &memory, &cognition] {
            assert_eq!(receipt.state, BatchState::Committed, "{receipt:?}");
            assert_eq!(receipt.n, 1);
        }
        assert_eq!(documents.family, Family::Documents);
        assert_eq!(facts.family, Family::Facts);
        assert_eq!(memory.family, Family::Memory);
        assert_eq!(cognition.family, Family::Cognition);
        assert_eq!(
            (documents.mode, memory.mode, cognition.mode),
            (Mode::Gate, Mode::Sequential, Mode::Sequential)
        );

        let collection = knowledge_collection_of(&MindId::new(MIND));
        let store = expect_ok(fixture.repos.for_tenant(TENANT).await, "the store");
        let head = store
            .head(&mindcore_spi::knowledge::DocumentRef {
                collection: collection.clone(),
                entry_id: "spec.cross".to_owned(),
            })
            .await
            .expect("the document head")
            .expect("the document exists");
        assert_eq!(head.version, 1);
        let fact_row: i64 = sqlx::query_scalar(
            "SELECT revision FROM knowledge_entries WHERE collection = ? AND entry_id = 'fact_cross'",
        )
        .bind(&collection)
        .fetch_one(&mut *fixture.connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the fact row");
        assert_eq!(fact_row, 1);
        let candidates: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_candidates")
            .fetch_one(
                &mut *fixture
                    .connection
                    .acquire()
                    .await
                    .expect("the tenant's connection"),
            )
            .await
            .expect("candidates");
        assert_eq!(candidates, 1);
        let records: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM cognition_records WHERE entry_id = ?")
                .bind(CARRIER)
                .fetch_one(
                    &mut *fixture
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("cognition records");
        assert_eq!(records, 1);
    }
}
