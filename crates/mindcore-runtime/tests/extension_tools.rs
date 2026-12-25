//! The wp2 extension tools over the delivered write gate and qualified history: the authorized
//! receipt lookup, the negotiated delete, the qualified history read, and the peer batch carrier
//! the manifest declares.
//!
//! The fixture drives the production `MindKnowledgePort` over a real tenant authority database
//! and a real bare document repository: documents are written through the split's gate, so the
//! receipt and the tombstone are the ones a served put produces, not a test-only copy.

use sqlx::Connection as _;
use std::sync::Arc;

use serde_json::{json, Value};
use tempfile::TempDir;

use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_runtime::spoke::entry::split::SplitKnowledgePort;
use mindcore_runtime::spoke::entry::TenantRepos;
use mindcore_runtime::spoke::{carrier, MindHistoryReads, MindKnowledgePort};
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, DocumentVersion};
use mindcore_sqlite::minds::{knowledge_collection_of, CreateMind};
use mindcore_sqlite::{bind_caller, MindStore, RoutedKnowledgeStore, TenantAuthorities};
use spoke_operations::{ScopedKnowledgePort, SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{KnowledgeEntry, Scope};

const TENANT: &str = "acme";
const MIND: &str = "spc_wren";
const SECOND_MIND: &str = "spc_ash";
const OWNER: &str = "p_wren";
const OTHER: &str = "p_other";
const SESSION: &str = "1733020800000000000-1";

/// A canonical document whose body carries `marker`.
fn body(entry_id: &str, marker: &str) -> String {
    format!(
        "---\ncanonical_path: docs/{entry_id}\nsummary: the {marker} revision\n---\n\n\
         # {entry_id}\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
    )
}

/// The document entry a served document put submits.
fn document_entry(entry_id: &str, request_id: &str, document: Option<&str>) -> KnowledgeEntry {
    let mut host = serde_json::Map::new();
    host.insert("request_id".to_owned(), json!(request_id));
    if let Some(document) = document {
        host.insert("document".to_owned(), json!(document));
    }
    let entry = json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "spec",
        "canonical_name": entry_id,
        "status": "confirmed",
        "body": {},
        "extensions": { "mindcore": Value::Object(host) },
    });
    serde_json::from_value(entry).expect("the document entry matches the schema")
}

fn ok<T>(result: SpokeResult<T>, context: &str) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
    }
}

fn reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(value) => panic!("{context}: expected a refusal, got {value:?}"),
    }
}

fn is_in_flight(reject: &SpokeReject) -> bool {
    reject.code == SpokeRejectCode::RevisionConflict
        && reject
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(Value::as_str)
            == Some("WRITE_IN_FLIGHT")
}

fn bound(principal: &str, mind: &str) -> Scope {
    let mut scope: Scope =
        serde_json::from_value(json!({ "scope_id": mind })).expect("scope JSON matches the schema");
    bind_caller(&mut scope, principal, TENANT, SESSION);
    scope
}

fn document(collection: &str, entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: collection.to_owned(),
        entry_id: entry_id.to_owned(),
    }
}

fn collection_of(mind: &str) -> String {
    knowledge_collection_of(&MindId::new(mind))
}

struct Harness {
    _dir: TempDir,
    repo_path: std::path::PathBuf,
    connection: mindcore_sqlite::ConnectionHandle,
    store: Arc<GitDocumentStore>,
    port: MindKnowledgePort,
    history: MindHistoryReads,
}

