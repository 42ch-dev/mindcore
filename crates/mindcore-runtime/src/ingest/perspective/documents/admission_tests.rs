//! Behavior of the authorized read of settled facts: real settlement through the reviewed
//! documents path, journaled as the driver journals it, then read back after a reopen.

use std::sync::Arc;

use mindcore_base::boundary::CallerId;
use mindcore_spoke::entry::{activation, TenantRepos};
use mindcore_spoke::MemoryAdapter;
use mindcore_sqlite::ingest::{self, ProposalRow, RunKey};
use mindcore_sqlite::{MindStore, TenantAuthorities};
use serde_json::json;
use spoke_operations::{jcs_sha256_hex, SpokeResult};
use spoke_schemas::Principal;
use tempfile::TempDir;

use super::{AdmittedItem, ItemFamily, MAX_CITED_ITEMS};
use crate::ingest::perspective::{
    settle_claims, validate_access_output, validate_claim_output, validate_claim_review,
    AccessRecord, DocumentLeg, METHODOLOGY_VERSION,
};
use crate::ingest::{source_identity, DocumentImport, IngestChunk, SourceDocument};
use crate::mind::Mind;
use crate::minds::{self, CreateMind};

const OWNER: &str = "caller_admission";
const TENANT: &str = "acme";
const SUBJECT: &str = "subj_admission";
const DOCUMENT: &str =
    "# 观测记录 · 10 月 22 日\n\n观测：华山松结实良好。\n备忘：补给船 11 月 28 日到站。\n";
const FACT: &str = "观测：华山松结实良好。";
const SHIP: &str = "补给船 11 月 28 日到站。";
const DATE: &str = "10 月 22 日";
const DATE_QUOTE: &str = "观测记录 · 10 月 22 日";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn access() -> AccessRecord {
    ok(validate_access_output(
        &json!({ "access": "experienced", "anchors": [FACT], "date_quote": DATE_QUOTE }),
        DOCUMENT,
    ))
}

fn chunk(chunk_id: &str, ordinal: u32) -> IngestChunk {
    IngestChunk {
        chunk_id: chunk_id.to_owned(),
        document_id: source_identity(DOCUMENT).entry_id,
        version: 1,
        ordinal,
        start: 0,
        end: DOCUMENT.len() as u64,
        digest: blake3::hash(DOCUMENT.as_bytes()).to_hex().to_string(),
        state: "declared".to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

fn leg<'a>(
    document: &'a str,
    digest: &'a str,
    entry_id: &'a str,
    chunk: &'a IngestChunk,
    access: &'a AccessRecord,
) -> DocumentLeg<'a> {
    DocumentLeg {
        document: super::PinnedDocument {
            document_id: entry_id,
            version: 1,
            digest,
            bytes: document,
        },
        chunk,
        access,
    }
}

/// One claim validated and reviewed as accepted, ready for real settlement.
fn reviewed(
    leg: &DocumentLeg<'_>,
    family: &str,
    text: &str,
    fact: &str,
) -> Vec<super::ReviewedFactClaim> {
    let reply = json!({ "claims": [{
        "family": family,
        "kind": "observation",
        "text": text,
        "as_of": DATE,
        "facts": [fact],
        "prior": [],
    }] });
    let claims = ok(validate_claim_output(&reply, leg, &[]));
    let review =
        json!({ "decisions": [{ "index": 0, "action": "accept", "reason": "supported" }] });
    ok(validate_claim_review(&review, &claims))
}

struct Fixture {
    dir: TempDir,
    store: MindStore,
    repos: Arc<TenantRepos>,
    principal: Principal,
}

impl Fixture {
    async fn new() -> Self {
        let dir = TempDir::new().expect("a temporary root");
        let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(activation::activate(&authority.connection).await);
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the authority store");
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        Fixture {
            dir,
            store,
            repos,
            principal,
        }
    }

