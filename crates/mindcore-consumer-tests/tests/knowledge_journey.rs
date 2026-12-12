//! The external knowledge journey over the public `mindcore-runtime` API only.
//!
//! A host activates its tenant, seeds one shared source, opens a Mind with the adoption route,
//! then adopts that source, writes a document, searches it, writes 513 ordinary knowledge rows
//! through `knowledge_put` and pages the whole collection. The store and its authorities are
//! dropped and rebuilt from the same root, and the reopened handle repeats the adoption, reads
//! the document's exact bytes, searches again and walks the same rows in the same order.
//!
//! Nothing here constructs an internal DTO, opens a transaction or names a crate beneath the
//! runtime: every request and answer is one of the SPOKE DTOs the runtime re-exports.

use std::num::NonZeroU32;
use std::sync::Arc;

use mindcore_runtime::ingest::SourceDocument;
use mindcore_runtime::minds::{self, CreateMind};
use mindcore_runtime::{
    activation, authority_database, AdoptionRoute, CallerId, KnowledgeAdoptRequest, KnowledgeEntry,
    KnowledgeScope, Mind, MindStore, Principal, SpokeRejectCode, SpokeResult, TenantAuthorities,
    TenantRepos,
};
use serde_json::json;
use tempfile::TempDir;

const OWNER: &str = "caller_wren";
const TENANT: &str = "acme";
const SHARED_SCOPE: &str = "spc_shared";
const SHARED_COLLECTION: &str = "shared";
const SHARED_ENTRY: &str = "ke_shared";
/// The collected rows past the bounded list's 512-entry contract.
const ROWS: u32 = 513;
const DOCUMENT: &str = "spec.notes";
const PROSE: &str = "Silver birch bark under snow\n";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn reject_code<T>(result: SpokeResult<T>) -> SpokeRejectCode {
    match result {
        SpokeResult::Reject(reject) => reject.code,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

/// One activated tenant, its shared source row, one Mind and the route the handle adopts from.
struct Host {
    _dir: TempDir,
    store: MindStore,
    store_path: std::path::PathBuf,
    /// The authority root every handle was opened under: a cold reopen rebuilds them all from it.
    root: std::path::PathBuf,
    repos: Arc<TenantRepos>,
    principal: Principal,
    mind: String,
}

/// The host setup the documented facade asks for, in its order: the cache, the tenant's authority
/// store, the activation seed the document gate requires, the shared source row, then the Mind.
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
    // The one shared row every adoption below copies, on the collection the route names. It is
    // the host's configuration of the shared source, not an operation of the journey.
    ok(store
        .knowledge(KnowledgeScope::new(SHARED_COLLECTION))
        .write_carrier_entry(row(SHARED_ENTRY), None)
        .await);
    let created = ok(minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Knowledge".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let principal: Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {"mindcore": {"tenant": TENANT}},
    }))
    .expect("the host principal");
    Host {
        _dir: dir,
        store,
        store_path,
        root,
        repos,
        principal,
        mind: created.id.as_str().to_owned(),
    }
}

impl Host {
    async fn handle(&self) -> Mind {
        let handle = ok(Mind::open_authenticated(
            &self.store,
            self.principal.clone(),
            &self.mind,
            &self.repos,
        )
        .await);
        handle.with_adoption_route(AdoptionRoute {
            scope_id: SHARED_SCOPE.to_owned(),
            source: KnowledgeScope::new(SHARED_COLLECTION),
        })
    }
}

/// Drop the store and every authority it was opened through, then rebuild them from the same
/// root, so nothing below the handle answers from the tenant connection the journey wrote through.
async fn reopen(host: Host) -> Host {
    let Host {
        _dir,
        store,
        store_path,
        root,
        repos,
        principal,
        mind,
    } = host;
    store.close().await;
    drop(repos);
    let authorities = Arc::new(ok(TenantAuthorities::open(root.clone()).await));
    let tenant = ok(authorities.for_tenant(TENANT).await);
    let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
    ok(repos.for_tenant(TENANT).await);
    assert_eq!(
        authority_database(&tenant),
        store_path,
        "the rebuilt tenant is the one the journey wrote in"
    );
    let store = MindStore::open(&store_path)
        .await
        .expect("the authority store reopens");
    Host {
        _dir,
        store,
        store_path,
        root,
        repos,
        principal,
        mind,
    }
}