impl Harness {
    async fn open() -> Self {
        let dir = TempDir::new().expect("temporary root");
        let authorities = Arc::new(ok(
            TenantAuthorities::open(dir.path().join("root")).await,
            "the authority root",
        ));
        let authority = ok(authorities.for_tenant(TENANT).await, "the tenant");
        let repo_path = authority.repo_path.clone();
        let mind_store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("a migrated store");
        let connection = mind_store.connection();
        for mind in [MIND, SECOND_MIND] {
            let mut lease = connection.acquire().await.expect("the tenant's connection");
            let mut tx = lease.begin_with("BEGIN IMMEDIATE").await.expect("begin");
            ok(
                mindcore_sqlite::minds::create(
                    &mut tx,
                    &CreateMind {
                        mind_id: Some(MindId::new(mind)),
                        display_name: None,
                        owner: CallerId::new(OWNER),
                    },
                )
                .await,
                "the Mind registry row",
            );
            tx.commit().await.expect("commit the Mind");
        }
        ok(
            mindcore_runtime::spoke::entry::activation::activate(&connection).await,
            "activation",
        );
        for mind in [MIND, SECOND_MIND] {
            for (principal, capabilities) in [
                (OWNER, json!(["knowledge_read", "knowledge_write"])),
                (OTHER, json!(["knowledge_read"])),
            ] {
                sqlx::query(
                    "INSERT INTO memory_grants \
                     (grant_id, space_id, subject_id, principal_id, capabilities_json, \
                      context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
                     VALUES (?, ?, NULL, ?, ?, '[]', 0, NULL, NULL, 1, ?)",
                )
                .bind(format!("grt_{mind}_{principal}"))
                .bind(mind)
                .bind(principal)
                .bind(serde_json::to_string(&capabilities).expect("capabilities"))
                .bind("2026-12-03T00:00:00.000Z")
                .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("seed the grant");
            }
        }
        let routed = Arc::new(RoutedKnowledgeStore::new(Arc::clone(&authorities)));
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        let split = Arc::new(SplitKnowledgePort::new(
            Arc::clone(&authorities),
            routed.clone(),
            Arc::clone(&repos),
        ));
        let port =
            MindKnowledgePort::new(Arc::clone(&authorities), Arc::clone(&repos), split, routed);
        let store = ok(repos.for_tenant(TENANT).await, "the tenant's repository");
        let history = MindHistoryReads::new(Arc::clone(&authorities), Arc::clone(&repos));
        Self {
            _dir: dir,
            repo_path,
            connection,
            store,
            port,
            history,
        }
    }

    /// Put one document through the production gate.
    async fn put(
        &self,
        scope: &Scope,
        entry_id: &str,
        request_id: &str,
        document: Option<String>,
        base: Option<u64>,
    ) -> KnowledgeEntry {
        ok(
            self.port
                .put_scoped_knowledge_entry(
                    scope,
                    document_entry(entry_id, request_id, document.as_deref()),
                    base,
                )
                .await,
            &format!("the put {request_id}"),
        )
    }

    /// Hold one document's head ref, so a gate publish under it stays undecided.
    fn lock_head(&self, collection: &str, entry_id: &str) -> std::path::PathBuf {
        // The ref namespace percent-encodes every byte outside `a-z 0-9 - _`, the collection's
        // colon and the entry's dot included.
        let encode = |value: &str| {
            let mut encoded = String::new();
            for byte in value.bytes() {
                if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
                    encoded.push(byte as char);
                } else {
                    encoded.push_str(&format!("%{byte:02X}"));
                }
            }
            encoded
        };
        let lock = self.repo_path.join(format!(
            "refs/mindcore/docs/{}/{}/head.lock",
            encode(collection),
            encode(entry_id)
        ));
        std::fs::create_dir_all(lock.parent().expect("ref parent")).expect("ref dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");
        lock
    }

    async fn head(&self, collection: &str, entry_id: &str) -> Option<u64> {
        self.store
            .head(&document(collection, entry_id))
            .await
            .expect("the head")
            .map(|head| {
                assert!(!head.deleted || head.version > 0);
                head.version
            })
    }

    async fn deleted(&self, collection: &str, entry_id: &str) -> bool {
        self.store
            .head(&document(collection, entry_id))
            .await
            .expect("the head")
            .map(|head| head.deleted)
            .unwrap_or(false)
    }
}

/// The digest a served put recorded for its request, read back from its response receipt.
fn recorded_digest(entry: &KnowledgeEntry) -> String {
    entry
        .extensions
        .get(
            &spoke_schemas::knowledge_entry::ExtensionKey::try_from("mindcore")
                .expect("a namespace"),
        )
        .and_then(|namespace| namespace.get("write_receipt"))
        .and_then(|receipt| receipt.get("digest"))
        .and_then(Value::as_str)
        .expect("the response carries its receipt digest")
        .to_owned()
}

