//! One end-to-end lifecycle over one store: history replay, adoption provenance and supersede.
//!
//! Each capability is proven alone elsewhere. This target proves they still agree when they run
//! in sequence over the same entry, and that every refusal leaves the stored state untouched.

use std::collections::HashMap;
use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mindcore_base::cognition::CARRIER_NAMESPACE;
use mindcore_base::knowledge::{adoption_anchor_parts, KnowledgeScope};
use mindcore_spi::{adopt_knowledge_entry, AdoptionOutcome};
use mindcore_sqlite::{
    append_cognition, prune_entry_history, ConnectionHandle, ConnectionLease, MindStore,
    PruneReport, RoutedKnowledgeStore, TenantAuthorities,
};
use serde_json::{json, Map, Value};
use spoke_operations::{
    revision_snapshots_equal_canonical, HistoryPort, HistoryRevisionList, JsonPatchOp,
    JsonPatchOperation, KnowledgeEntryPort, SpokeReject, SpokeRejectCode, SpokeResult,
};
use spoke_schemas::data::revision_snapshot::RevisionSnapshotSnapshot;
use spoke_schemas::knowledge_entry::{
    KnowledgeEntryBody, KnowledgeEntryCanonicalName, KnowledgeEntryDisclosure,
    KnowledgeEntryModulesKey, KnowledgeEntryModulesValue, KnowledgeEntryOwner,
};
use spoke_schemas::{KnowledgeEntry, Principal, Scope};
use sqlx::Connection as _;

static SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// The scope id naming the shared source collection this lifecycle reads from.
const SHARED_SCOPE: &str = "spc_shared";
/// The tenant every fixture scope binds, and the session its binding carries.
const TENANT: &str = "acme";
const SESSION: &str = "1733020800000000000-1";

fn database_path(label: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("system clock before the epoch")
        .as_nanos();
    std::env::temp_dir().join(format!(
        "mindcore-lifecycle-{}-{label}-{nanos}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ))
}

/// The Mind registry row the served face resolves its route from: the space row, then the
/// registry row naming the collection and a live entry of it.
async fn register_mind(
    connection: &ConnectionHandle,
    space_id: &str,
    collection: &str,
    carrier: &str,
) {
    let mut lease = connection.acquire().await.expect("the store's connection");
    sqlx::query(
        "INSERT INTO memory_spaces \
         (space_id, display_name, authority_host_id, authority_generation, status, revision, \
          created_at) \
         VALUES (?, NULL, 'host_1', 1, 'active', 1, '2026-11-26T09:00:00.000Z')",
    )
    .bind(space_id)
    .execute(&mut *lease)
    .await
    .expect("seed the mind's space row");
    sqlx::query(
        "INSERT INTO minds (space_id, knowledge_collection, carrier_entry_id) VALUES (?, ?, ?)",
    )
    .bind(space_id)
    .bind(collection)
    .bind(carrier)
    .execute(&mut *lease)
    .await
    .expect("seed the mind registry row");
}

fn remove_database(path: &Path) {
    let _ = std::fs::remove_file(path);
    for suffix in ["-wal", "-shm"] {
        let mut sibling = path.as_os_str().to_os_string();
        sibling.push(suffix);
        let _ = std::fs::remove_file(PathBuf::from(sibling));
    }
}

fn entry_with(entry_id: &str, summary: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody {
            summary: Some(summary.to_string()),
            ..KnowledgeEntryBody::default()
        },
        canonical_name: KnowledgeEntryCanonicalName::try_from(format!("{entry_id} name"))
            .expect("non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_string(),
        entry_type: "location".to_string(),
        extensions: HashMap::new(),
        modules: HashMap::new(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("non-zero wire baseline"),
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            }))
            .expect("a valid Fact source anchor"),
        ),
        status: "confirmed".to_string(),
        updated_at: None,
    }
}

/// An entry submitting the cognition envelope with `records` inline.
fn cognition_entry(entry_id: &str, summary: &str, records: Vec<Value>) -> KnowledgeEntry {
    let mut entry = entry_with(entry_id, summary);
    entry.modules.insert(
        cognition_module_key(),
        knowledge_module(json!({
            "records": records,
            "world_facts": [],
            "extensions": {},
        })),
    );
    entry
}

/// An owner-private entry: the viewpoint-free disclosure predicate hides it.
fn private_entry(entry_id: &str, summary: &str) -> KnowledgeEntry {
    let mut entry = entry_with(entry_id, summary);
    entry.disclosure =
        Some(KnowledgeEntryDisclosure::from_str("owner-private").expect("non-empty disclosure"));
    entry.owner = Some(KnowledgeEntryOwner::try_from("kb_mira").expect("non-empty owner"));
    entry
}

/// One current-view belief record held by `holder`: the shape a carrier write accepts.
fn belief(holder: &str, record_id: &str) -> Value {
    json!({
        "kind": "belief",
        "order": 1,
        "record_id": record_id,
        "holder": {
            "kind": "knowledge_entry",
            "id": holder,
            "namespace": CARRIER_NAMESPACE,
        },
        "target": {
            "carrier": {
                "kind": "knowledge_entry",
                "id": holder,
                "namespace": CARRIER_NAMESPACE,
            },
            "target_id": "prop_north_gate_closed",
            "kind": "proposition",
        },
        "assessor": {
            "kind": "knowledge_entry",
            "id": holder,
            "namespace": CARRIER_NAMESPACE,
        },
        "assessor_role": "holder_self_report",
        "basis": {
            "kind": "evidence",
            "evidence": [{
                "kind": "memory_record",
                "id": "mem_hearsay",
                "namespace": CARRIER_NAMESPACE,
            }],
        },
        "assessment_context": {"context_id": "ctx_dusk_at_the_gate"},
        "effective_at": "2026-11-19T18:00:00Z",
        "assessed_at": "2026-11-19T18:05:00Z",
        "view": "current",
        "q": {
            "value": 0.4,
            "assertion": "belief_attribution",
            "method": "single_self_report",
            "calibration": "uncalibrated",
        },
        "extensions": {},
    })
}

fn cognition_module_key() -> KnowledgeEntryModulesKey {
    KnowledgeEntryModulesKey::try_from("cognition").expect("valid module key")
}

fn knowledge_module(module: Value) -> KnowledgeEntryModulesValue {
    KnowledgeEntryModulesValue::from(
        module
            .as_object()
            .expect("module fixture is an object")
            .clone(),
    )
}

fn module_of(entry: &KnowledgeEntry) -> Option<&Map<String, Value>> {
    match entry.modules.get(&cognition_module_key()) {
        Some(KnowledgeEntryModulesValue::Object(module)) => Some(module),
        _ => None,
    }
}

fn record_ids(entry: &KnowledgeEntry) -> Vec<String> {
    module_of(entry)
        .and_then(|module| module.get("records"))
        .and_then(Value::as_array)
        .map(|records| {
            records
                .iter()
                .filter_map(|record| {
                    record
                        .get("record_id")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn summary_of(entry: &KnowledgeEntry) -> Option<&str> {
    entry.body.summary.as_deref()
}

fn as_json(entry: &KnowledgeEntry) -> Value {
    serde_json::to_value(entry).expect("entry serializes")
}

fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: unexpectedly rejected with {reject:?}"),
    }
}

fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeRejectCode {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly accepted with {value:?}"),
        SpokeResult::Reject(reject) => reject.code,
    }
}

fn expect_revision_absent<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::KnowledgeEntryNotFound,
                "{context}"
            );
            assert_eq!(
                reject.message, "knowledge entry revision not found",
                "{context}"
            );
            assert!(
                reject.details.is_none(),
                "{context}: an absent revision carries no details"
            );
        }
    }
}

fn expect_source_absent(result: SpokeResult<AdoptionOutcome>, context: &str) {
    match result {
        SpokeResult::Ok(outcome) => panic!("{context}: unexpectedly adopted {outcome:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::NotFound, "{context}");
            assert_eq!(
                reject.message, "source knowledge entry not found",
                "{context}"
            );
            assert!(
                reject.details.is_none(),
                "{context}: a generic absence carries no details"
            );
        }
    }
}

fn expect_history_truncated<T: std::fmt::Debug>(result: SpokeResult<T>, floor: i64, context: &str) {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::HistoryTruncated, "{context}");
            assert_eq!(
                reject.message, "knowledge entry revision was pruned",
                "{context}"
            );
            assert_eq!(
                reject
                    .details
                    .as_ref()
                    .and_then(|details| details.get("floor_revision")),
                Some(&Value::from(floor)),
                "{context}: the truncation refusal names the retained floor"
            );
        }
    }
}

async fn hold(connection: &ConnectionHandle) -> ConnectionLease {
    connection.acquire().await.expect("the store's connection")
}

