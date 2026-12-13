//! `Mind::document_count` as a consumer reads it: the authorized number of documents a Mind holds
//! now, before any analysis.
//!
//! Counts use the public `mindcore-runtime` surface over an activated tenant. SQL only arranges
//! disclosure (including `owner-private`), a second principal's `knowledge_read` grant and its
//! revocation, missing projections, retired records and corrupt metadata.

use std::path::PathBuf;
use std::sync::Arc;

use mindcore_runtime::ingest::SourceDocumentInput;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, CallerId, Mind, MindId, MindStore, Principal, SpokeReject,
    SpokeRejectCode, SpokeResult, TenantAuthorities, TenantRepos,
};
use mindcore_sqlite::ConnectionHandle;
use serde_json::json;
use spoke_schemas::data::knowledge_entry::{KnowledgeEntryBody, KnowledgeEntryCanonicalName};
use spoke_schemas::KnowledgeEntry;
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const VISITOR: &str = "caller_mira";
const TENANT: &str = "acme";
const PLAIN: &str = "Hello world\nThis is plain text, not a canonical document.\n";
const NOTES: &str =
    "# Notes\n\n- one\n- two\n\nSome *emphasis* and a [link](https://example.com).\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("{}: {}", reject.code, reject.message),
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn source(bytes: &str, path: &str) -> SourceDocumentInput {
    SourceDocumentInput {
        bytes: bytes.to_owned(),
        path: Some(path.to_owned()),
    }
}

/// One activated tenant, its authority database, one Mind and an authenticated handle.
struct Host {
    _dir: TempDir,
    store: MindStore,
    store_path: PathBuf,
    /// The authority root every handle was opened under: a cold reopen rebuilds them all from it.
    root: PathBuf,
    repos: Arc<TenantRepos>,
    mind: String,
    handle: Mind,
}

async fn host() -> Host {
    let dir = TempDir::new().expect("temporary root");
    let root = dir.path().join("root");
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    ok(activation::activate(&tenant.connection).await);
    let store_path = authority_database(&tenant);
    let store = MindStore::open(&store_path)
        .await
        .expect("the tenant authority store");
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Count".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let handle = open(&store, OWNER, created.id.as_str(), &repos).await;
    Host {
        _dir: dir,
        store,
        store_path,
        root,
        repos,
        mind: created.id.as_str().to_owned(),
        handle,
    }
}