/// AC: the receipt lookup resolves an update and a delete replay for the caller that wrote them,
/// under the Mind the request targeted, and refuses a caller without the write grant.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_receipt_lookup_resolves_update_and_delete_replays_for_the_writer() {
    let harness = Harness::open().await;
    let collection = collection_of(MIND);
    let scope = bound(OWNER, MIND);
    harness
        .put(
            &scope,
            "spec.brief",
            "create-1",
            Some(body("spec.brief", "one")),
            None,
        )
        .await;
    let update = harness
        .put(
            &scope,
            "spec.brief",
            "update-1",
            Some(body("spec.brief", "two")),
            Some(1),
        )
        .await;
    assert_eq!(update.revision, Some(2));
    let digest = recorded_digest(&update);

    for lookup_digest in [None, Some(digest.as_str())] {
        let answer = ok(
            harness
                .port
                .write_receipt(&scope, "update-1", lookup_digest)
                .await,
            "the update replay",
        );
        match answer.receipt {
            mindcore_runtime::spoke::entry::receipt::Receipt::Committed(outcomes) => {
                assert_eq!(outcomes.len(), 1);
                assert_eq!(outcomes[0].entry_id, "spec.brief");
                assert_eq!(outcomes[0].version, Some(2));
                assert!(outcomes[0].published);
            }
            other => panic!("an update replay is committed: {other:?}"),
        }
        assert!(!answer.written, "a replay writes no receipt");
    }

    let conflict = reject(
        harness
            .port
            .write_receipt(&scope, "update-1", Some(&"0".repeat(64)))
            .await,
        "another digest on the same id",
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);

    let unknown = ok(
        harness.port.write_receipt(&scope, "never-sent", None).await,
        "an unseen request id",
    );
    assert_eq!(
        unknown.receipt,
        mindcore_runtime::spoke::entry::receipt::Receipt::Unknown
    );

    let deleted = ok(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.brief"), "delete-1")
            .await,
        "the delete",
    );
    assert_eq!(deleted.revision, 3);
    let replay = ok(
        harness.port.write_receipt(&scope, "delete-1", None).await,
        "the delete replay",
    );
    match replay.receipt {
        mindcore_runtime::spoke::entry::receipt::Receipt::Committed(outcomes) => {
            assert_eq!(outcomes[0].version, Some(3));
            assert!(outcomes[0].published, "the tombstone published");
        }
        other => panic!("a delete replay is committed: {other:?}"),
    }

    // A request whose recorded target is another Mind answers exactly what a never-seen id
    // answers — for a matching digest, a mismatched digest and no digest — so the lookup is no
    // oracle for another Mind's operations.
    let elsewhere = bound(OWNER, SECOND_MIND);
    let update_digest = recorded_digest(&update);
    for (label, digest) in [
        ("no digest", None),
        ("the matching digest", Some(update_digest.as_str())),
        ("a mismatched digest", Some(&"0".repeat(64))),
    ] {
        let unknown = ok(
            harness
                .port
                .write_receipt(&elsewhere, "never-seen", digest)
                .await,
            "a never-seen request",
        );
        let foreign = ok(
            harness
                .port
                .write_receipt(&elsewhere, "update-1", digest)
                .await,
            "the foreign Mind's request",
        );
        assert_eq!(
            unknown, foreign,
            "{label}: a foreign Mind's request is indistinguishable from an unseen one"
        );
        assert_eq!(
            foreign.receipt,
            mindcore_runtime::spoke::entry::receipt::Receipt::Unknown
        );
        assert!(!foreign.written);
    }

    // A reader holds no write grant, so it holds no receipt.
    let reader = bound(OTHER, MIND);
    let refused = reject(
        harness.port.write_receipt(&reader, "update-1", None).await,
        "a reader's receipt lookup",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
}