async fn history_floor(connection: &ConnectionHandle, collection: &str, entry_id: &str) -> i64 {
    let mut lease = hold(connection).await;
    sqlx::query_scalar(
        "SELECT history_floor_revision FROM knowledge_entries \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut *lease)
    .await
    .expect("stored history floor")
}

async fn seed_history_floor(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
    floor: i64,
) {
    let mut lease = hold(connection).await;
    sqlx::query(
        "UPDATE knowledge_entries SET history_floor_revision = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(floor)
    .bind(collection)
    .bind(entry_id)
    .execute(&mut *lease)
    .await
    .expect("seed a history floor");
}

async fn checkpoint_revisions(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
) -> Vec<i64> {
    let mut lease = hold(connection).await;
    sqlx::query_scalar(
        "SELECT revision FROM knowledge_entry_revisions \
         WHERE collection = ? AND entry_id = ? ORDER BY revision ASC",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_all(&mut *lease)
    .await
    .expect("stored checkpoint revisions")
}

const REVISION_ONE: &str = "the north gate shuts after dusk";
const REVISION_TWO: &str = "the north gate shuts after dusk; a keeper walks it";
const REVISION_THREE: &str =
    "the north gate shuts after dusk; a keeper walks it; the key hangs at the mill";

#[tokio::test]
async fn knowledge_lifecycle_preserves_history_and_adopted_provenance() {
    let path = database_path("lifecycle");
    let store = MindStore::open(&path).await.expect("open store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let personal = store.knowledge(KnowledgeScope::new("wren"));

    let created = expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-a", REVISION_ONE), None)
            .await,
        "create entry-a",
    );
    assert_eq!(created.revision, Some(1));
    assert!(
        record_ids(&created).is_empty(),
        "the first revision carries no cognition record"
    );

    let second = expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry("entry-a", REVISION_TWO, vec![belief("entry-a", "cog_one")]),
                Some(1),
            )
            .await,
        "second revision",
    );
    assert_eq!(second.revision, Some(2));

    let third = expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-a",
                    REVISION_THREE,
                    vec![belief("entry-a", "cog_one"), belief("entry-a", "cog_two")],
                ),
                Some(2),
            )
            .await,
        "third revision",
    );
    assert_eq!(third.revision, Some(3));

    assert_eq!(
        expect_reject(
            shared
                .put_knowledge_entry(entry_with("entry-a", "a second gate"), None)
                .await,
            "a second create over the same id",
        ),
        SpokeRejectCode::KnowledgeEntryAlreadyExists
    );
    assert_eq!(
        expect_reject(
            shared
                .put_knowledge_entry(
                    cognition_entry(
                        "entry-a",
                        "a stale edit",
                        vec![belief("entry-a", "cog_one"), belief("entry-a", "cog_two"),],
                    ),
                    Some(1),
                )
                .await,
            "a stale conditional write",
        ),
        SpokeRejectCode::StoredRevisionStale
    );
    let head = expect_ok(
        shared.get_knowledge_entry("entry-a").await,
        "read the head after two refusals",
    );
    assert_eq!(head.revision, Some(3));
    assert_eq!(summary_of(&head), Some(REVISION_THREE));
    assert_eq!(record_ids(&head), vec!["cog_one", "cog_two"]);

    let source_before = expect_ok(
        shared.get_knowledge_entry("entry-a").await,
        "read the source before adoption",
    );
    let copy = match expect_ok(
        adopt_knowledge_entry(&shared, &personal, SHARED_SCOPE, "entry-a", "entry-a", 3).await,
        "adoption at revision 3",
    ) {
        AdoptionOutcome::Created(copy) => copy,
        other => panic!("the first adoption must create the copy, got {other:?}"),
    };
    assert_eq!(copy.entry_id, "entry-a");
    assert_eq!(copy.revision, Some(1));
    assert_eq!(summary_of(&copy), Some(REVISION_THREE));
    assert!(
        module_of(&copy).is_none(),
        "the copy drops the cognition module rather than carrying an empty one"
    );
    assert_eq!(
        adoption_anchor_parts(&copy),
        Some((SHARED_SCOPE, "entry-a", 3)),
        "the anchor records the id and the exact copied revision"
    );
    assert_eq!(
        expect_ok(
            shared.resolve_adoption_anchor(&copy).await,
            "the anchor of a live source"
        ),
        "entry-a"
    );
    assert_eq!(
        as_json(&expect_ok(
            shared.get_knowledge_entry("entry-a").await,
            "read the source after adoption"
        )),
        as_json(&source_before),
        "adoption only reads its source row"
    );

    let repeat = match expect_ok(
        adopt_knowledge_entry(&shared, &personal, SHARED_SCOPE, "entry-a", "entry-a", 3).await,
        "repeat adoption at the adopted revision",
    ) {
        AdoptionOutcome::AlreadyPresent(existing) => existing,
        other => panic!("a repeat must return the stored copy, got {other:?}"),
    };
    assert_eq!(as_json(&repeat), as_json(&copy));
    assert_eq!(
        expect_ok(
            personal.list_entries().await,
            "list the personal collection"
        )
        .len(),
        1,
        "no repeat claimed the destination slot twice"
    );
    assert_eq!(
        as_json(&expect_ok(
            shared.get_knowledge_entry("entry-a").await,
            "read the source after the repeat adoption"
        )),
        as_json(&source_before),
        "a repeat adoption only reads its source row"
    );

    expect_ok(
        shared
            .put_knowledge_entry(
                entry_with("entry-b", "the mill door replaces the gate"),
                None,
            )
            .await,
        "seed entry-b",
    );
    assert_eq!(
        expect_ok(
            shared.supersede_entry("entry-a", 3, "entry-b").await,
            "supersede entry-a with entry-b"
        ),
        4,
        "the source advances one revision for its marker"
    );

    match shared.get_knowledge_entry("entry-a").await {
        SpokeResult::Ok(value) => panic!("default read of a superseded entry returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
            assert_eq!(
                reject.message,
                "no knowledge entry entry-a in collection shared"
            );
            assert!(reject.details.is_none());
        }
    }
    let listed = expect_ok(shared.list_entries().await, "list after the supersede");
    assert_eq!(
        listed
            .iter()
            .map(|entry| entry.entry_id.as_str())
            .collect::<Vec<_>>(),
        ["entry-b"],
        "the list omits the superseded row"
    );

    let marked = expect_ok(
        shared.get_entry_including_superseded("entry-a").await,
        "explicit read of a superseded entry",
    );
    assert_eq!(marked.superseded_by.as_deref(), Some("entry-b"));
    assert_eq!(marked.entry.revision, Some(4));
    assert_eq!(summary_of(&marked.entry), Some(REVISION_THREE));
    assert_eq!(record_ids(&marked.entry), vec!["cog_one", "cog_two"]);

    match shared
        .put_knowledge_entry(
            cognition_entry(
                "entry-a",
                "an edit after the supersede",
                vec![belief("entry-a", "cog_one"), belief("entry-a", "cog_two")],
            ),
            Some(3),
        )
        .await
    {
        SpokeResult::Ok(value) => panic!("a write to a superseded entry returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::NotAuthorized);
            assert!(
                reject.details.is_none(),
                "the retired refusal leaks no marker or CAS detail"
            );
        }
    }
    assert_eq!(
        expect_ok(
            shared.get_entry_including_superseded("entry-a").await,
            "explicit read after the refused write"
        )
        .entry
        .revision,
        Some(4)
    );

    expect_source_absent(
        adopt_knowledge_entry(&shared, &personal, SHARED_SCOPE, "entry-a", "entry-a", 3).await,
        "adopting a superseded source",
    );
    expect_source_absent(
        adopt_knowledge_entry(
            &shared,
            &personal,
            SHARED_SCOPE,
            "entry-never-seeded",
            "entry-never-seeded",
            1,
        )
        .await,
        "adopting a missing source",
    );
    let marked_after = expect_ok(
        shared.get_entry_including_superseded("entry-a").await,
        "explicit read after the refused adoption attempts",
    );
    assert_eq!(marked_after.entry.entry_id, "entry-a");
    assert_eq!(
        as_json(&marked_after.entry),
        as_json(&marked.entry),
        "a refused adoption never touches its superseded source"
    );
    assert_eq!(
        marked_after.superseded_by, marked.superseded_by,
        "a refused adoption never moves the source's marker"
    );

    let mut marked_head = third.clone();
    marked_head.revision = Some(4);
    for (revision, expected) in [
        (1, as_json(&created)),
        (2, as_json(&second)),
        (3, as_json(&third)),
        (4, as_json(&marked_head)),
    ] {
        let replayed = expect_ok(
            shared.get_entry_at_revision("entry-a", revision).await,
            "replay an assigned revision",
        );
        assert_eq!(
            as_json(&replayed),
            expected,
            "revision {revision} replays its whole payload and every cognition record"
        );
    }
    expect_revision_absent(
        shared.get_entry_at_revision("entry-a", 5).await,
        "a revision the refused write never created",
    );

    assert_eq!(
        adoption_anchor_parts(&copy),
        Some((SHARED_SCOPE, "entry-a", 3)),
        "the supersede does not rewrite the anchor's recorded revision"
    );
    assert_eq!(
        expect_ok(
            shared.resolve_adoption_anchor(&copy).await,
            "the anchor after the supersede"
        ),
        "entry-b"
    );
    assert_eq!(
        as_json(&expect_ok(
            personal.get_knowledge_entry("entry-a").await,
            "read the adopted copy back"
        )),
        as_json(&copy),
        "the copy itself never moves with its source"
    );
    assert_eq!(
        expect_ok(personal.list_entries().await, "list after the supersede").len(),
        1,
        "the personal collection still holds exactly the one copy"
    );

    expect_ok(
        shared
            .put_knowledge_entry(private_entry("entry-p", "mira's private notes"), None)
            .await,
        "seed an owner-private entry",
    );
    expect_source_absent(
        adopt_knowledge_entry(&shared, &personal, SHARED_SCOPE, "entry-p", "entry-p", 1).await,
        "adopting an owner-private entry",
    );
    let copy_after = expect_ok(
        personal.get_knowledge_entry("entry-a").await,
        "read the adopted copy after every refusal",
    );
    assert_eq!(
        as_json(&copy_after),
        as_json(&copy),
        "a refused adoption leaves the destination copy unchanged"
    );
    assert_eq!(
        adoption_anchor_parts(&copy_after),
        Some((SHARED_SCOPE, "entry-a", 3)),
        "a refused adoption leaves the destination anchor unchanged"
    );
    assert_eq!(
        expect_ok(
            personal.list_entries().await,
            "list after the refused adoption"
        )
        .len(),
        1,
        "a refused adoption writes no personal row"
    );
    expect_revision_absent(
        shared.get_entry_at_revision("entry-a", 5).await,
        "a revision the entry never held",
    );
    expect_revision_absent(
        shared.get_entry_at_revision("entry-b", 2).await,
        "a revision of a live entry that never existed",
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn knowledge_history_floor_refuses_pruned_revisions_across_reopen() {
    let path = database_path("floor");
    remove_database(&path);
    let store = MindStore::open(&path).await.expect("open store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));

    let created = expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-f", REVISION_ONE), None)
            .await,
        "create entry-f",
    );
    let second = expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry("entry-f", REVISION_TWO, vec![belief("entry-f", "cog_one")]),
                Some(1),
            )
            .await,
        "second revision",
    );
    let third = expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-f",
                    REVISION_THREE,
                    vec![belief("entry-f", "cog_one"), belief("entry-f", "cog_two")],
                ),
                Some(2),
            )
            .await,
        "third revision",
    );

    let pool = store.connection();
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 1);

    for (revision, expected) in [
        (1, as_json(&created)),
        (2, as_json(&second)),
        (3, as_json(&third)),
    ] {
        assert_eq!(
            as_json(&expect_ok(
                shared.get_entry_at_revision("entry-f", revision).await,
                "replay at the default floor"
            )),
            expected,
            "revision {revision} replays unchanged at the default floor"
        );
    }

    seed_history_floor(&pool, "shared", "entry-f", 2).await;

    expect_history_truncated(
        shared.get_entry_at_revision("entry-f", 1).await,
        2,
        "a revision below the seeded floor",
    );

    for (revision, expected) in [(2, as_json(&second)), (3, as_json(&third))] {
        assert_eq!(
            as_json(&expect_ok(
                shared.get_entry_at_revision("entry-f", revision).await,
                "replay at the seeded floor"
            )),
            expected,
            "revision {revision} replays unchanged above the floor"
        );
    }

    let fourth = expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-f",
                    "the mill door is barred",
                    vec![belief("entry-f", "cog_one"), belief("entry-f", "cog_two")],
                ),
                Some(3),
            )
            .await,
        "fourth revision",
    );
    assert_eq!(fourth.revision, Some(4));
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 2);

    expect_revision_absent(
        shared.get_entry_at_revision("entry-f", 0).await,
        "revision zero",
    );
    expect_revision_absent(
        shared.get_entry_at_revision("entry-f", u64::MAX).await,
        "a revision outside the representable range",
    );
    expect_revision_absent(
        shared.get_entry_at_revision("entry-never-seeded", 2).await,
        "a missing entry",
    );
    expect_revision_absent(
        shared.get_entry_at_revision("entry-f", 5).await,
        "a revision above the live one",
    );

    drop(pool);
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    assert_eq!(
        history_floor(&store.connection(), "shared", "entry-f").await,
        2
    );
    expect_history_truncated(
        shared.get_entry_at_revision("entry-f", 1).await,
        2,
        "a pruned revision after reopen",
    );
    assert_eq!(
        as_json(&expect_ok(
            shared.get_entry_at_revision("entry-f", 2).await,
            "a checkpoint above the floor after reopen"
        )),
        as_json(&second)
    );
    assert_eq!(
        as_json(&expect_ok(
            shared.get_entry_at_revision("entry-f", 4).await,
            "the live revision after reopen"
        )),
        as_json(&fourth)
    );
    expect_revision_absent(
        shared.get_entry_at_revision("entry-f", 5).await,
        "a revision above the live one after reopen",
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn knowledge_prune_bounds_history_and_keeps_replay_above_the_floor() {
    let path = database_path("prune");
    remove_database(&path);
    let store = MindStore::open(&path).await.expect("open store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-f", REVISION_ONE), None)
            .await,
        "create entry-f",
    );
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry("entry-f", REVISION_TWO, vec![belief("entry-f", "cog_one")]),
                Some(1),
            )
            .await,
        "second revision",
    );
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-f",
                    REVISION_THREE,
                    vec![belief("entry-f", "cog_one"), belief("entry-f", "cog_two")],
                ),
                Some(2),
            )
            .await,
        "third revision",
    );
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-f",
                    "the north gate reopens at dawn",
                    vec![belief("entry-f", "cog_one"), belief("entry-f", "cog_two")],
                ),
                Some(3),
            )
            .await,
        "fourth revision",
    );

    let pool = store.connection();
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-f").await,
        [1, 2, 3]
    );
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 1);

    let mut replay_before = Vec::new();
    for revision in 2..=4 {
        replay_before.push((
            revision,
            as_json(&expect_ok(
                shared.get_entry_at_revision("entry-f", revision).await,
                "replay before the prune",
            ))
            .to_string(),
        ));
    }

    let pruned: PruneReport = expect_ok(
        shared.prune_history("entry-f", 2).await,
        "prune to the two newest checkpoints",
    );
    assert_eq!(pruned.deleted, 1);
    assert_eq!(pruned.floor, Some(2));
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 2);
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-f").await,
        [2, 3],
        "the prune deletes exactly the checkpoints below the new floor"
    );

    for (revision, expected) in replay_before {
        assert_eq!(
            as_json(&expect_ok(
                shared.get_entry_at_revision("entry-f", revision).await,
                "replay above the new floor"
            ))
            .to_string(),
            expected,
            "revision {revision} replays exactly as it did before the prune"
        );
    }
    expect_history_truncated(
        shared.get_entry_at_revision("entry-f", 1).await,
        2,
        "the revision just below the new floor",
    );

    let repeated = expect_ok(
        shared.prune_history("entry-f", 2).await,
        "a repeated prune with the same window",
    );
    assert_eq!(repeated.deleted, 0);
    assert_eq!(repeated.floor, None);
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 2);
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-f").await,
        [2, 3]
    );

    assert_eq!(
        expect_reject(
            shared.prune_history("entry-f", 0).await,
            "a prune that keeps no checkpoint"
        ),
        SpokeRejectCode::InvalidInput
    );
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 2);
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-f").await,
        [2, 3]
    );

    match shared.prune_history("entry-never-seeded", 1).await {
        SpokeResult::Ok(report) => panic!("a missing entry was pruned with {report:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
            assert_eq!(
                reject.message,
                "no knowledge entry entry-never-seeded in collection shared"
            );
            assert!(reject.details.is_none());
        }
    }

    expect_ok(
        shared
            .put_knowledge_entry(
                entry_with("entry-g", "the mill door replaces the gate"),
                None,
            )
            .await,
        "seed entry-g",
    );
    expect_ok(
        shared.supersede_entry("entry-f", 4, "entry-g").await,
        "supersede entry-f with entry-g",
    );
    match shared.prune_history("entry-f", 1).await {
        SpokeResult::Ok(report) => panic!("a retired entry was pruned with {report:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryNotFound);
            assert_eq!(
                reject.message,
                "no knowledge entry entry-f in collection shared"
            );
            assert!(reject.details.is_none());
        }
    }
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-f").await,
        [2, 3, 4],
        "the refused prune leaves the retired entry's history untouched"
    );
    assert_eq!(history_floor(&pool, "shared", "entry-f").await, 2);

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-h", REVISION_ONE), None)
            .await,
        "seed entry-h",
    );
    for (expected, summary) in [
        (1, "the mill door opens at dawn"),
        (2, "the mill door opens at dawn; a keeper sweeps it"),
        (3, "the mill door opens at dawn; the miller sweeps it"),
    ] {
        expect_ok(
            shared
                .put_knowledge_entry(entry_with("entry-h", summary), Some(expected))
                .await,
            "rewrite entry-h",
        );
    }
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-h").await,
        [1, 2, 3]
    );

    let first = expect_ok(
        shared.prune_history("entry-h", 2).await,
        "prune entry-h to the two newest checkpoints",
    );
    assert_eq!((first.deleted, first.floor), (1, Some(2)));

    let second = expect_ok(
        shared.prune_history("entry-h", 1).await,
        "prune entry-h again with a smaller window",
    );
    assert!(
        second.deleted >= 1,
        "a smaller window deletes at least one checkpoint, got {second:?}"
    );
    assert_eq!(second.floor, Some(3));
    assert_eq!(history_floor(&pool, "shared", "entry-h").await, 3);
    assert_eq!(checkpoint_revisions(&pool, "shared", "entry-h").await, [3]);

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn knowledge_prune_keeps_revisions_derived_across_a_gap_replayable() {
    let path = database_path("append-gap");
    remove_database(&path);
    let store = MindStore::open(&path).await.expect("open store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-p", REVISION_ONE), None)
            .await,
        "create entry-p",
    );
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry("entry-p", REVISION_TWO, vec![belief("entry-p", "cog_one")]),
                Some(1),
            )
            .await,
        "second revision",
    );
    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    let mut appended = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the first dedicated append");
    match append_cognition(
        &mut appended,
        "shared",
        "entry-p",
        2,
        &belief("entry-p", "cog_two"),
    )
    .await
    {
        SpokeResult::Ok(assigned) => assert_eq!(assigned, 3),
        SpokeResult::Reject(reject) => panic!("first dedicated append rejected: {reject:?}"),
    }
    appended
        .commit()
        .await
        .expect("commit the first dedicated append");
    drop(lease);
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-p",
                    REVISION_THREE,
                    vec![belief("entry-p", "cog_one"), belief("entry-p", "cog_two")],
                ),
                Some(3),
            )
            .await,
        "fourth revision",
    );
    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    let mut appended = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the second dedicated append");
    match append_cognition(
        &mut appended,
        "shared",
        "entry-p",
        4,
        &belief("entry-p", "cog_three"),
    )
    .await
    {
        SpokeResult::Ok(assigned) => assert_eq!(assigned, 5),
        SpokeResult::Reject(reject) => panic!("second dedicated append rejected: {reject:?}"),
    }
    appended
        .commit()
        .await
        .expect("commit the second dedicated append");
    drop(lease);
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-p",
                    "the north gate reopens at dawn",
                    vec![
                        belief("entry-p", "cog_one"),
                        belief("entry-p", "cog_two"),
                        belief("entry-p", "cog_three"),
                    ],
                ),
                Some(5),
            )
            .await,
        "sixth revision",
    );

    let pool = store.connection();
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-p").await,
        [1, 3, 5]
    );

    let mut replay_before = Vec::new();
    for revision in 2..=6 {
        replay_before.push((
            revision,
            as_json(&expect_ok(
                shared.get_entry_at_revision("entry-p", revision).await,
                "replay before the prune",
            ))
            .to_string(),
        ));
    }
    let expected_derived = replay_before
        .iter()
        .find(|(revision, _)| *revision == 2)
        .map(|(_, expected)| expected.clone())
        .expect("revision 2 was replayed before the prune");

    let pruned: PruneReport = expect_ok(
        shared.prune_history("entry-p", 2).await,
        "prune to the two newest checkpoints",
    );
    assert_eq!((pruned.deleted, pruned.floor), (1, Some(2)));
    assert_eq!(history_floor(&pool, "shared", "entry-p").await, 2);
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-p").await,
        [3, 5]
    );

    for (revision, expected) in &replay_before {
        assert_eq!(
            as_json(&expect_ok(
                shared.get_entry_at_revision("entry-p", *revision).await,
                "replay a revision at or above the new floor",
            ))
            .to_string(),
            *expected,
            "revision {revision} answers exactly after the prune"
        );
    }
    expect_history_truncated(
        shared.get_entry_at_revision("entry-p", 1).await,
        2,
        "the revision whose preimage the prune removed",
    );

    drop(pool);
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    assert_eq!(
        as_json(&expect_ok(
            shared.get_entry_at_revision("entry-p", 2).await,
            "replay the derived revision after reopen",
        ))
        .to_string(),
        expected_derived,
        "revision 2 still answers exactly after the prune and a reopen"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn knowledge_history_survives_writes_and_reopen_until_an_explicit_prune() {
    let path = database_path("retention");
    remove_database(&path);
    let store = MindStore::open(&path).await.expect("open store");
    let shared = store.knowledge(KnowledgeScope::new("shared"));

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-r", REVISION_ONE), None)
            .await,
        "create entry-r",
    );
    for (expected, summary) in [
        (1, REVISION_TWO),
        (2, REVISION_THREE),
        (3, "the north gate reopens at dawn"),
    ] {
        let written = expect_ok(
            shared
                .put_knowledge_entry(entry_with("entry-r", summary), Some(expected))
                .await,
            "rewrite entry-r",
        );
        assert_eq!(written.revision, Some(expected + 1));
    }

    let pool = store.connection();
    assert_eq!(
        checkpoint_revisions(&pool, "shared", "entry-r").await,
        [1, 2, 3],
        "ordinary writes keep one checkpoint per replaced revision"
    );
    assert_eq!(history_floor(&pool, "shared", "entry-r").await, 1);

    drop(pool);
    store.close().await;
    let store = MindStore::open(&path).await.expect("reopen the store");
    assert_eq!(
        checkpoint_revisions(&store.connection(), "shared", "entry-r").await,
        [1, 2, 3],
        "reopening a store keeps every checkpoint"
    );
    assert_eq!(
        history_floor(&store.connection(), "shared", "entry-r").await,
        1
    );

    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let pruned: PruneReport = expect_ok(
        shared.prune_history("entry-r", 2).await,
        "prune to the two newest checkpoints",
    );
    assert_eq!(pruned.deleted, 1);
    assert_eq!(pruned.floor, Some(2));
    assert_eq!(
        checkpoint_revisions(&store.connection(), "shared", "entry-r").await,
        [2, 3],
        "the explicit prune leaves exactly the kept window"
    );
    assert_eq!(
        history_floor(&store.connection(), "shared", "entry-r").await,
        2
    );

    store.close().await;
    remove_database(&path);
}