/// One ordinary knowledge row: a confirmed character with a source anchor, the shape a public
/// fact put carries.
fn row(entry_id: &str) -> KnowledgeEntry {
    serde_json::from_value(json!({
        "schema_version": 1,
        "entry_id": entry_id,
        "entry_type": "character",
        "canonical_name": format!("row {entry_id}"),
        "status": "confirmed",
        "body": {},
        "extensions": {},
        "revision": 1,
        "source_anchor": {
            "schema_version": 1,
            "source_id": format!("docs/{entry_id}"),
            "extensions": {"mindcore": {}},
        },
    }))
    .expect("a valid knowledge row")
}

fn adopt_request(mind: &str) -> KnowledgeAdoptRequest {
    serde_json::from_value(json!({
        "source_scope_id": SHARED_SCOPE,
        "source_entry_id": SHARED_ENTRY,
        "source_revision": 1,
        "destination_scope_id": mind,
        "idempotency_key": format!("{SHARED_ENTRY}-1"),
    }))
    .expect("an adoption request")
}

fn source(bytes: &str) -> SourceDocument {
    SourceDocument {
        entry_id: DOCUMENT.to_owned(),
        bytes: bytes.to_owned(),
    }
}

fn page_limit() -> NonZeroU32 {
    NonZeroU32::new(200).expect("a positive page limit")
}

/// Every id this handle's page path visits, in answer order.
///
/// The walk is bounded by the fixture's own page count, so a cursor that stalls or repeats fails
/// at the offending page instead of hanging the proof before its assertions run.
async fn walk(mind: &Mind) -> Vec<String> {
    let mut ids = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..4 {
        let page = ok(mind
            .knowledge_list_page(page_limit(), cursor.as_deref())
            .await);
        ids.extend(page.entries.iter().map(|entry| entry.entry_id.clone()));
        match page.next_cursor {
            Some(next) => {
                assert!(!page.entries.is_empty(), "a continued page is never empty");
                assert_ne!(
                    cursor.as_deref(),
                    Some(next.as_str()),
                    "the cursor advances"
                );
                cursor = Some(next);
            }
            None => return ids,
        }
    }
    panic!("the walk did not end within its page bound");
}

/// The collection's complete live row set in ascending id order: every written row, the carrier
/// the create answer named and the adopted copy the adoption answer named.
fn expected_ids(carrier: &str, adopted: &str) -> Vec<String> {
    let mut ids: Vec<String> = (0..ROWS).map(|index| format!("ke_{index:04}")).collect();
    ids.push(carrier.to_owned());
    ids.push(adopted.to_owned());
    ids.sort();
    ids
}