fn principal(caller: &str) -> Principal {
    serde_json::from_value(json!({
        "principal_id": caller,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal")
}

async fn open(store: &MindStore, caller: &str, mind: &str, repos: &Arc<TenantRepos>) -> Mind {
    ok(Mind::open_authenticated(store, principal(caller), mind, repos).await)
}

impl Host {
    /// One more Mind of this tenant's authority database, owned by `owner`.
    async fn another_mind(&self, owner: &str, display_name: &str) -> String {
        ok(minds::create(
            &self.store,
            &CreateMind {
                mind_id: None,
                display_name: Some(display_name.to_owned()),
                owner: CallerId::new(owner),
            },
        )
        .await)
        .id
        .as_str()
        .to_owned()
    }

    /// The same Mind reopened cold: the store and every authority it was opened through are closed
    /// and rebuilt from the same root, so nothing below the handle answers from a live pool.
    async fn reopen(self) -> Self {
        let Host {
            _dir,
            store,
            store_path,
            root,
            repos,
            mind,
            handle,
        } = self;
        drop(handle);
        store.close().await;
        drop(repos);
        let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
        let tenant = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        assert_eq!(
            authority_database(&tenant),
            store_path,
            "the rebuilt tenant is the one the documents were imported into"
        );
        let store = MindStore::open(&store_path)
            .await
            .expect("the authority store reopens");
        let handle = open(&store, OWNER, &mind, &repos).await;
        Host {
            _dir,
            store,
            store_path,
            root,
            repos,
            mind,
            handle,
        }
    }
}

/// One extra live grant row carrying only `knowledge_read`, which the public grant request does not
/// issue on its own: a reader of the same Mind who can see it but neither writes nor administers.
async fn read_grant(store: &MindStore, mind: &str, grantee: &str) {
    sqlx::query(
        "INSERT INTO memory_grants \
         (grant_id, space_id, subject_id, principal_id, capabilities_json, context_ids_json, \
          shared_access, expires_at, revoked_at, revision, created_at) \
         VALUES (?, ?, NULL, ?, '[\"knowledge_read\"]', '[]', 0, NULL, NULL, 1, ?)",
    )
    .bind(format!("grt_read_{grantee}"))
    .bind(mind)
    .bind(grantee)
    .bind("2026-12-14T00:00:00Z")
    .execute(&mut *store.connection().acquire().await.expect("conn"))
    .await
    .expect("the reader's grant");
}

/// The document's own disclosure record, which only the gate writes: `owner-private` and its owner,
/// or `None`/`None` for the shared row an import writes.
async fn set_disclosure(
    connection: &ConnectionHandle,
    collection: &str,
    entry_id: &str,
    disclosure: Option<&str>,
    owner: Option<&str>,
) {
    let mut connection = connection.acquire().await.expect("the store's connection");
    let payload: String = sqlx::query_scalar(
        "SELECT payload FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
    )
    .bind(collection)
    .bind(entry_id)
    .fetch_one(&mut *connection)
    .await
    .expect("the document's row");
    let mut entry: serde_json::Value = serde_json::from_str(&payload).expect("the entry");
    entry["disclosure"] = disclosure.map_or(serde_json::Value::Null, |value| json!(value));
    entry["owner"] = owner.map_or(serde_json::Value::Null, |value| json!(value));
    sqlx::query(
        "UPDATE knowledge_entries SET payload = ?, updated_at = ? \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(entry.to_string())
    .bind("2026-12-14T00:00:00Z")
    .bind(collection)
    .bind(entry_id)
    .execute(&mut *connection)
    .await
    .expect("the rewritten disclosure row");
}

/// One ordinary Fact of the Mind's own collection, anchored as a public put requires.
fn fact(entry_id: &str, name: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(name.to_owned())
            .expect("a valid canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_owned(),
        entry_type: "character".to_owned(),
        extensions: std::collections::HashMap::new(),
        modules: std::collections::HashMap::new(),
        owner: None,
        revision: Some(1),
        // SAFETY: the wire baseline is one; see .agents/specs/architecture/mind-model.md
        schema_version: unsafe { std::num::NonZeroU64::new_unchecked(1) },
        source_anchor: Some(
            serde_json::from_value(json!({
                "schema_version": 1,
                "source_id": format!("docs/{entry_id}"),
                "extensions": {"mindcore": {}},
            }))
            .expect("a valid Fact source anchor"),
        ),
        status: "confirmed".to_owned(),
        updated_at: None,
    }
}

// A Mind that holds no material answers zero, and the answer is stable: the carrier row every Mind
// opens with is ordinary knowledge, not a document.
#[tokio::test]
async fn a_mind_that_holds_no_material_answers_zero() {
    let host = host().await;
    assert_eq!(ok(host.handle.document_count().await), 0);
    assert_eq!(
        ok(host.handle.document_count().await),
        0,
        "a count is a read: it writes nothing that a second count would see"
    );
}

// The count separates "no material" from "imported, not analyzed yet" before any run: two imported
// documents answer two while every analysis bit is still false and no run exists.
#[tokio::test]
async fn a_fresh_import_counts_as_material_before_any_run() {
    let host = host().await;
    let imported = ok(host
        .handle
        .import_source_documents(
            "count-fresh",
            &[
                source(PLAIN, "notes/plain.md"),
                source(NOTES, "notes/notes.md"),
            ],
        )
        .await);
    let imported_ids: Vec<String> = imported
        .result
        .documents
        .iter()
        .map(|document| document.entry_id.clone())
        .collect();
    assert_eq!(imported_ids.len(), 2);

    let knowledge_before = ok(host.handle.knowledge_list().await).len();
    assert_eq!(ok(host.handle.document_count().await), 2);
    assert!(
        ok(host.handle.list_ingest_runs().await).is_empty(),
        "no analysis was started by importing or by counting"
    );
    let identities = ok(host
        .handle
        .source_identities(&[
            source(PLAIN, "notes/plain.md"),
            source(NOTES, "notes/notes.md"),
        ])
        .await);
    assert!(
        identities
            .iter()
            .all(|identity| identity.present && !identity.analyzed),
        "imported material is present and unanalyzed"
    );
    assert_eq!(
        ok(host.handle.knowledge_list().await).len(),
        knowledge_before,
        "the count is not a knowledge write"
    );
    assert_eq!(ok(host.handle.document_count().await), 2);
}

#[tokio::test]
async fn live_documents_count_without_projected_heads_but_retired_ones_do_not() {
    let host = host().await;
    let imported = ok(host
        .handle
        .import_source_documents(
            "count-unprojected",
            &[
                source(PLAIN, "notes/plain.md"),
                source(NOTES, "notes/notes.md"),
            ],
        )
        .await);
    let collection = &host.handle.row().knowledge.collection;
    let documents = &imported.result.documents;
    sqlx::query("DELETE FROM documents WHERE collection = ?")
        .bind(collection)
        .execute(&mut *host.store.connection().acquire().await.expect("conn"))
        .await
        .expect("clear any projected heads");
    assert_eq!(ok(host.handle.document_count().await), 2);

    sqlx::query(
        "UPDATE knowledge_entries SET superseded_by = ? WHERE collection = ? AND entry_id = ?",
    )
    .bind(&documents[1].entry_id)
    .bind(collection)
    .bind(&documents[0].entry_id)
    .execute(&mut *host.store.connection().acquire().await.expect("conn"))
    .await
    .expect("supersede the first document");
    assert_eq!(ok(host.handle.document_count().await), 1);

    sqlx::query(
        "UPDATE knowledge_entries SET revoked_at = ? WHERE collection = ? AND entry_id = ?",
    )
    .bind("2026-12-14T00:00:01Z")
    .bind(collection)
    .bind(&documents[1].entry_id)
    .execute(&mut *host.store.connection().acquire().await.expect("conn"))
    .await
    .expect("withdraw the remaining document");
    assert_eq!(ok(host.handle.document_count().await), 0);
}

#[tokio::test]
async fn an_undecodable_disclosure_record_cannot_add_to_the_count() {
    let host = host().await;
    let sources = [
        source(PLAIN, "notes/plain.md"),
        source(NOTES, "notes/notes.md"),
    ];
    let imported = ok(host
        .handle
        .import_source_documents("count-corrupt", &sources)
        .await);
    assert_eq!(ok(host.handle.document_count().await), 2);
    sqlx::query(
        "UPDATE knowledge_entries SET payload = json_set(payload, '$.schema_version', 0) \
         WHERE collection = ? AND entry_id = ?",
    )
    .bind(&host.handle.row().knowledge.collection)
    .bind(&imported.result.documents[0].entry_id)
    .execute(&mut *host.store.connection().acquire().await.expect("conn"))
    .await
    .expect("invalidate the required nonzero version without changing the disclosure fields");

    let identities = ok(host.handle.source_identities(&sources).await);
    assert!(!identities[0].present);
    assert!(identities[1].present);
    assert_eq!(ok(host.handle.document_count().await), 1);
}

// Equal bytes are one document whichever path or batch declares them: an in-batch alias adds no
// row, and a later batch over the same content is refused without changing the count.
#[tokio::test]
async fn an_alias_of_the_same_bytes_counts_once() {
    let host = host().await;
    ok(host
        .handle
        .import_source_documents(
            "count-alias",
            &[
                source(PLAIN, "notes/plain.md"),
                source(PLAIN, "notes/copy.md"),
                source(NOTES, "notes/notes.md"),
            ],
        )
        .await);
    assert_eq!(ok(host.handle.document_count().await), 2);

    let late = refused(
        host.handle
            .import_source_documents("count-alias-late", &[source(PLAIN, "notes/late.md")])
            .await,
    );
    assert_eq!(late.code, SpokeRejectCode::KnowledgeEntryAlreadyExists);
    assert_eq!(
        ok(host.handle.document_count().await),
        2,
        "a refused alias neither adds nor replaces a document"
    );
}

// The count survives a relaunch: it is read from the authority, never from a handle's memory.
#[tokio::test]
async fn a_reopen_answers_the_same_count() {
    let host = host().await;
    assert_eq!(ok(host.handle.document_count().await), 0);
    ok(host
        .handle
        .import_source_documents(
            "count-reopen",
            &[
                source(PLAIN, "notes/plain.md"),
                source(NOTES, "notes/notes.md"),
            ],
        )
        .await);
    let reopened = host.reopen().await;
    assert_eq!(ok(reopened.handle.document_count().await), 2);
    assert!(
        ok(reopened
            .handle
            .source_identities(&[source(PLAIN, "notes/plain.md")])
            .await)[0]
            .present,
        "the reopened handle still holds the imported document"
    );
}

// Ordinary knowledge is not material: a settled Fact of the same collection leaves the count
// exactly where the documents put it.
#[tokio::test]
async fn ordinary_knowledge_is_not_counted() {
    let host = host().await;
    ok(host
        .handle
        .import_source_documents("count-ordinary", &[source(PLAIN, "notes/plain.md")])
        .await);
    assert_eq!(ok(host.handle.document_count().await), 1);
    ok(host
        .handle
        .knowledge_put(
            fact("ke_count_fact", "The station is closed"),
            None,
            "kp-count",
        )
        .await);
    assert_eq!(
        ok(host.handle.document_count().await),
        1,
        "a Fact is knowledge, not one of the Mind's documents"
    );
    assert!(ok(host.handle.knowledge_list().await)
        .iter()
        .any(|entry| entry.entry_id == "ke_count_fact"));
}

// The count is Mind-scoped: two Minds of one tenant count their own collections and never each
// other's documents.
#[tokio::test]
async fn another_mind_counts_only_its_own_documents() {
    let host = host().await;
    ok(host
        .handle
        .import_source_documents(
            "count-first-mind",
            &[
                source(PLAIN, "notes/plain.md"),
                source(NOTES, "notes/notes.md"),
            ],
        )
        .await);
    let second = host.another_mind(OWNER, "Second").await;
    let second_handle = open(&host.store, OWNER, &second, &host.repos).await;
    assert_eq!(ok(second_handle.document_count().await), 0);
    ok(second_handle
        .import_source_documents("count-second-mind", &[source(NOTES, "notes/notes.md")])
        .await);
    assert_eq!(ok(second_handle.document_count().await), 1);
    assert_eq!(
        ok(host.handle.document_count().await),
        2,
        "the second Mind's import is not the first Mind's material"
    );
}

// The count answers the caller's own view: a document disclosed only to its owner is absent from
// another reader's count while the shared one is counted for both.
#[tokio::test]
async fn another_principal_counts_only_what_is_disclosed_to_it() {
    let host = host().await;
    let imported = ok(host
        .handle
        .import_source_documents(
            "count-disclosure",
            &[
                source(PLAIN, "notes/plain.md"),
                source(NOTES, "notes/notes.md"),
            ],
        )
        .await);
    let private = imported.result.documents[0].entry_id.clone();
    let collection = host.handle.row().knowledge.collection.clone();
    set_disclosure(
        &host.store.connection(),
        &collection,
        &private,
        Some("owner-private"),
        Some(OWNER),
    )
    .await;

    assert_eq!(ok(host.handle.document_count().await), 2);
    read_grant(&host.store, &host.mind, VISITOR).await;
    let visitor = open(&host.store, VISITOR, &host.mind, &host.repos).await;
    assert_eq!(
        ok(visitor.document_count().await),
        1,
        "the shared document is counted and the owner-private one is not"
    );

    // The owner's own private document is still counted for the owner, and the disclosure is the
    // only reason the two answers differ.
    set_disclosure(&host.store.connection(), &collection, &private, None, None).await;
    assert_eq!(
        ok(visitor.document_count().await),
        2,
        "a shared document is counted for every reader of the collection"
    );

    // A disclosure outside the core vocabulary proves nothing and discloses to nobody, its owner
    // included: the count withholds it from both answers rather than admitting it by default.
    set_disclosure(
        &host.store.connection(),
        &collection,
        &private,
        Some("team-audience"),
        Some(OWNER),
    )
    .await;
    assert_eq!(ok(host.handle.document_count().await), 1);
    assert_eq!(ok(visitor.document_count().await), 1);
}

// A reader whose covering grant is gone is refused, never answered zero: an unreadable set and an
// empty set are different facts, and the same open handle observes the revocation.
#[tokio::test]
async fn a_revoked_grant_refuses_rather_than_answering_zero() {
    let host = host().await;
    ok(host
        .handle
        .import_source_documents("count-revoked", &[source(PLAIN, "notes/plain.md")])
        .await);
    read_grant(&host.store, &host.mind, VISITOR).await;
    let visitor = open(&host.store, VISITOR, &host.mind, &host.repos).await;
    assert_eq!(ok(visitor.document_count().await), 1);

    sqlx::query(
        "UPDATE memory_grants SET revoked_at = ?, revision = revision + 1 WHERE grant_id = ?",
    )
    .bind("2026-12-14T00:00:01Z")
    .bind(format!("grt_read_{VISITOR}"))
    .execute(&mut *host.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the grant revocation");

    assert_eq!(
        refused(visitor.document_count().await).code,
        SpokeRejectCode::NotAuthorized,
        "a revoked reader is refused, not told the Mind is empty"
    );
    assert_eq!(
        ok(host.handle.document_count().await),
        1,
        "the owner's own grant is untouched"
    );
}

// A handle opened without the authenticated composition has no caller, so it has no authorized
// count: the absent capability refuses instead of answering zero.
#[tokio::test]
async fn an_in_process_handle_has_no_authorized_count() {
    let host = host().await;
    let in_process = ok(Mind::open(
        &host.store,
        &CallerId::new(OWNER),
        &MindId::new(host.mind.clone()),
    )
    .await);
    assert_eq!(
        refused(in_process.document_count().await).code,
        SpokeRejectCode::NotAuthorized,
        "a handle with no authenticated composition has no authorized count"
    );
}