fn scope_of(scope_id: &str) -> Scope {
    serde_json::from_value(json!({ "scope_id": scope_id })).expect("scope JSON matches the schema")
}

/// The admitted route plus one selection the knowledge face does not serve.
fn scope_with_selection(selection: Value) -> Scope {
    let mut scope = json!({ "scope_id": "spc_shared" });
    scope
        .as_object_mut()
        .expect("scope object")
        .extend(selection.as_object().expect("selection object").clone());
    serde_json::from_value(scope).expect("scope JSON matches the schema")
}

fn principal(id: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": id,
        "extensions": { "mindcore": { "tenant": TENANT } },
    }))
    .expect("principal JSON matches the schema")
}

/// The served history port over a tenant cache, and the admitted scope its calls carry: the tenant
/// binding the admission writes. `root` holds the tenant directory whose `authority.sqlite3` the
/// fixture's writer opened, so the port's authority is the writer's database.
async fn served(root: &Path) -> (Arc<TenantAuthorities>, RoutedKnowledgeStore, Scope) {
    let authorities = match TenantAuthorities::open(root.to_path_buf()).await {
        SpokeResult::Ok(authorities) => Arc::new(authorities),
        SpokeResult::Reject(reject) => panic!("authority root: {reject:?}"),
    };
    let mut admitted = scope_of(SHARED_SCOPE);
    mindcore_sqlite::bind_caller(&mut admitted, "peer-a", TENANT, SESSION);
    (
        Arc::clone(&authorities),
        RoutedKnowledgeStore::new(authorities),
        admitted,
    )
}