    async fn create_mind(&self, name: &str) -> String {
        let created = ok(minds::create(
            &self.store,
            &CreateMind {
                mind_id: None,
                display_name: Some(name.to_owned()),
                owner: CallerId::new(OWNER),
            },
        )
        .await);
        let space = created.id.as_str().to_owned();
        let caller: Principal = serde_json::from_value(json!({
            "principal_id": OWNER,
            "extensions": {},
        }))
        .expect("the test principal");
        let mut lease = self
            .store
            .connection()
            .acquire()
            .await
            .expect("a connection");
        let mut tx = lease.transaction().await.expect("begin the subject write");
        let staged = MemoryAdapter::new(false)
            .ensure_subject(
                &mut tx,
                &caller,
                json!({ "space_id": space, "subject_id": SUBJECT }),
            )
            .await;
        assert!(staged.is_ok(), "the subject registers: {staged:?}");
        tx.commit().await.expect("commit the subject");
        drop(lease);
        space
    }

    async fn open(&self, space: &str) -> Mind {
        ok(Mind::open_authenticated(&self.store, self.principal.clone(), space, &self.repos).await)
            .with_journal_publisher(crate::journal_dir(self.dir.path()))
    }
}

fn key<'a>(space: &'a str, run_id: &'a str) -> RunKey<'a> {
    RunKey {
        space_id: space,
        requester: OWNER,
        run_id,
    }
}

async fn journal_run(fixture: &Fixture, space: &str, run_id: &str, chunks: Vec<IngestChunk>) {
    let manifest = json!({ "methodology_version": METHODOLOGY_VERSION });
    let digest = ok(jcs_sha256_hex(&manifest));
    ok(ingest::start_exclusive(
        &fixture.store.connection(),
        space,
        OWNER,
        run_id,
        &manifest,
        &digest,
        chunks,
    )
    .await);
}

async fn finish_run(fixture: &Fixture, space: &str, run_id: &str) {
    ok(ingest::finish(
        &fixture.store.connection(),
        key(space, run_id),
        "completed",
        &json!({}),
    )
    .await);
}

#[allow(clippy::too_many_arguments)]
async fn journal(
    fixture: &Fixture,
    space: &str,
    run_id: &str,
    chunk_id: &str,
    proposal: &str,
    claim_index: u32,
    text: &str,
    history: &str,
    record_ids: Vec<String>,
) {
    let row = ProposalRow {
        proposal_id: proposal.to_owned(),
        chunk_id: chunk_id.to_owned(),
        claim_index,
        kind: "observation".to_owned(),
        text: text.to_owned(),
        anchor: json!({
            "document_id": source_identity(DOCUMENT).entry_id,
            "version": 1,
            "chunk_id": chunk_id,
            "byte_start": 0,
            "byte_end": 1,
            "digest": "0".repeat(64),
        }),
        extractor_digest: "0".repeat(64),
        reviewer_digest: Some("1".repeat(64)),
        action: Some("accept".to_owned()),
        reviewer_reason: Some("supported".to_owned()),
        outcome: history.to_owned(),
        detail: None,
        retryable: history != "committed",
        candidate_id: None,
        capture_receipt_id: None,
        review_receipt_id: None,
        record_ids,
        decision: None,
    };
    ok(ingest::record_proposal(&fixture.store.connection(), key(space, run_id), &row).await);
}

async fn import(handle: &Mind) {
    let identity = source_identity(DOCUMENT);
    ok(handle
        .import_documents(&DocumentImport {
            batch_id: "admission-documents".to_owned(),
            correction_round: 0,
            documents: vec![SourceDocument {
                entry_id: identity.entry_id,
                bytes: DOCUMENT.to_owned(),
            }],
        })
        .await);
}

async fn settle(
    mind: &Mind,
    space: &str,
    run_id: &str,
    leg: &DocumentLeg<'_>,
    claims: &[super::ReviewedFactClaim],
) -> String {
    let settled = ok(settle_claims(mind, key(space, run_id), SUBJECT, leg, claims).await);
    assert_eq!(settled.len(), 1, "the claim settles");
    settled[0].item_id.clone()
}