#[tokio::test]
async fn the_knowledge_journey_survives_a_store_reopen() {
    let host = host().await;
    let mind = host.mind.clone();
    let handle = host.handle().await;

    // Adoption: the copy keeps the configured source's anchor and answers the repeat.
    let adopted = ok(handle.adopt(&adopt_request(&mind)).await);
    let adopted = serde_json::to_value(&adopted).expect("the adoption answer prints");
    assert_eq!(adopted["outcome"], "adopted");
    assert_eq!(adopted["entry"]["entry_id"], SHARED_ENTRY);
    let adopted_id = adopted["entry"]["entry_id"]
        .as_str()
        .expect("the adoption answer names the copy")
        .to_owned();
    let expected = expected_ids(handle.carrier_entry_id(), &adopted_id);
    assert_eq!(
        adopted["entry"]["adoption_anchor"]["source_scope_id"],
        SHARED_SCOPE
    );
    assert_eq!(adopted["entry"]["adoption_anchor"]["source_revision"], 1);

    // One document through the same gate an import reaches: the answer carries its receipt and
    // the exact text, and it is not a row of the live collection.
    let written = ok(handle.write_document(&source(PROSE), None, "req-1").await);
    assert_eq!(written.entry_id, DOCUMENT);
    assert_eq!(written.revision, Some(1));
    let written = serde_json::to_value(&written).expect("the document answer prints");
    assert_eq!(
        written["extensions"]["mindcore"]["write_receipt"]["request_id"], "req-1",
        "the gate's receipt travels with the answer"
    );

    // 513 ordinary rows, then the whole collection past the bounded list's contract.
    for index in 0..ROWS {
        ok(handle
            .knowledge_put(
                row(&format!("ke_{index:04}")),
                None,
                &format!("seed-{index:04}"),
            )
            .await);
    }
    let seen = walk(&handle).await;
    assert_eq!(
        seen, expected,
        "every live row exactly once, in ascending id order"
    );
    // The bounded list refuses on its capacity, a normal deterministic outcome: the reason names
    // the collection over the bound, and no fault code is pinned as part of the contract.
    let capacity = match handle.knowledge_list().await {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("the bounded list keeps its 512-row refusal"),
    };
    assert_eq!(
        capacity
            .details
            .as_ref()
            .and_then(|details| details.get("reason"))
            .and_then(serde_json::Value::as_str),
        Some("COLLECTION_OVER_CAPACITY"),
        "the bounded list refuses on capacity"
    );

    // Admitted search ranks the document this handle wrote.
    let hits = ok(handle.search("birch", 10).await);
    assert!(
        hits.iter()
            .any(|hit| hit.handle.document.entry_id == DOCUMENT),
        "the written document is searchable: {hits:?}"
    );

    // A cursor is bound to the Mind that minted it.
    let first = ok(handle.knowledge_list_page(page_limit(), None).await);
    let cursor = first.next_cursor.clone().expect("the read continues");
    let other = ok(minds::create(
        &host.store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Other".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await);
    let elsewhere = ok(Mind::open_authenticated(
        &host.store,
        host.principal.clone(),
        other.id.as_str(),
        &host.repos,
    )
    .await);
    assert_eq!(
        reject_code(
            elsewhere
                .knowledge_list_page(page_limit(), Some(&cursor))
                .await
        ),
        SpokeRejectCode::CursorInvalid,
        "another Mind cannot continue this page"
    );
    drop(elsewhere);

    // The whole host composition is dropped and rebuilt from the same root, so every answer
    // below comes from a cold store.
    drop(handle);
    let host = reopen(host).await;
    let reopened = host.handle().await;

    // The same key replays the answer its own receipt recorded: a cold store still answers
    // the first adoption, never a second copy under a different outcome.
    let repeat = ok(reopened.adopt(&adopt_request(&mind)).await);
    let repeat = serde_json::to_value(&repeat).expect("the adoption answer prints");
    assert_eq!(repeat["outcome"], "adopted");
    assert_eq!(repeat["entry"]["revision"], adopted["entry"]["revision"]);

    assert_eq!(
        ok(reopened.read_document(DOCUMENT, 1).await).bytes,
        PROSE,
        "the document's exact bytes come back after a reopen"
    );
    assert!(
        ok(reopened.search("birch", 10).await)
            .iter()
            .any(|hit| hit.handle.document.entry_id == DOCUMENT),
        "the document is searchable after a reopen"
    );
    assert_eq!(
        walk(&reopened).await,
        expected,
        "the reopened collection pages the same ordered ids"
    );

    // A row arriving between pages moves the snapshot, so the cursor refuses rather than
    // restarting or skipping.
    let first = ok(reopened.knowledge_list_page(page_limit(), None).await);
    let cursor = first.next_cursor.clone().expect("the read continues");
    ok(reopened
        .knowledge_put(row("ke_late"), None, "seed-late")
        .await);
    assert_eq!(
        reject_code(
            reopened
                .knowledge_list_page(page_limit(), Some(&cursor))
                .await
        ),
        SpokeRejectCode::CursorInvalid,
        "a changed snapshot refuses the cursor"
    );
}