/// The tenant directory the fixture's writer opened: `<root>/tenants/<tenant>/authority.sqlite3`.
/// The directory is created here, so the fixture's own store opens the same file the cache names.
fn tenant_database(root: &Path) -> PathBuf {
    let directory = root.join("tenants").join(TENANT);
    std::fs::create_dir_all(&directory).expect("create the tenant directory");
    directory.join("authority.sqlite3")
}

/// The refusal one served history op answers, with its `details` members.
fn expect_history_reject<T: std::fmt::Debug>(
    result: SpokeResult<T>,
    code: SpokeRejectCode,
    context: &str,
) -> Map<String, Value> {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly returned {value:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(reject.code, code, "{context}: {reject:?}");
            reject.details.unwrap_or_default()
        }
    }
}

/// The whole refusal one served history op answers, so two states can be compared as the caller
/// sees them: comparing codes alone would miss a message that names the row's state.
fn expect_prune_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Ok(value) => panic!("{context}: unexpectedly returned {value:?}"),
        SpokeResult::Reject(reject) => reject,
    }
}

#[tokio::test]
async fn the_history_port_maps_store_refusals_to_contract_codes() {
    let path = database_path("history-port");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    for (expected, summary) in [
        (None, REVISION_ONE),
        (Some(1), REVISION_TWO),
        (Some(2), REVISION_THREE),
        (Some(3), "the north gate reopens at dawn"),
    ] {
        expect_ok(
            shared
                .put_knowledge_entry(entry_with("entry-l", summary), expected)
                .await,
            "seed entry-l",
        );
    }
    register_mind(&store.connection(), "spc_shared", "shared", "entry-l").await;
    expect_ok(
        shared
            .put_knowledge_entry(private_entry("entry-private", "mira's private notes"), None)
            .await,
        "seed an owner-private entry",
    );
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-live", REVISION_ONE), None)
            .await,
        "seed entry-live",
    );
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-next", REVISION_TWO), None)
            .await,
        "seed entry-next",
    );
    expect_ok(
        shared.supersede_entry("entry-live", 1, "entry-next").await,
        "retire entry-live",
    );

    let details = expect_history_reject(
        port.get_history_snapshot(&peer, &admitted, "relation", "rel-1", 1)
            .await,
        SpokeRejectCode::HistoryEntityUnsupported,
        "an unserved entity kind on get",
    );
    assert_eq!(details.len(), 1, "the refusal carries exactly entity_kind");
    assert_eq!(details.get("entity_kind"), Some(&json!("relation")));

    let first = expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-l", 2)
            .await,
        "replay revision 2",
    );
    assert_eq!(first.entity_kind.as_str(), "knowledge_entry");
    assert_eq!(first.entity_id.as_str(), "entry-l");
    assert_eq!(first.revision, 2);
    match &first.snapshot {
        RevisionSnapshotSnapshot::KnowledgeEntry {
            entry_id, revision, ..
        } => {
            assert_eq!(entry_id.as_str(), "entry-l");
            assert_eq!(revision, &Some(2));
        }
        other => panic!("expected a knowledge_entry snapshot, got {other:?}"),
    }
    let second = expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-l", 2)
            .await,
        "replay revision 2 again",
    );
    assert!(
        expect_ok(
            revision_snapshots_equal_canonical(&first, &second),
            "compare two replays of one revision"
        ),
        "two replays of one revision are canonically equal"
    );

    let pruned = expect_ok(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-l", 2)
            .await,
        "prune entry-l to the two newest checkpoints",
    );
    assert_eq!(pruned.deleted, 1);
    assert_eq!(pruned.floor_revision, Some(2));
    assert_eq!(
        history_floor(&store.connection(), "shared", "entry-l").await,
        2
    );

    let details = expect_history_reject(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-l", 1)
            .await,
        SpokeRejectCode::HistoryTruncated,
        "a revision below the pruned floor",
    );
    assert_eq!(
        details.len(),
        1,
        "the refusal carries exactly floor_revision"
    );
    assert_eq!(details.get("floor_revision"), Some(&json!(2)));

    for (revision, context) in [
        (0, "revision zero"),
        (9, "a revision above the live one"),
        (u64::MAX, "a revision above i64::MAX"),
    ] {
        let details = expect_history_reject(
            port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-l", revision)
                .await,
            SpokeRejectCode::NotFound,
            context,
        );
        assert!(details.is_empty(), "{context} carries no details");
    }

    for (entity_id, context) in [
        ("entry-never-seeded", "a missing entry"),
        ("entry-live", "a retired entry"),
        ("entry-private", "an owner-private entry"),
    ] {
        let details = expect_history_reject(
            port.get_history_snapshot(&peer, &admitted, "knowledge_entry", entity_id, 1)
                .await,
            SpokeRejectCode::NotFound,
            context,
        );
        assert!(details.is_empty(), "{context} carries no details on get");
    }

    let missing_prune = expect_prune_reject(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-never-seeded", 1)
            .await,
        "a prune of a missing entry",
    );
    assert_eq!(missing_prune.code, SpokeRejectCode::NotFound);
    assert!(
        missing_prune.details.is_none(),
        "a missing prune target carries no details"
    );
    for (entity_id, context) in [
        ("entry-live", "a retired entry"),
        ("entry-private", "an owner-private entry"),
    ] {
        let concealed = expect_prune_reject(
            port.prune_history(&peer, &admitted, "knowledge_entry", entity_id, 1)
                .await,
            context,
        );
        assert_eq!(
            concealed,
            SpokeReject {
                message: missing_prune
                    .message
                    .replace("entry-never-seeded", entity_id),
                ..missing_prune.clone()
            },
            "{context} must not be distinguishable from a missing one on prune"
        );
    }

    expect_history_reject(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-l", 0)
            .await,
        SpokeRejectCode::InvalidInput,
        "a prune that keeps no checkpoint",
    );
    expect_history_reject(
        port.prune_history(
            &peer,
            &scope_of("spc_other"),
            "knowledge_entry",
            "entry-l",
            0,
        )
        .await,
        SpokeRejectCode::NotAuthorized,
        "a zero-keep prune on an unconfigured route",
    );
    let details = expect_history_reject(
        port.prune_history(&peer, &admitted, "relation", "entry-l", 0)
            .await,
        SpokeRejectCode::HistoryEntityUnsupported,
        "a zero-keep prune of an unserved kind",
    );
    assert_eq!(details.get("entity_kind"), Some(&json!("relation")));
    expect_history_reject(
        port.get_history_snapshot(
            &peer,
            &scope_of("spc_other"),
            "knowledge_entry",
            "entry-l",
            3,
        )
        .await,
        SpokeRejectCode::NotAuthorized,
        "a get on an unconfigured route",
    );
    expect_history_reject(
        port.prune_history(
            &peer,
            &scope_of("spc_other"),
            "knowledge_entry",
            "entry-l",
            1,
        )
        .await,
        SpokeRejectCode::NotAuthorized,
        "a prune on an unconfigured route",
    );
    expect_history_reject(
        port.get_history_snapshot(
            &peer,
            &scope_with_selection(json!({ "cognition": { "view": "recorded_at", "filter": {} } })),
            "knowledge_entry",
            "entry-l",
            3,
        )
        .await,
        SpokeRejectCode::InvalidInput,
        "a selection the knowledge face does not serve",
    );

    let noop = expect_ok(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-l", 2)
            .await,
        "a repeated prune with the same window",
    );
    assert_eq!(noop.deleted, 0);
    assert_eq!(noop.floor_revision, None);
    assert_eq!(
        history_floor(&store.connection(), "shared", "entry-l").await,
        2
    );
    expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-l", 2)
            .await,
        "a revision at the floor still replays",
    );

    store.close().await;
    remove_database(&path);
}