fn item_ids(items: &[AdmittedItem]) -> Vec<&str> {
    items.iter().map(AdmittedItem::item_id).collect()
}

fn digest() -> String {
    blake3::hash(DOCUMENT.as_bytes()).to_hex().to_string()
}

fn document_leg<'a>(
    digest: &'a str,
    entry: &'a str,
    chunk: &'a IngestChunk,
    access: &'a AccessRecord,
) -> DocumentLeg<'a> {
    leg(DOCUMENT, digest, entry, chunk, access)
}

#[tokio::test]
async fn settled_facts_are_recovered_after_reopen_and_unsettled_or_foreign_work_stays_out() {
    let fixture = Fixture::new().await;
    let space = fixture.create_mind("Admission").await;
    let handle = fixture.open(&space).await;
    import(&handle).await;
    let identity = source_identity(DOCUMENT).entry_id;
    let digest = digest();
    let access = access();
    let memory_chunk = chunk("chunk.admission.memory", 0);
    let knowledge_chunk = chunk("chunk.admission.knowledge", 1);
    journal_run(
        &fixture,
        &space,
        "run_admission",
        vec![memory_chunk.clone(), knowledge_chunk.clone()],
    )
    .await;
    let memory_leg = document_leg(&digest, &identity, &memory_chunk, &access);
    let knowledge_leg = document_leg(&digest, &identity, &knowledge_chunk, &access);
    let memory = settle(
        &handle,
        &space,
        "run_admission",
        &memory_leg,
        &reviewed(&memory_leg, "memory", "华山松结实良好。", FACT),
    )
    .await;
    let knowledge = settle(
        &handle,
        &space,
        "run_admission",
        &knowledge_leg,
        &reviewed(&knowledge_leg, "knowledge", SHIP, SHIP),
    )
    .await;
    journal(
        &fixture,
        &space,
        "run_admission",
        "chunk.admission.memory",
        "p.memory",
        0,
        "华山松结实良好。",
        "committed",
        vec![memory.clone()],
    )
    .await;
    journal(
        &fixture,
        &space,
        "run_admission",
        "chunk.admission.knowledge",
        "p.knowledge",
        0,
        SHIP,
        "committed",
        vec![knowledge.clone()],
    )
    .await;

    // A record settlement wrote but the journal does not name yet is not citable.
    let pending_chunk = chunk("chunk.admission.pending", 2);
    let pending_leg = document_leg(&digest, &identity, &pending_chunk, &access);
    let pending = settle(
        &handle,
        &space,
        "run_admission",
        &pending_leg,
        &reviewed(&pending_leg, "knowledge", SHIP, SHIP),
    )
    .await;
    journal(
        &fixture,
        &space,
        "run_admission",
        "chunk.admission.pending",
        "p.pending",
        0,
        SHIP,
        "pending",
        Vec::new(),
    )
    .await;

    // A committed journal entry whose pin no longer matches is excluded, never admitted.
    let tampered_chunk = chunk("chunk.admission.tampered", 3);
    let tampered_leg = document_leg(&digest, &identity, &tampered_chunk, &access);
    let tampered = settle(
        &handle,
        &space,
        "run_admission",
        &tampered_leg,
        &reviewed(&tampered_leg, "memory", "补给船在封冻前到站。", FACT),
    )
    .await;
    sqlx::query(
        "UPDATE memory_records SET provenance_json = json_set(provenance_json, \
         '$.anchors[0].extensions.mindcore.quote_span.facts[0].digest', ?) WHERE record_id = ?",
    )
    .bind("0".repeat(64))
    .bind(&tampered)
    .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
    .await
    .expect("the pin is tampered with");
    journal(
        &fixture,
        &space,
        "run_admission",
        "chunk.admission.tampered",
        "p.tampered",
        0,
        "补给船在封冻前到站。",
        "committed",
        vec![tampered.clone()],
    )
    .await;

    // A rejection never admits a record, even one the store retains.
    let rejected_chunk = chunk("chunk.admission.rejected", 4);
    let rejected_leg = document_leg(&digest, &identity, &rejected_chunk, &access);
    let rejected = settle(
        &handle,
        &space,
        "run_admission",
        &rejected_leg,
        &reviewed(&rejected_leg, "knowledge", SHIP, SHIP),
    )
    .await;
    journal(
        &fixture,
        &space,
        "run_admission",
        "chunk.admission.rejected",
        "p.rejected",
        0,
        SHIP,
        "rejected",
        vec![rejected.clone()],
    )
    .await;

    // A committed journal entry whose record is gone is excluded.
    journal(
        &fixture,
        &space,
        "run_admission",
        "chunk.admission.missing",
        "p.missing",
        0,
        "缺失的记录。",
        "committed",
        vec!["rec_missing".to_owned()],
    )
    .await;

    // A settled item of another Mind never enters this Mind's list.
    let foreign_space = fixture.create_mind("Foreign").await;
    let foreign = fixture.open(&foreign_space).await;
    let foreign_chunk = chunk("chunk.foreign", 0);
    journal_run(
        &fixture,
        &foreign_space,
        "run_foreign",
        vec![foreign_chunk.clone()],
    )
    .await;
    let foreign_leg = document_leg(&digest, &identity, &foreign_chunk, &access);
    let foreign_item = settle(
        &foreign,
        &foreign_space,
        "run_foreign",
        &foreign_leg,
        &reviewed(&foreign_leg, "knowledge", SHIP, SHIP),
    )
    .await;
    journal(
        &fixture,
        &foreign_space,
        "run_foreign",
        "chunk.foreign",
        "p.foreign",
        0,
        SHIP,
        "committed",
        vec![foreign_item.clone()],
    )
    .await;

    // The read survives a reopen and answers exactly the two settled items, in journal order.
    let reopened = fixture.open(&space).await;
    let items = ok(AdmittedItem::citable(&reopened).await);
    assert_eq!(
        item_ids(&items),
        [memory.as_str(), knowledge.as_str()],
        "only the committed, resolvable items of this Mind enter"
    );
    assert_eq!(items[0].family(), ItemFamily::Memory);
    assert_eq!(items[0].text(), "华山松结实良好。");
    assert_eq!(items[0].as_of(), DATE);
    assert_eq!(items[0].fact_texts(), [FACT.to_owned()]);
    assert_eq!(items[0].facts()[0].document_id, identity);
    assert_eq!(items[0].facts()[0].version, 1);
    assert_eq!(items[0].facts()[0].digest, digest);
    assert_eq!(items[1].family(), ItemFamily::Knowledge);
    assert_eq!(items[1].text(), SHIP);
    assert_eq!(items[1].fact_texts(), [SHIP.to_owned()]);

    // A requested settled fact resolves by the identity settlement wrote; anything else does not.
    let requested = ok(AdmittedItem::settled(&reopened, &knowledge).await).expect("the item reads");
    assert_eq!(requested.fact_texts(), [SHIP.to_owned()]);
    assert!(ok(AdmittedItem::settled(&reopened, &pending).await).is_none());
    assert!(ok(AdmittedItem::settled(&reopened, &tampered).await).is_none());
    assert!(ok(AdmittedItem::settled(&reopened, &rejected).await).is_none());
    assert!(ok(AdmittedItem::settled(&reopened, "rec_missing").await).is_none());
    assert!(matches!(
        AdmittedItem::settled(&reopened, " ").await,
        SpokeResult::Reject(_)
    ));

    // A live revocation refuses the read instead of answering an admitted list.
    sqlx::query("UPDATE memory_grants SET revoked_at = '2026-12-08T00:00:00Z' WHERE space_id = ?")
        .bind(&space)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the owner grant is revoked");
    assert!(matches!(
        AdmittedItem::citable(&reopened).await,
        SpokeResult::Reject(_)
    ));
}