/// AC: the delete tool and a put-based delete leave exactly one tombstone and the same history.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_delete_tool_and_a_put_delete_leave_one_tombstone_and_the_same_history() {
    let harness = Harness::open().await;
    let collection = collection_of(MIND);
    let scope = bound(OWNER, MIND);

    harness
        .put(
            &scope,
            "spec.tool",
            "tool-create",
            Some(body("spec.tool", "one")),
            None,
        )
        .await;
    harness
        .put(
            &scope,
            "spec.put",
            "put-create",
            Some(body("spec.put", "one")),
            None,
        )
        .await;

    // While the document is live its disclosure record exists, so the qualified history serves
    // the published version.
    for entry_id in ["spec.tool", "spec.put"] {
        let live = ok(
            harness
                .history
                .history(
                    &principal(OWNER),
                    &scope,
                    &document(&collection, entry_id),
                    1,
                )
                .await,
            "the live revision",
        );
        assert!(!live.deleted, "version 1 is the live document");
        assert!(!live.bytes.is_empty());
    }

    let live = ok(
        harness
            .port
            .get_scoped_knowledge_entry(&scope, "spec.tool")
            .await,
        "the live get",
    );
    assert_eq!(
        live.canonical_name.as_str(),
        "docs/spec.tool",
        "the live get serves the compiled canonical path"
    );

    let deleted = ok(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.tool"), "tool-delete")
            .await,
        "the tool delete",
    );
    let projection = deleted.to_value();
    assert_eq!(projection["status"], json!("deleted"));
    assert_eq!(projection["revision"], json!(2));
    assert_eq!(projection["entry_id"], json!("spec.tool"));
    assert_eq!(
        projection["canonical_name"],
        json!("docs/spec.tool"),
        "the projection names the live predecessor's canonical path"
    );
    assert_eq!(projection["sections"], json!([]));

    // The put-based delete: the `document` member is absent, so the gate appends the tombstone.
    let receipt = harness
        .put(&scope, "spec.put", "put-delete", None, Some(1))
        .await;
    assert_eq!(receipt.revision, Some(2));

    for entry_id in ["spec.tool", "spec.put"] {
        assert!(harness.deleted(&collection, entry_id).await);
        assert_eq!(
            harness.head(&collection, entry_id).await,
            Some(2),
            "one tombstone, at version 2"
        );
    }

    // Both mechanisms leave the same chain: version 1 live, version 2 the one tombstone, with no
    // body. The gate removes a deleted document's disclosure row, so the chain is read from the
    // document store (the authority) rather than through the row-admitted history read.
    let mut chains = Vec::new();
    for entry_id in ["spec.tool", "spec.put"] {
        let document = document(&collection, entry_id);
        let from = DocumentVersion {
            document: document.clone(),
            version: 1,
        };
        let to = DocumentVersion {
            document: document.clone(),
            version: 2,
        };
        let changes = harness.store.log(&from, &to).await.expect("the chain");
        let shape: Vec<(u64, bool)> = changes
            .iter()
            .map(|change| (change.version, change.deleted))
            .collect();
        assert_eq!(
            shape,
            vec![(1, false), (2, true)],
            "{entry_id} carries exactly one tombstone"
        );
        assert!(
            harness
                .store
                .blob(&to)
                .await
                .expect("the tombstone blob")
                .is_empty(),
            "a tombstone carries no body"
        );
        chains.push(shape);
    }
    assert_eq!(
        chains[0], chains[1],
        "the put delete and the tool delete leave the same history"
    );

    // A concurrent identical retry answers the first call's receipt: whichever call observes the
    // tombstone reconciles the intent, and neither appends a second tombstone.
    harness
        .put(
            &scope,
            "spec.race",
            "race-create",
            Some(body("spec.race", "one")),
            None,
        )
        .await;
    let racing = document(&collection, "spec.race");
    let (first, second) = tokio::join!(
        harness.port.delete_document(&scope, &racing, "race-delete"),
        harness.port.delete_document(&scope, &racing, "race-delete"),
    );
    // Either call may observe the other's in-flight state; both are retried after the pair has
    // settled, and both must resolve the one tombstone the first publication left.
    let mut revisions = Vec::new();
    for (label, result) in [("first", first), ("second", second)] {
        let deleted = match result {
            SpokeResult::Ok(deleted) => deleted,
            SpokeResult::Reject(reject) if is_in_flight(&reject) => ok(
                harness
                    .port
                    .delete_document(&scope, &racing, "race-delete")
                    .await,
                &format!("the {label} call's settled retry"),
            ),
            SpokeResult::Reject(reject) => {
                panic!("the {label} concurrent duplicate delete: {reject:?}")
            }
        };
        revisions.push(deleted.revision);
    }
    assert_eq!(
        revisions,
        vec![2, 2],
        "both calls answer the first call's receipt, not a fresh delete"
    );
    assert_eq!(harness.head(&collection, "spec.race").await, Some(2));
    assert!(
        harness.deleted(&collection, "spec.race").await,
        "one tombstone, at the first call's revision"
    );

    // A repeated tool delete resolves the original tombstone; another request id on the already
    // tombstoned id is the one absence, and neither appends a second tombstone.
    let replay = ok(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.tool"), "tool-delete")
            .await,
        "the delete replay",
    );
    assert_eq!(replay.revision, 2);
    assert_eq!(
        replay.canonical_name, "docs/spec.tool",
        "the same-id replay names the live predecessor's canonical path"
    );
    assert_eq!(harness.head(&collection, "spec.tool").await, Some(2));

    let absent = reject(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.tool"), "tool-again")
            .await,
        "a second delete of the same document",
    );
    assert_eq!(absent.code, SpokeRejectCode::KnowledgeEntryNotFound);
    assert_eq!(harness.head(&collection, "spec.tool").await, Some(2));

    // One request id cannot name two targets.
    let conflict = reject(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.other"), "tool-delete")
            .await,
        "the same request id on another target",
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);

    // A shared collection is not writable, so the delete is not authorized there.
    let refused = reject(
        harness
            .port
            .delete_document(
                &scope,
                &document("shared:design", "spec.tool"),
                "tool-shared",
            )
            .await,
        "a delete addressed at a shared collection",
    );
    assert_eq!(refused.code, SpokeRejectCode::NotAuthorized);
}