/// One entry as a store before SPOKE 0.20 wrote it: the timestamps keep spellings the typed
/// `KnowledgeEntry` normalizes, and an empty `modules` member is present rather than absent.
const STORED_PRE_020_PAYLOAD: &str = r#"{
    "schema_version": 1,
    "entry_id": "entry-019",
    "canonical_name": "entry-019 name",
    "entry_type": "location",
    "status": "confirmed",
    "created_at": "2019-09-09T09:09:09.000000000Z",
    "updated_at": "2019-09-09T09:09:09+00:00",
    "body": { "summary": "stored before SPOKE 0.20" },
    "extensions": { "mindcore": {} },
    "modules": {}
}"#;

/// A replay is the stored entity byte for byte under RFC 8785, never the typed entry re-encoded:
/// a payload written before SPOKE 0.20 keeps its timestamp spellings and its member presence.
#[tokio::test]
async fn a_stored_pre_020_payload_replays_byte_identically() {
    let path = database_path("history-stored-spelling");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-019", REVISION_ONE), None)
            .await,
        "seed entry-019",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-019").await;
    sqlx::query("UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?")
        .bind(STORED_PRE_020_PAYLOAD)
        .bind("shared")
        .bind("entry-019")
        .execute(
            &mut *store
                .connection()
                .acquire()
                .await
                .expect("the store's connection"),
        )
        .await
        .expect("write the pre-0.20 payload");

    let replayed = expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-019", 1)
            .await,
        "replay the stored payload",
    );
    let entity = serde_json::to_value(&replayed.snapshot).expect("the snapshot serializes");
    assert_eq!(
        entity.get("created_at"),
        Some(&json!("2019-09-09T09:09:09.000000000Z")),
        "the stored created_at spelling survives the replay"
    );
    assert_eq!(
        entity.get("updated_at"),
        Some(&json!("2019-09-09T09:09:09+00:00")),
        "the stored updated_at spelling survives the replay"
    );
    assert_eq!(
        entity.get("modules"),
        Some(&json!({})),
        "the stored empty modules member stays present"
    );

    // The expectation stays the stored payload itself: projecting it through
    // `RevisionSnapshotSnapshot` first would hide exactly the projection loss this test guards.
    let mut expected_entity: Value =
        serde_json::from_str(STORED_PRE_020_PAYLOAD).expect("the stored payload is JSON");
    expected_entity["revision"] = json!(1);
    assert_eq!(
        serde_json::to_vec(
            &serde_json::to_value(&replayed.snapshot).expect("the snapshot entity serializes")
        )
        .expect("the snapshot entity serializes"),
        serde_json::to_vec(&expected_entity).expect("the stored payload serializes"),
        "the replay is the stored payload plus its revision, byte for byte"
    );

    store.close().await;
    remove_database(&path);
}