#[tokio::test]
async fn the_cited_bound_is_shared_across_families_and_ties_resolve_deterministically() {
    let fixture = Fixture::new().await;
    let space = fixture.create_mind("Bounds").await;
    let handle = fixture.open(&space).await;
    import(&handle).await;
    let identity = source_identity(DOCUMENT).entry_id;
    let digest = digest();
    let access = access();

    // Two finished perspective runs; the newer-by-id one carries the memory item.
    let mut run_b = Vec::new();
    let mut run_a = Vec::new();
    let mut chunks = Vec::new();
    for ordinal in 0..34 {
        chunks.push(chunk(&format!("chunk.b.{ordinal}"), ordinal));
    }
    let memory_leg = document_leg(&digest, &identity, &chunks[0], &access);
    let memory_reviewed = reviewed(&memory_leg, "memory", "华山松结实良好。", FACT);
    let knowledge_leg = document_leg(&digest, &identity, &chunks[1], &access);
    let knowledge_reviewed = reviewed(&knowledge_leg, "knowledge", SHIP, SHIP);
    journal_run(&fixture, &space, "run_admission_b", chunks.clone()).await;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        let leg = document_leg(&digest, &identity, chunk, &access);
        let claims = if ordinal == 0 {
            memory_reviewed.clone()
        } else {
            knowledge_reviewed.clone()
        };
        let item = settle(&handle, &space, "run_admission_b", &leg, &claims).await;
        journal(
            &fixture,
            &space,
            "run_admission_b",
            &chunk.chunk_id,
            &format!("p.b.{ordinal}"),
            0,
            if ordinal == 0 {
                "华山松结实良好。"
            } else {
                SHIP
            },
            "committed",
            vec![item.clone()],
        )
        .await;
        run_b.push(item);
    }
    finish_run(&fixture, &space, "run_admission_b").await;

    let mut chunks = Vec::new();
    for ordinal in 0..33 {
        chunks.push(chunk(&format!("chunk.a.{ordinal}"), ordinal));
    }
    journal_run(&fixture, &space, "run_admission_a", chunks.clone()).await;
    for (ordinal, chunk) in chunks.iter().enumerate() {
        let leg = document_leg(&digest, &identity, chunk, &access);
        let item = settle(
            &handle,
            &space,
            "run_admission_a",
            &leg,
            &knowledge_reviewed,
        )
        .await;
        journal(
            &fixture,
            &space,
            "run_admission_a",
            &chunk.chunk_id,
            &format!("p.a.{ordinal}"),
            0,
            SHIP,
            "committed",
            vec![item.clone()],
        )
        .await;
        run_a.push(item);
    }
    finish_run(&fixture, &space, "run_admission_a").await;

    // Equal creation instants: the run id alone decides the order, deterministically.
    sqlx::query("UPDATE ingest_runs SET created_at = '2026-12-01T00:00:00Z' WHERE space_id = ?")
        .bind(&space)
        .execute(&mut *fixture.store.connection().acquire().await.expect("conn"))
        .await
        .expect("the runs share one instant");

    let items = ok(AdmittedItem::citable(&handle).await);
    assert_eq!(
        items.len(),
        MAX_CITED_ITEMS,
        "one bound covers both families"
    );
    assert_eq!(items[0].family(), ItemFamily::Memory);
    let mut expected: Vec<&str> = run_b.iter().map(String::as_str).collect();
    expected.extend(
        run_a[..MAX_CITED_ITEMS - run_b.len()]
            .iter()
            .map(String::as_str),
    );
    assert_eq!(item_ids(&items), expected);
    for older in &run_a[MAX_CITED_ITEMS - run_b.len()..] {
        assert!(
            !item_ids(&items).contains(&older.as_str()),
            "the oldest eligible items fall outside the bound"
        );
    }
}