/// AC: a live document delete whose request id is already recorded under another Mind takes the
/// same authorized path as an unknown id (no conflict), while a same-Mind intent still conflicts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_foreign_request_id_takes_the_authorized_delete_path() {
    let harness = Harness::open().await;
    let second = collection_of(SECOND_MIND);
    let scope_first = bound(OWNER, MIND);
    let scope_second = bound(OWNER, SECOND_MIND);

    // Record "shared-id" against the first Mind; the second Mind's caller is not admitted there
    // by the tool, so the id must not be usable as an oracle or a conflict there.
    harness
        .put(
            &scope_first,
            "spec.first",
            "shared-id",
            Some(body("spec.first", "one")),
            None,
        )
        .await;
    harness
        .put(
            &scope_second,
            "spec.second",
            "second-create",
            Some(body("spec.second", "one")),
            None,
        )
        .await;

    let deleted = ok(
        harness
            .port
            .delete_document(
                &scope_second,
                &document(&second, "spec.second"),
                "shared-id",
            )
            .await,
        "a foreign request id on a live delete",
    );
    assert_eq!(
        deleted.revision, 2,
        "the foreign id deletes like a never-used id"
    );
    assert!(harness.deleted(&second, "spec.second").await);
    // The retry derives the same scoped id and replays the first tombstone.
    let replay = ok(
        harness
            .port
            .delete_document(
                &scope_second,
                &document(&second, "spec.second"),
                "shared-id",
            )
            .await,
        "the foreign-id retry",
    );
    assert_eq!(replay.revision, 2);
    assert_eq!(harness.head(&second, "spec.second").await, Some(2));
    // The same Mind's receipt lookup finds its own committed delete under the caller id.
    let receipt = ok(
        harness
            .port
            .write_receipt(&scope_second, "shared-id", None)
            .await,
        "the Mind-scoped receipt lookup",
    );
    match receipt.receipt {
        mindcore_runtime::spoke::entry::receipt::Receipt::Committed(outcomes) => {
            assert_eq!(outcomes.len(), 1);
            assert_eq!(outcomes[0].entry_id, "spec.second");
            assert_eq!(outcomes[0].version, Some(2));
        }
        other => panic!("the second Mind's own delete is committed: {other:?}"),
    }
    // The first Mind still owns its own request under the same id, untouched.
    let first_scope = bound(OWNER, MIND);
    let first_receipt = ok(
        harness
            .port
            .write_receipt(&first_scope, "shared-id", None)
            .await,
        "the first Mind's receipt",
    );
    match first_receipt.receipt {
        mindcore_runtime::spoke::entry::receipt::Receipt::Committed(outcomes) => {
            assert_eq!(outcomes[0].entry_id, "spec.first");
        }
        other => panic!("the first Mind's own write is committed: {other:?}"),
    }

    // A same-Mind intent keeps the caller's id, so its conflict still answers and writes nothing.
    harness
        .put(
            &scope_second,
            "spec.same",
            "same-id",
            Some(body("spec.same", "one")),
            None,
        )
        .await;
    harness
        .put(
            &scope_second,
            "spec.target",
            "target-create",
            Some(body("spec.target", "one")),
            None,
        )
        .await;
    let conflict = reject(
        harness
            .port
            .delete_document(&scope_second, &document(&second, "spec.target"), "same-id")
            .await,
        "a same-Mind request id on another target",
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);
    assert!(!harness.deleted(&second, "spec.target").await);
    assert_eq!(harness.head(&second, "spec.target").await, Some(1));
}