/// The same pre-0.20 payload for `entry_id`, with a present empty `modules` member or none.
fn legacy_payload(entry_id: &str, modules: Option<Value>) -> String {
    let mut payload = json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "canonical_name": format!("{entry_id} name"),
        "entry_type": "location",
        "status": "confirmed",
        "created_at": "2019-09-09T09:09:09.000000000Z",
        "updated_at": "2019-09-09T09:09:09+00:00",
        "body": { "summary": "stored before SPOKE 0.20" },
        "extensions": { "mindcore": {} },
    });
    if let Some(modules) = modules {
        payload["modules"] = modules;
    }
    payload.to_string()
}

/// A dedicated append advances the live payload without a checkpoint; the revision it replaced
/// must still replay as the stored payload, timestamp spellings and `modules` presence included.
#[tokio::test]
async fn a_dedicated_append_keeps_the_pre_append_snapshot_faithful() {
    for (label, entry_id, modules) in [
        ("present-modules", "entry-legacy-present", Some(json!({}))),
        ("absent-modules", "entry-legacy-absent", None),
    ] {
        let path = database_path(&format!("history-append-fidelity-{label}"));
        remove_database(&path);
        let root = path.with_extension("authority");
        let store = MindStore::open(&tenant_database(&root))
            .await
            .expect("open the tenant's authority");
        let shared = store.knowledge(KnowledgeScope::new("shared"));
        let (_authorities, port, admitted) = served(&root).await;
        let peer = principal("peer-a");

        let payload = legacy_payload(entry_id, modules);
        expect_ok(
            shared
                .put_knowledge_entry(entry_with(entry_id, REVISION_ONE), None)
                .await,
            "seed the legacy entry",
        );
        register_mind(&store.connection(), SHARED_SCOPE, "shared", entry_id).await;
        sqlx::query(
            "UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?",
        )
        .bind(&payload)
        .bind("shared")
        .bind(entry_id)
        .execute(
            &mut *store
                .connection()
                .acquire()
                .await
                .expect("the store's connection"),
        )
        .await
        .expect("write the pre-0.20 payload");

        let mut lease = store
            .connection()
            .acquire()
            .await
            .expect("the store's connection");
        let mut appended = lease
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("begin the dedicated append");
        match append_cognition(
            &mut appended,
            "shared",
            entry_id,
            1,
            &belief(entry_id, "cog_one"),
        )
        .await
        {
            SpokeResult::Ok(assigned) => {
                assert_eq!(assigned, 2, "{label}: the append advances one revision")
            }
            SpokeResult::Reject(reject) => {
                panic!("{label}: the dedicated append was rejected: {reject:?}")
            }
        }
        appended
            .commit()
            .await
            .expect("commit the dedicated append");
        drop(lease);

        let replayed = expect_ok(
            port.get_history_snapshot(&peer, &admitted, "knowledge_entry", entry_id, 1)
                .await,
            "replay the pre-append revision",
        );
        let actual = serde_json::to_vec(
            &serde_json::to_value(&replayed.snapshot).expect("the snapshot entity serializes"),
        )
        .expect("the snapshot entity serializes");
        let mut expected: Value =
            serde_json::from_str(&payload).expect("the stored payload is JSON");
        expected["revision"] = json!(1);
        assert_eq!(
            actual,
            serde_json::to_vec(&expected).expect("the stored payload serializes"),
            "{label}: the pre-append revision replays as the stored payload"
        );

        store.close().await;
        remove_database(&path);
    }
}

/// One JSON Patch applied in order, over the object members and array positions
/// `diff_json_values` emits.
fn apply_patch(mut entity: Value, operations: &[JsonPatchOperation]) -> Value {
    for operation in operations {
        let (parent, token) = operation
            .path
            .rsplit_once('/')
            .expect("a patch path names a member below the root");
        let token = token.replace("~1", "/").replace("~0", "~");
        let supplied = || {
            operation
                .value
                .clone()
                .expect("a non-remove operation carries a value")
        };
        match entity.pointer_mut(parent).expect("the patch path resolves") {
            Value::Object(members) => match operation.op {
                JsonPatchOp::Remove => {
                    members.remove(&token).expect("a removed member exists");
                }
                JsonPatchOp::Add => {
                    members.insert(token, supplied());
                }
                JsonPatchOp::Replace => {
                    *members.get_mut(&token).expect("a replaced member exists") = supplied();
                }
            },
            Value::Array(items) => {
                let index = if token == "-" {
                    assert_eq!(operation.op, JsonPatchOp::Add, "only an add appends");
                    items.len()
                } else {
                    token.parse().expect("an array position is a number")
                };
                match operation.op {
                    JsonPatchOp::Remove => {
                        items.remove(index);
                    }
                    JsonPatchOp::Add => items.insert(index, supplied()),
                    JsonPatchOp::Replace => items[index] = supplied(),
                }
            }
            _ => panic!("a patch path names a container: {}", operation.path),
        }
    }
    entity
}