/// QC1-01: a delete whose publish was blocked keeps a released intent and a live target. The peer
/// polls `unknown`, resends the same id, and the gate's retry publishes exactly one tombstone.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_released_delete_resends_the_same_id_and_leaves_one_tombstone() {
    let harness = Harness::open().await;
    let collection = collection_of(MIND);
    let scope = bound(OWNER, MIND);
    harness
        .put(
            &scope,
            "spec.hold",
            "hold-create",
            Some(body("spec.hold", "one")),
            None,
        )
        .await;
    let guard = harness.lock_head(&collection, "spec.hold");
    let refused = harness
        .port
        .delete_document(&scope, &document(&collection, "spec.hold"), "hold-delete")
        .await;
    assert!(
        matches!(refused, SpokeResult::Reject(_)),
        "the blocked publish refuses"
    );
    let state: String = sqlx::query_scalar(
        "SELECT state FROM write_intents \
         WHERE collection = ? AND principal_id = ? AND request_id = ?",
    )
    .bind(&collection)
    .bind(OWNER)
    .bind("hold-delete")
    .fetch_one(
        &mut *harness
            .connection
            .acquire()
            .await
            .expect("the tenant's connection"),
    )
    .await
    .expect("the released intent");
    assert_eq!(state, "released", "the refused publish released its intent");
    std::fs::remove_file(&guard).expect("release the head");

    let first = ok(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.hold"), "hold-delete")
            .await,
        "the resend after the release",
    );
    assert_eq!(first.revision, 2, "the resend publishes the tombstone");
    let replay = ok(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.hold"), "hold-delete")
            .await,
        "the terminal replay",
    );
    assert_eq!(replay.revision, 2);
    assert_eq!(harness.head(&collection, "spec.hold").await, Some(2));
    let changes = harness
        .store
        .log(
            &DocumentVersion {
                document: document(&collection, "spec.hold"),
                version: 1,
            },
            &DocumentVersion {
                document: document(&collection, "spec.hold"),
                version: 2,
            },
        )
        .await
        .expect("the chain");
    assert_eq!(
        changes.iter().filter(|change| change.deleted).count(),
        1,
        "exactly one tombstone"
    );
}

/// QC3-01: when another request has already deleted the target, the original request id answers
/// the uniform absence — never a resend refusal — while its own released intent is reconciled.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_target_deleted_by_another_request_answers_the_uniform_absence() {
    let harness = Harness::open().await;
    let collection = collection_of(MIND);
    let scope = bound(OWNER, MIND);
    harness
        .put(
            &scope,
            "spec.other",
            "other-create",
            Some(body("spec.other", "one")),
            None,
        )
        .await;
    let guard = harness.lock_head(&collection, "spec.other");
    let refused = harness
        .port
        .delete_document(&scope, &document(&collection, "spec.other"), "original-req")
        .await;
    assert!(matches!(refused, SpokeResult::Reject(_)));
    std::fs::remove_file(&guard).expect("release the head");
    // Another request deletes first.
    let deleted = ok(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.other"), "other-req")
            .await,
        "the other delete",
    );
    assert_eq!(deleted.revision, 2);
    // The original id's released intent now sees the target gone: NotFound, not unsettled.
    let absent = reject(
        harness
            .port
            .delete_document(&scope, &document(&collection, "spec.other"), "original-req")
            .await,
        "the original request after another delete",
    );
    assert_eq!(absent.code, SpokeRejectCode::KnowledgeEntryNotFound);
    assert_eq!(harness.head(&collection, "spec.other").await, Some(2));
}