/// The patch closes on the served snapshots: applying `diff(1, 2)` to the entity of `get(1)`
/// yields the entity of `get(2)`, stored spellings and member presence included, for a legacy
/// payload a full put displaced.
#[tokio::test]
async fn a_history_diff_transforms_the_served_snapshot_across_a_full_put() {
    let path = database_path("history-diff-stored-wire");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-wire", REVISION_ONE), None)
            .await,
        "seed entry-wire",
    );
    sqlx::query("UPDATE knowledge_entries SET payload = ? WHERE collection = ? AND entry_id = ?")
        .bind(legacy_payload("entry-wire", Some(json!({}))))
        .bind("shared")
        .bind("entry-wire")
        .execute(
            &mut *store
                .connection()
                .acquire()
                .await
                .expect("the store's connection"),
        )
        .await
        .expect("write the pre-0.20 payload");
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-wire", REVISION_TWO), Some(1))
            .await,
        "displace the legacy payload with a full put",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-wire").await;
    assert_eq!(
        checkpoint_revisions(&store.connection(), "shared", "entry-wire").await,
        [1],
        "the displaced revision is the stored checkpoint"
    );

    let from = expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-wire", 1)
            .await,
        "replay the displaced revision",
    );
    let to = expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-wire", 2)
            .await,
        "replay the live revision",
    );
    let source = serde_json::to_value(&from.snapshot).expect("the source snapshot serializes");
    let target = serde_json::to_value(&to.snapshot).expect("the target snapshot serializes");
    assert_eq!(
        source.get("created_at"),
        Some(&json!("2019-09-09T09:09:09.000000000Z")),
        "the source keeps the stored timestamp spelling"
    );
    assert_eq!(
        source.get("modules"),
        Some(&json!({})),
        "the source keeps the present empty modules member"
    );
    assert_ne!(
        target.get("modules"),
        source.get("modules"),
        "the full put writes no empty modules member"
    );

    let patch = expect_ok(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-wire", 1, 2)
            .await,
        "diff the displaced revision",
    );
    assert_eq!(
        apply_patch(source, &patch.operations),
        target,
        "applying the patch to the served source yields the served target"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn a_history_replay_outside_the_admitted_scope_answers_the_generic_absence() {
    let path = database_path("history-replay-visibility");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    expect_ok(
        shared
            .put_knowledge_entry(private_entry("entry-v", "mira's private draft"), None)
            .await,
        "seed entry-v private",
    );
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-v", REVISION_TWO), Some(1))
            .await,
        "publish entry-v",
    );
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-v", REVISION_THREE), Some(2))
            .await,
        "append entry-v's third revision",
    );
    expect_ok(
        shared
            .put_knowledge_entry(
                entry_with("entry-v", "the north gate stands open at dawn"),
                Some(3),
            )
            .await,
        "append entry-v's fourth revision",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-v").await;

    let details = expect_history_reject(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-v", 1)
            .await,
        SpokeRejectCode::NotFound,
        "a private revision behind a visible live row",
    );
    assert!(
        details.is_empty(),
        "a hidden replay carries no details, like any hidden get target"
    );
    expect_ok(
        port.get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-v", 2)
            .await,
        "the visible revision still replays",
    );

    let first = expect_ok(
        port.list_history_revisions(&peer, &admitted, "knowledge_entry", "entry-v", 2, None)
            .await,
        "the list under the same admitted view",
    );
    assert_eq!(first.floor_revision, 1);
    assert_eq!(
        revisions_of(&first),
        vec![2, 3],
        "the hidden revision is skipped and the public span still fills the page"
    );
    let cursor = first.next_cursor.clone().expect("a later revision remains");
    let second = expect_ok(
        port.list_history_revisions(
            &peer,
            &admitted,
            "knowledge_entry",
            "entry-v",
            2,
            Some(&cursor),
        )
        .await,
        "the list past the hidden revision",
    );
    assert_eq!(second.floor_revision, 1);
    assert_eq!(
        revisions_of(&second),
        vec![4],
        "the public revisions above the hidden span are still listed"
    );
    assert!(
        second.next_cursor.is_none(),
        "the retained range ends at the live revision"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn the_history_port_redacts_a_stored_decode_fault() {
    let path = database_path("history-fault");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-f", REVISION_ONE), None)
            .await,
        "seed entry-f",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-f").await;

    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    let mut transaction = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the direct prune");
    match prune_entry_history(&mut transaction, "shared", "entry-f", 0).await {
        SpokeResult::Ok(report) => panic!("unexpectedly pruned with zero keep: {report:?}"),
        SpokeResult::Reject(reject) => {
            assert_eq!(
                reject.code,
                SpokeRejectCode::InvalidInput,
                "zero keep: {reject:?}"
            );
        }
    }
    drop(transaction);
    drop(lease);

    sqlx::query(
        "UPDATE knowledge_entries SET payload = 'not a knowledge entry' \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind("shared")
    .bind("entry-f")
    .execute(
        &mut *store
            .connection()
            .acquire()
            .await
            .expect("the store's connection"),
    )
    .await
    .expect("corrupt the stored payload");

    let reject = match port
        .get_history_snapshot(&peer, &admitted, "knowledge_entry", "entry-f", 1)
        .await
    {
        SpokeResult::Reject(reject) => reject,
        other => panic!("expected a rejection, got {other:?}"),
    };
    assert_eq!(reject.code, SpokeRejectCode::InternalError, "{reject:?}");
    assert_eq!(
        reject.message, "knowledge storage is unavailable",
        "the served refusal carries no decode detail: {reject:?}"
    );
    assert!(reject.details.is_none(), "{reject:?} carries no details");

    let reject = match port
        .prune_history(&peer, &admitted, "knowledge_entry", "entry-f", 1)
        .await
    {
        SpokeResult::Reject(reject) => reject,
        other => panic!("expected a rejection, got {other:?}"),
    };
    assert_eq!(reject.code, SpokeRejectCode::InternalError, "{reject:?}");
    assert_eq!(
        reject.message, "knowledge storage is unavailable",
        "the served refusal carries no decode detail: {reject:?}"
    );
    assert!(reject.details.is_none(), "{reject:?} carries no details");

    store.close().await;
    remove_database(&path);
}

/// A served revocation applies the same concealment as a served put: a missing id, a retired id
/// and an entry the caller's admitted selection hides all answer one `NOT_AUTHORIZED`, and only a
/// visible live entry is withdrawn.
#[tokio::test]
async fn a_served_revocation_conceals_every_target_it_cannot_withdraw() {
    let path = database_path("served-revoke-concealment");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    for (entry_id, summary) in [
        ("ke_visible", "a fact the narrow scope names"),
        ("ke_hidden", "a fact the narrow scope hides"),
        ("ke_carrier", "the Mind's registered carrier"),
    ] {
        expect_ok(
            shared
                .write_carrier_entry(entry_with(entry_id, summary), None)
                .await,
            "seed the served entry",
        );
    }
    register_mind(&store.connection(), SHARED_SCOPE, "shared", "ke_carrier").await;
    let (_authorities, port, admitted) = served(&root).await;
    let mut narrow: Value = serde_json::to_value(&admitted).expect("the admitted scope serializes");
    narrow["entry_ids"] = json!(["ke_visible"]);
    let narrow: Scope = serde_json::from_value(narrow).expect("the narrow scope parses");

    for target in ["ke_hidden", "ke_missing"] {
        let refusal =
            match mindcore_base::knowledge::KnowledgeRevocation::revoke_scoped_knowledge_entry(
                &port, &narrow, target,
            )
            .await
            {
                SpokeResult::Ok(value) => panic!("{target}: concealed target withdrawn as {value}"),
                SpokeResult::Reject(reject) => reject,
            };
        assert_eq!(refusal.code, SpokeRejectCode::NotAuthorized, "{target}");
        assert!(
            refusal.details.is_none(),
            "{target}: no detail is disclosed"
        );
    }
    let hidden: (Option<String>, i64) = sqlx::query_as(
        "SELECT revoked_at, revision FROM knowledge_entries \
         WHERE collection = 'shared' AND entry_id = 'ke_hidden'",
    )
    .fetch_one(
        &mut *store
            .connection()
            .acquire()
            .await
            .expect("the store's connection"),
    )
    .await
    .expect("read the concealed row");
    assert_eq!(
        hidden,
        (None, 1),
        "a concealed row is neither disclosed nor changed"
    );

    let revision = expect_ok(
        mindcore_base::knowledge::KnowledgeRevocation::revoke_scoped_knowledge_entry(
            &port,
            &narrow,
            "ke_visible",
        )
        .await,
        "the visible entry is withdrawn",
    );
    assert_eq!(revision, 2, "the visible revocation advances its revision");
    store.close().await;
}

/// One page of listed revisions, in the order the caller reads them.
fn revisions_of(list: &HistoryRevisionList) -> Vec<u64> {
    list.revisions.iter().map(|entry| entry.revision).collect()
}

#[tokio::test]
async fn the_served_history_list_pages_from_the_floor_with_bound_cursors() {
    let path = database_path("history-list");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    for (expected, summary) in [
        (None, REVISION_ONE),
        (Some(1), REVISION_TWO),
        (Some(2), REVISION_THREE),
        (Some(3), "the north gate stands open at dawn"),
    ] {
        expect_ok(
            shared
                .put_knowledge_entry(entry_with("entry-n", summary), expected)
                .await,
            "seed entry-n",
        );
    }
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-m", REVISION_ONE), None)
            .await,
        "seed entry-m",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-n").await;

    let first = expect_ok(
        port.list_history_revisions(&peer, &admitted, "knowledge_entry", "entry-n", 2, None)
            .await,
        "the first page",
    );
    assert_eq!(first.floor_revision, 1);
    assert_eq!(revisions_of(&first), vec![1, 2]);
    assert_eq!(
        first.revisions[0].created_at, None,
        "the first stored payload carries no created_at of its own"
    );
    assert!(
        first.revisions[1].created_at.is_some(),
        "an updated payload repeats the stored created_at"
    );
    let cursor = first.next_cursor.clone().expect("a second page remains");

    let second = expect_ok(
        port.list_history_revisions(
            &peer,
            &admitted,
            "knowledge_entry",
            "entry-n",
            2,
            Some(&cursor),
        )
        .await,
        "the second page",
    );
    assert_eq!(second.floor_revision, 1);
    assert_eq!(revisions_of(&second), vec![3, 4]);
    assert!(
        second
            .revisions
            .iter()
            .all(|entry| entry.created_at.is_some()),
        "every later revision carries the stored created_at"
    );
    assert!(
        second.next_cursor.is_none(),
        "the last page names no cursor"
    );

    for (limit, entity_id, context) in [
        (3, "entry-n", "a cursor under another limit"),
        (2, "entry-m", "a cursor under another entity"),
    ] {
        expect_history_reject(
            port.list_history_revisions(
                &peer,
                &admitted,
                "knowledge_entry",
                entity_id,
                limit,
                Some(&cursor),
            )
            .await,
            SpokeRejectCode::InvalidInput,
            context,
        );
    }
    let tampered = cursor.replacen("h1.", "h2.", 1);
    expect_history_reject(
        port.list_history_revisions(
            &peer,
            &admitted,
            "knowledge_entry",
            "entry-n",
            2,
            Some(&tampered),
        )
        .await,
        SpokeRejectCode::InvalidInput,
        "a cursor under another cursor version",
    );

    let pruned = expect_ok(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-n", 2)
            .await,
        "prune entry-n to its two newest checkpoints",
    );
    assert_eq!(pruned.floor_revision, Some(2));
    let after = expect_ok(
        port.list_history_revisions(&peer, &admitted, "knowledge_entry", "entry-n", 10, None)
            .await,
        "the list after a prune",
    );
    assert_eq!(after.floor_revision, 2);
    assert_eq!(
        revisions_of(&after),
        vec![2, 3, 4],
        "a pruned revision is never listed"
    );
    assert!(
        after.next_cursor.is_none(),
        "the whole retained range fits one page"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn a_stale_history_cursor_resumes_at_the_current_floor() {
    let path = database_path("history-list-stale-cursor");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    for (expected, summary) in [
        (None, REVISION_ONE),
        (Some(1), REVISION_TWO),
        (Some(2), REVISION_THREE),
        (Some(3), "the north gate stands open at dawn"),
        (
            Some(4),
            "the north gate stands open at dawn; the keeper sleeps",
        ),
    ] {
        expect_ok(
            shared
                .put_knowledge_entry(entry_with("entry-c", summary), expected)
                .await,
            "seed entry-c",
        );
    }
    register_mind(&store.connection(), "spc_shared", "shared", "entry-c").await;

    let first = expect_ok(
        port.list_history_revisions(&peer, &admitted, "knowledge_entry", "entry-c", 2, None)
            .await,
        "the page before the prune",
    );
    assert_eq!(revisions_of(&first), vec![1, 2]);
    let cursor = first.next_cursor.clone().expect("a second page remains");

    let pruned = expect_ok(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-c", 1)
            .await,
        "prune entry-c to its newest checkpoint",
    );
    let floor = pruned.floor_revision.expect("the prune raises the floor");
    assert_eq!(
        floor, 4,
        "the prune retires the revision the cursor would continue with"
    );

    let continued = expect_ok(
        port.list_history_revisions(
            &peer,
            &admitted,
            "knowledge_entry",
            "entry-c",
            2,
            Some(&cursor),
        )
        .await,
        "the stale cursor's page",
    );
    assert_eq!(continued.floor_revision, floor);
    assert_eq!(
        revisions_of(&continued),
        vec![4, 5],
        "a stale cursor resumes at the floor instead of listing a pruned revision"
    );
    assert!(
        continued
            .revisions
            .iter()
            .all(|entry| entry.created_at.is_some()),
        "every listed revision is replayed from a retained checkpoint"
    );
    assert!(
        continued.next_cursor.is_none(),
        "the retained range ends at the live revision"
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn the_served_history_list_reconstructs_revisions_across_append_gaps() {
    let path = database_path("history-list-gap");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-gap", REVISION_ONE), None)
            .await,
        "create entry-gap",
    );
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-gap",
                    REVISION_TWO,
                    vec![belief("entry-gap", "cog_one")],
                ),
                Some(1),
            )
            .await,
        "second revision",
    );
    let mut lease = store
        .connection()
        .acquire()
        .await
        .expect("the store's connection");
    let mut appended = lease
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("begin the dedicated append");
    match append_cognition(
        &mut appended,
        "shared",
        "entry-gap",
        2,
        &belief("entry-gap", "cog_two"),
    )
    .await
    {
        SpokeResult::Ok(assigned) => assert_eq!(assigned, 3),
        SpokeResult::Reject(reject) => panic!("the dedicated append was rejected: {reject:?}"),
    }
    appended
        .commit()
        .await
        .expect("commit the dedicated append");
    drop(lease);
    expect_ok(
        shared
            .put_knowledge_entry(
                cognition_entry(
                    "entry-gap",
                    REVISION_THREE,
                    vec![
                        belief("entry-gap", "cog_one"),
                        belief("entry-gap", "cog_two"),
                    ],
                ),
                Some(3),
            )
            .await,
        "fourth revision",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-gap").await;
    assert_eq!(
        checkpoint_revisions(&store.connection(), "shared", "entry-gap").await,
        [1, 3],
        "the append advanced the revision without a checkpoint"
    );

    let listed = expect_ok(
        port.list_history_revisions(&peer, &admitted, "knowledge_entry", "entry-gap", 10, None)
            .await,
        "list across the append gap",
    );
    assert_eq!(
        revisions_of(&listed),
        vec![1, 2, 3, 4],
        "every revision from the floor through the live one is listed"
    );
    assert_eq!(
        listed.revisions[0].created_at, None,
        "the first stored payload carries no created_at of its own"
    );
    assert!(
        listed.revisions[1..]
            .iter()
            .all(|entry| entry.created_at.is_some()),
        "a revision derived across the gap still carries the stored created_at"
    );

    let patch = expect_ok(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-gap", 2, 4)
            .await,
        "diff from a derived revision to the live one",
    );
    let summary = patch
        .operations
        .iter()
        .find(|operation| operation.path == "/body/summary")
        .expect("the changed summary is one operation");
    assert_eq!(summary.value, Some(json!(REVISION_THREE)));

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn the_served_history_diff_is_deterministic_and_empty_at_equal_endpoints() {
    let path = database_path("history-diff");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    for (expected, summary) in [
        (None, REVISION_ONE),
        (Some(1), REVISION_TWO),
        (Some(2), REVISION_THREE),
        (Some(3), "the north gate stands open at dawn"),
    ] {
        expect_ok(
            shared
                .put_knowledge_entry(entry_with("entry-d", summary), expected)
                .await,
            "seed entry-d",
        );
    }
    register_mind(&store.connection(), "spc_shared", "shared", "entry-d").await;

    let patch = expect_ok(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-d", 1, 3)
            .await,
        "diff revision 1 to 3",
    );
    assert_eq!((patch.from_revision, patch.to_revision), (1, 3));
    let summary = patch
        .operations
        .iter()
        .find(|operation| operation.path == "/body/summary")
        .expect("the changed summary is one operation");
    assert_eq!(summary.value, Some(json!(REVISION_THREE)));
    let created_at = patch
        .operations
        .iter()
        .find(|operation| operation.path == "/created_at")
        .expect("the first payload has no created_at, so the patch adds it");
    assert!(
        created_at.value.as_ref().and_then(Value::as_str).is_some(),
        "the patch carries the stored created_at string verbatim"
    );
    assert!(
        !patch.operations.is_empty(),
        "two different revisions differ in at least the summary"
    );

    let repeated = expect_ok(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-d", 1, 3)
            .await,
        "the same diff again",
    );
    assert_eq!(patch, repeated, "the patch is deterministic");

    let equal = expect_ok(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-d", 2, 2)
            .await,
        "diff one revision against itself",
    );
    assert!(
        equal.operations.is_empty(),
        "equal endpoints apply the admission checks and answer an empty patch"
    );

    expect_history_reject(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-d", 3, 1)
            .await,
        SpokeRejectCode::InvalidInput,
        "a diff whose endpoints run backwards",
    );
    for (from, to, context) in [
        (0, 3, "revision zero"),
        (1, 9, "a revision above the live one"),
    ] {
        expect_history_reject(
            port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-d", from, to)
                .await,
            SpokeRejectCode::NotFound,
            context,
        );
    }

    expect_ok(
        port.prune_history(&peer, &admitted, "knowledge_entry", "entry-d", 2)
            .await,
        "prune entry-d",
    );
    expect_history_truncated(
        port.diff_history_revisions(&peer, &admitted, "knowledge_entry", "entry-d", 1, 2)
            .await,
        2,
        "a diff from a pruned revision",
    );

    store.close().await;
    remove_database(&path);
}

#[tokio::test]
async fn the_served_history_list_and_diff_conceal_every_target_they_cannot_read() {
    let path = database_path("history-concealment");
    remove_database(&path);
    let root = path.with_extension("authority");
    let store = MindStore::open(&tenant_database(&root))
        .await
        .expect("open the tenant's authority");
    let shared = store.knowledge(KnowledgeScope::new("shared"));
    let (_authorities, port, admitted) = served(&root).await;
    let peer = principal("peer-a");

    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-live", REVISION_ONE), None)
            .await,
        "seed entry-live",
    );
    register_mind(&store.connection(), "spc_shared", "shared", "entry-live").await;
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-retired", REVISION_TWO), None)
            .await,
        "seed entry-retired",
    );
    expect_ok(
        shared
            .put_knowledge_entry(entry_with("entry-next", REVISION_THREE), None)
            .await,
        "seed the successor",
    );
    expect_ok(
        shared
            .supersede_entry("entry-retired", 1, "entry-next")
            .await,
        "retire entry-retired",
    );
    expect_ok(
        shared
            .put_knowledge_entry(private_entry("entry-private", "mira's private notes"), None)
            .await,
        "seed an owner-private entry",
    );

    for (entity_id, context) in [
        ("entry-never-seeded", "a missing entry"),
        ("entry-retired", "a superseded entry"),
        ("entry-private", "an owner-private entry"),
    ] {
        let details = expect_history_reject(
            port.list_history_revisions(&peer, &admitted, "knowledge_entry", entity_id, 2, None)
                .await,
            SpokeRejectCode::NotFound,
            context,
        );
        assert!(details.is_empty(), "{context}: the list carries no details");
        let details = expect_history_reject(
            port.diff_history_revisions(&peer, &admitted, "knowledge_entry", entity_id, 1, 2)
                .await,
            SpokeRejectCode::NotFound,
            context,
        );
        assert!(details.is_empty(), "{context}: the diff carries no details");
    }

    let details = expect_history_reject(
        port.list_history_revisions(&peer, &admitted, "relation", "rel-1", 2, None)
            .await,
        SpokeRejectCode::HistoryEntityUnsupported,
        "an unserved entity kind on list",
    );
    assert_eq!(details.get("entity_kind"), Some(&json!("relation")));
    let details = expect_history_reject(
        port.diff_history_revisions(&peer, &admitted, "relation", "rel-1", 1, 2)
            .await,
        SpokeRejectCode::HistoryEntityUnsupported,
        "an unserved entity kind on diff",
    );
    assert_eq!(details.get("entity_kind"), Some(&json!("relation")));

    expect_history_reject(
        port.list_history_revisions(
            &peer,
            &scope_of("spc_other"),
            "knowledge_entry",
            "entry-live",
            2,
            None,
        )
        .await,
        SpokeRejectCode::NotAuthorized,
        "a list on an unconfigured route",
    );
    expect_history_reject(
        port.diff_history_revisions(
            &peer,
            &scope_of("spc_other"),
            "knowledge_entry",
            "entry-live",
            1,
            2,
        )
        .await,
        SpokeRejectCode::NotAuthorized,
        "a diff on an unconfigured route",
    );

    store.close().await;
    remove_database(&path);
}