/// AC: a retry that observes the tombstone reconciles the recorded intent deterministically; a
/// different request id stays the uniform absence.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_retry_that_observes_the_tombstone_reconciles_the_intent() {
    let harness = Harness::open().await;
    let collection = collection_of(MIND);
    let scope = bound(OWNER, MIND);
    harness
        .put(
            &scope,
            "spec.settled",
            "settled-create",
            Some(body("spec.settled", "one")),
            None,
        )
        .await;
    let first = ok(
        harness
            .port
            .delete_document(
                &scope,
                &document(&collection, "spec.settled"),
                "settled-delete",
            )
            .await,
        "the first delete",
    );
    assert_eq!(first.revision, 2);
    // The retry is issued after the tombstone exists: the missing-head path reconciles the intent.
    let retry = ok(
        harness
            .port
            .delete_document(
                &scope,
                &document(&collection, "spec.settled"),
                "settled-delete",
            )
            .await,
        "the tombstone-observing retry",
    );
    assert_eq!(retry.revision, first.revision);
    assert_eq!(harness.head(&collection, "spec.settled").await, Some(2));
    let distinct = reject(
        harness
            .port
            .delete_document(
                &scope,
                &document(&collection, "spec.settled"),
                "settled-other",
            )
            .await,
        "a distinct delete of the tombstoned document",
    );
    assert_eq!(distinct.code, SpokeRejectCode::KnowledgeEntryNotFound);
    assert_eq!(harness.head(&collection, "spec.settled").await, Some(2));
}

fn principal(id: &str) -> spoke_schemas::Principal {
    serde_json::from_value(json!({
        "principal_id": id,
        "extensions": { "mindcore": { "tenant": TENANT } }
    }))
    .expect("principal JSON matches the schema")
}

/// AC: an old client's request carries no carrier selection, so its scope and bytes are unchanged,
/// and the M22 peer batch carrier keeps deriving stable request ids.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_old_client_bytes_and_the_batch_carrier_stay_stable() {
    let harness = Harness::open().await;
    let collection = collection_of(MIND);
    let scope = bound(OWNER, MIND);
    harness
        .put(
            &scope,
            "spec.brief",
            "create-1",
            Some(body("spec.brief", "one")),
            None,
        )
        .await;
    ok(
        mindcore_runtime::spoke::entry::catchup::catch_up_collection(
            &harness.connection,
            &harness.store,
            &collection,
        )
        .await,
        "the projection walk",
    );

    // An old client sends a scope with no `mindcore` namespace; it selects no carrier.
    let plain: Scope = serde_json::from_value(json!({ "scope_id": MIND })).expect("a plain scope");
    let request = ok(carrier::Request::from_scope(&plain), "the plain scope");
    assert_eq!(request, carrier::Request::default());

    // The served list's entries carry no carrier extension unless a hint asked for one.
    let listed = ok(
        harness.port.list_scoped_knowledge_entries(&scope).await,
        "the no-hint list",
    );
    for entry in &listed {
        assert!(
            entry.extensions.is_empty(),
            "a no-hint list keeps the old client's entry bytes"
        );
    }

    let fetched = ok(
        harness
            .port
            .get_scoped_knowledge_entry(&scope, "spec.brief")
            .await,
        "the unqualified get",
    );
    assert!(fetched.extensions.is_empty());

    // M22's peer batch carrier derives its gate request id from the identity, not the clock.
    let identity = mindcore_runtime::spoke::entry::batch::BatchIdentity {
        batch_id: "batch-1".to_owned(),
        family: mindcore_runtime::spoke::entry::batch::Family::Documents,
        correction_round: 0,
    };
    let first = ok(
        identity.request_id(MIND, "spec.brief"),
        "the carrier request id",
    );
    let second = ok(
        identity.request_id(MIND, "spec.brief"),
        "the carrier request id",
    );
    let other = ok(
        identity.request_id(MIND, "spec.plan"),
        "the other item's request id",
    );
    assert_eq!(first, second, "the carrier is deterministic");
    assert_ne!(first, other, "each item derives its own request id");
    assert!(
        carrier::FEATURES.contains(&mindcore_runtime::spoke::entry::batch::BATCH_FEATURE),
        "the manifest declares the peer batch carrier"
    );
    let revision = ok(
        harness
            .history
            .history(
                &principal(OWNER),
                &scope,
                &document(&collection, "spec.brief"),
                1,
            )
            .await,
        "the qualified history",
    );
    assert_eq!(
        revision.version.version, 1,
        "the qualified history resolves the same published version"
    );
}
