use super::*;
use crate::ingest::IngestChunk;
use crate::mind::Mind;
use crate::minds::{self, CreateMind};
use mindcore_base::boundary::CallerId;
use mindcore_sqlite::MindStore;
use tempfile::TempDir;

const DOCUMENT: &str =
    "# 观测记录 · 10 月 20 日\n\n观测：华山松结实良好。\n备忘：补给船 11 月 28 日到站。\n";
pub(super) const OWNER: &str = "caller_documents";
const SUBJECT: &str = "subj_documents";

pub(super) fn passage(document: &str, text: &str) -> AccessQuote {
    let start = document.find(text).expect("the passage is in the document");
    AccessQuote {
        text: text.to_owned(),
        byte_start: start as u64,
        byte_end: (start + text.len()) as u64,
    }
}

fn whole_chunk(document: &str) -> IngestChunk {
    IngestChunk {
        chunk_id: "chunk.documents".to_owned(),
        document_id: "spec.alpha".to_owned(),
        version: 1,
        ordinal: 0,
        start: 0,
        end: document.len() as u64,
        digest: blake3::hash(document.as_bytes()).to_hex().to_string(),
        state: "declared".to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

pub(super) fn access(document: &str) -> AccessRecord {
    AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![passage(document, "观测：华山松结实良好。")],
        date: Some(passage(document, "观测记录 · 10 月 20 日")),
    }
}

pub(super) fn fact(document: &str, text: &str) -> EvidenceRef {
    let quote = passage(document, text);
    EvidenceRef {
        document_id: "spec.alpha".to_owned(),
        version: 1,
        byte_start: quote.byte_start,
        byte_end: quote.byte_end,
        digest: blake3::hash(document.as_bytes()).to_hex().to_string(),
    }
}

fn document_leg<'a>(
    document: &'a str,
    digest: &'a str,
    chunk: &'a IngestChunk,
    access: &'a AccessRecord,
) -> DocumentLeg<'a> {
    DocumentLeg {
        document: pin(document, digest),
        chunk,
        access,
    }
}

fn pinned_leg<'a>(
    document: &'a str,
    digest: &'a str,
    document_id: &'a str,
    chunk: &'a IngestChunk,
    access: &'a AccessRecord,
) -> DocumentLeg<'a> {
    DocumentLeg {
        document: PinnedDocument {
            document_id,
            version: 1,
            digest,
            bytes: document,
        },
        chunk,
        access,
    }
}

fn pin<'a>(document: &'a str, digest: &'a str) -> PinnedDocument<'a> {
    PinnedDocument {
        document_id: "spec.alpha",
        version: 1,
        digest,
        bytes: document,
    }
}

pub(super) async fn mind() -> (TempDir, MindStore, Mind) {
    let dir = TempDir::new().expect("a temporary root");
    let store = MindStore::open(&dir.path().join("minds.db"))
        .await
        .expect("the store opens");
    let created = match minds::create(
        &store,
        &CreateMind {
            mind_id: None,
            display_name: Some("Documents".to_owned()),
            owner: CallerId::new(OWNER),
        },
    )
    .await
    {
        SpokeResult::Ok(created) => created,
        SpokeResult::Reject(reject) => panic!("the Mind is created: {reject:?}"),
    };
    let adapter = mindcore_spoke::MemoryAdapter::new(false);
    let caller: spoke_schemas::Principal = serde_json::from_value(json!({
        "principal_id": OWNER,
        "extensions": {},
    }))
    .expect("the test principal");
    let mut lease = store.connection().acquire().await.expect("conn");
    let mut tx = lease.transaction().await.expect("begin the subject write");
    let staged = adapter
        .ensure_subject(
            &mut tx,
            &caller,
            json!({ "space_id": created.id.as_str(), "subject_id": SUBJECT }),
        )
        .await;
    assert!(staged.is_ok(), "the subject registers: {staged:?}");
    tx.commit().await.expect("commit the subject");
    drop(lease);
    let mind = match Mind::open(&store, &CallerId::new(OWNER), &created.id).await {
        SpokeResult::Ok(mind) => mind,
        SpokeResult::Reject(reject) => panic!("the Mind opens: {reject:?}"),
    }
    .with_journal_publisher(crate::journal_dir(dir.path()));
    (dir, store, mind)
}

#[test]
fn admitted_evidence_is_cut_from_the_pins_and_an_unsettled_prior_is_refused() {
    let document = DOCUMENT;
    let digest = blake3::hash(document.as_bytes()).to_hex().to_string();
    let chunk = whole_chunk(document);
    let access = access(document);
    let leg = document_leg(document, &digest, &chunk, &access);
    let pins = [pin(document, &digest)];
    let facts = [fact(document, "备忘：补给船 11 月 28 日到站。")];

    let admitted = match AdmittedItem::admit(
        "ke_cited",
        ItemFamily::Knowledge,
        "补给船 11 月 28 日到站。",
        "11 月 28 日",
        &facts,
        &pins,
    ) {
        SpokeResult::Ok(admitted) => admitted,
        SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
    };
    assert_eq!(
        admitted.fact_texts(),
        ["备忘：补给船 11 月 28 日到站。".to_owned()]
    );
    assert_eq!(admitted.facts()[0].document_id, "spec.alpha");
    assert_eq!(admitted.facts()[0].version, 1);

    // A claim citing the admitted item keeps its references untouched.
    let reply = json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "补给船在封冻前到站。",
            "as_of": "10 月 20 日",
            "facts": ["观测：华山松结实良好。"],
            "prior": ["ke_cited"],
        }] });
    let claims = match validate_claim_output(&reply, &leg, std::slice::from_ref(&admitted)) {
        SpokeResult::Ok(claims) => claims,
        SpokeResult::Reject(reject) => panic!("the claim validates: {reject:?}"),
    };
    assert_eq!(claims[0].prior(), ["ke_cited"]);

    // An id this Mind has not settled (pending and foreign alike) is refused.
    let unsettled = json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条声称",
            "as_of": "10 月 20 日",
            "facts": ["观测：华山松结实良好。"],
            "prior": ["ke_pending"],
        }] });
    let reject = match validate_claim_output(&unsettled, &leg, &[]) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("an unsettled prior is refused"),
    };
    assert!(
        reject.message.contains("has not settled"),
        "{}",
        reject.message
    );

    // A fact that does not resolve in the pin refuses before any passage is rendered.
    let mut wrong = facts[0].clone();
    wrong.digest = "0".repeat(64);
    assert!(matches!(
        AdmittedItem::admit(
            "ke_bad",
            ItemFamily::Knowledge,
            "x",
            "11 月 28 日",
            &[wrong],
            &pins,
        ),
        SpokeResult::Reject(_)
    ));
    let mut outside = facts[0].clone();
    outside.byte_end = document.len() as u64 + 1;
    assert!(matches!(
        AdmittedItem::admit(
            "ke_outside",
            ItemFamily::Knowledge,
            "x",
            "11 月 28 日",
            &[outside],
            &pins,
        ),
        SpokeResult::Reject(_)
    ));
}

#[test]
fn the_payload_renders_the_date_quote_and_bounds_the_cited_items() {
    let document = DOCUMENT;
    let digest = blake3::hash(document.as_bytes()).to_hex().to_string();
    let chunk = whole_chunk(document);
    let access = access(document);
    let leg = document_leg(document, &digest, &chunk, &access);
    let pins = [pin(document, &digest)];
    let facts = [fact(document, "备忘：补给船 11 月 28 日到站。")];
    let cited: Vec<AdmittedItem> = (0..MAX_CITED_ITEMS + 1)
        .map(|index| {
            match AdmittedItem::admit(
                &format!("ke_{index}"),
                ItemFamily::Memory,
                "补给船 11 月 28 日到站。",
                "11 月 28 日",
                &facts,
                &pins,
            ) {
                SpokeResult::Ok(admitted) => admitted,
                SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
            }
        })
        .collect();
    let perspective = Perspective {
        name: "白湖科考站".to_owned(),
        tags: Vec::new(),
        description: None,
        aliases: Vec::new(),
    };
    let payload: Value =
        serde_json::from_str(&documents_payload(&perspective, None, None, &leg, &cited))
            .expect("the payload is JSON");
    assert_eq!(payload["document"]["date_quote"], "观测记录 · 10 月 20 日");
    assert_eq!(
        payload["cited_items"]
            .as_array()
            .expect("cited items")
            .len(),
        MAX_CITED_ITEMS
    );
    assert_eq!(
        payload["cited_items"][0]["facts"],
        json!(["备忘：补给船 11 月 28 日到站。"])
    );

    // A receipt without a date renders null, and a fact passage over 240 bytes clips on a
    // character boundary.
    let without_date = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: access.anchors.clone(),
        date: None,
    };
    let leg = document_leg(document, &digest, &chunk, &without_date);
    let payload: Value =
        serde_json::from_str(&documents_payload(&perspective, None, None, &leg, &[]))
            .expect("the payload is JSON");
    assert!(payload["document"]["date_quote"].is_null());

    let long = format!("# 记录 · 10 月 20 日\n\n{}", "长".repeat(100));
    let long_digest = blake3::hash(long.as_bytes()).to_hex().to_string();
    let long_chunk = whole_chunk(&long);
    let long_access = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![passage(&long, "长")],
        date: Some(passage(&long, "记录 · 10 月 20 日")),
    };
    let long_pins = [pin(&long, &long_digest)];
    let long_facts = [fact(&long, &"长".repeat(100))];
    let admitted = match AdmittedItem::admit(
        "ke_long",
        ItemFamily::Memory,
        "一条长记录",
        "10 月 20 日",
        &long_facts,
        &long_pins,
    ) {
        SpokeResult::Ok(admitted) => admitted,
        SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
    };
    let leg = document_leg(&long, &long_digest, &long_chunk, &long_access);
    let payload: Value = serde_json::from_str(&documents_payload(
        &perspective,
        None,
        None,
        &leg,
        std::slice::from_ref(&admitted),
    ))
    .expect("the payload is JSON");
    let text = payload["cited_items"][0]["facts"][0]
        .as_str()
        .expect("a fact text");
    assert_eq!(
        text.len(),
        MAX_FACT_TEXT_BYTES,
        "the fact text is clipped to its byte bound"
    );
    assert_eq!(text, "长".repeat(MAX_FACT_TEXT_BYTES / 3));
    assert!("长".repeat(100).starts_with(text));
}

/// The tracked viewer baseline and its annotation.
pub(super) fn fixture() -> (std::path::PathBuf, Value) {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/viewer-baseline");
    let raw = std::fs::read_to_string(root.join("annotation.json"))
        .expect("the annotated baseline is tracked");
    (
        root,
        serde_json::from_str(&raw).expect("the annotation is JSON"),
    )
}

pub(super) fn document_bytes(
    root: &std::path::Path,
    annotation: &Value,
    document_id: &str,
) -> String {
    let entry = annotation["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|document| document["id"] == document_id)
        .unwrap_or_else(|| panic!("document {document_id} is annotated"));
    std::fs::read_to_string(root.join(entry["file"].as_str().expect("a file")))
        .expect("the pinned document")
}

pub(super) fn span_of(annotation: &Value, document_id: &str, span_id: &str) -> (u64, u64, String) {
    let entry = annotation["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|document| document["id"] == document_id)
        .expect("the annotated document");
    let span = entry["spans"]
        .as_array()
        .expect("spans")
        .iter()
        .find(|span| span["id"] == span_id)
        .unwrap_or_else(|| panic!("span {span_id} is annotated"));
    (
        span["start"].as_u64().expect("a start"),
        span["end"].as_u64().expect("an end"),
        span["text"].as_str().expect("a text").to_owned(),
    )
}

fn span_any(annotation: &Value, span_id: &str) -> (String, u64, u64, String) {
    for document in annotation["documents"].as_array().expect("documents") {
        let document_id = document["id"].as_str().expect("an id");
        if let Some(span) = document["spans"]
            .as_array()
            .expect("spans")
            .iter()
            .find(|span| span["id"] == span_id)
        {
            return (
                document_id.to_owned(),
                span["start"].as_u64().expect("a start"),
                span["end"].as_u64().expect("an end"),
                span["text"].as_str().expect("a text").to_owned(),
            );
        }
    }
    panic!("span {span_id} is annotated");
}

pub(super) fn item<'a>(annotation: &'a Value, item_id: &str) -> &'a Value {
    annotation["items"]
        .as_array()
        .expect("items")
        .iter()
        .find(|item| item["id"] == item_id)
        .unwrap_or_else(|| panic!("item {item_id} is annotated"))
}

fn strings(value: &Value) -> Vec<String> {
    value
        .as_array()
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn source_id(document_id: &str) -> String {
    format!("spec.{}", document_id.to_ascii_lowercase())
}

pub(super) fn perspective_of(annotation: &Value, view_id: &str) -> Perspective {
    let view = annotation["views"]
        .as_array()
        .expect("views")
        .iter()
        .find(|view| view["id"] == view_id)
        .unwrap_or_else(|| panic!("view {view_id} is annotated"));
    Perspective {
        name: view["name"].as_str().expect("a name").to_owned(),
        tags: strings(&view["tags"]),
        description: view["description"].as_str().map(str::to_owned),
        aliases: strings(&view["aliases"]),
    }
}

pub(super) fn fixture_access(
    annotation: &Value,
    document: &str,
    document_id: &str,
    view: &str,
) -> AccessRecord {
    let decision = &annotation["documents"]
        .as_array()
        .expect("documents")
        .iter()
        .find(|entry| entry["id"] == document_id)
        .expect("the annotated document")["access"][view];
    let anchors: Vec<String> = decision["quotes"]
        .as_array()
        .expect("quotes")
        .iter()
        .map(|quote| span_of(annotation, document_id, quote.as_str().expect("a span id")).2)
        .collect();
    let date = decision["date"]
        .as_str()
        .map(|span| span_of(annotation, document_id, span).2);
    let reply = json!({
        "access": decision["decision"],
        "anchors": anchors,
        "date_quote": date,
    });
    match validate_access_output(&reply, document) {
        SpokeResult::Ok(record) => record,
        SpokeResult::Reject(reject) => panic!("the annotated access validates: {reject:?}"),
    }
}

fn line_chunk(document: &str, document_id: &str, span_id: &str, annotation: &Value) -> IngestChunk {
    let (start, end, _) = span_of(annotation, document_id, span_id);
    let (start, end) = (start as usize, end as usize);
    let line_start = document[..start]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let line_end = document[end..]
        .find('\n')
        .map_or(document.len(), |newline| end + newline + 1);
    let line = &document[line_start..line_end];
    IngestChunk {
        chunk_id: format!("chunk.{document_id}.{line_start}"),
        document_id: source_id(document_id),
        version: 1,
        ordinal: 0,
        start: line_start as u64,
        end: line_end as u64,
        digest: blake3::hash(line.as_bytes()).to_hex().to_string(),
        state: "declared".to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

/// One annotated item as admitted evidence, its passages cut from the pinned documents.
pub(super) fn admitted(annotation: &Value, root: &std::path::Path, item_id: &str) -> AdmittedItem {
    let item = item(annotation, item_id);
    let mut documents: Vec<(String, String, String)> = Vec::new();
    let mut facts = Vec::new();
    for span in item["facts"].as_array().expect("facts") {
        let (document_id, start, end, _) = span_any(annotation, span.as_str().expect("a span id"));
        let entry = source_id(&document_id);
        if !documents.iter().any(|(id, _, _)| *id == entry) {
            let bytes = document_bytes(root, annotation, &document_id);
            let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
            documents.push((entry.clone(), bytes, digest));
        }
        let (_, _, digest) = documents
            .iter()
            .find(|(id, _, _)| *id == entry)
            .expect("the document pin");
        facts.push(EvidenceRef {
            document_id: entry,
            version: 1,
            byte_start: start,
            byte_end: end,
            digest: digest.clone(),
        });
    }
    let pins: Vec<PinnedDocument<'_>> = documents
        .iter()
        .map(|(id, bytes, digest)| PinnedDocument {
            document_id: id,
            version: 1,
            digest,
            bytes,
        })
        .collect();
    let family = match item["family"].as_str().expect("a family") {
        "memory" => ItemFamily::Memory,
        "knowledge" => ItemFamily::Knowledge,
        other => panic!("unknown family {other}"),
    };
    match AdmittedItem::admit(
        item_id,
        family,
        item["text"].as_str().expect("an item text"),
        item["date"].as_str().expect("an item date"),
        &facts,
        &pins,
    ) {
        SpokeResult::Ok(admitted) => admitted,
        SpokeResult::Reject(reject) => panic!("the annotated item is admitted: {reject:?}"),
    }
}

fn claim_of(annotation: &Value, item_id: &str, facts: &[&str], prior: &[&str]) -> Value {
    let item = item(annotation, item_id);
    json!({
        "family": item["family"],
        "kind": match item["family"].as_str().expect("a family") {
            "memory" => "observation",
            other => other,
        },
        "text": item["text"],
        "as_of": item["date"],
        "facts": facts
            .iter()
            .map(|span| span_any(annotation, span).3)
            .collect::<Vec<_>>(),
        "prior": prior,
    })
}

pub(super) fn reviewed(claims: &[ValidatedFactClaim], actions: &[&str]) -> Vec<ReviewedFactClaim> {
    let decisions: Vec<Value> = actions
        .iter()
        .enumerate()
        .map(|(index, action)| {
            json!({
                "index": index,
                "action": action,
                "reason": "the reviewer's reason",
            })
        })
        .collect();
    match validate_claim_review(&json!({ "decisions": decisions }), claims) {
        SpokeResult::Ok(reviewed) => reviewed,
        SpokeResult::Reject(reject) => panic!("the review validates: {reject:?}"),
    }
}

#[tokio::test]
async fn annotated_settlement_keeps_rejections_unwritten_and_provenance_exact() {
    let (_dir, store, mind) = mind().await;
    let (root, annotation) = fixture();
    let view = "B";
    let perspective = perspective_of(&annotation, view);
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_annotated",
    };

    // D3's memory claim xt-m3 on the fact's own line, plus an admitted xt-k3.
    let d3 = document_bytes(&root, &annotation, "D3");
    let d3_digest = blake3::hash(d3.as_bytes()).to_hex().to_string();
    let d3_access = fixture_access(&annotation, &d3, "D3", view);
    let d3_chunk = line_chunk(&d3, "D3", "D3.4", &annotation);
    let d3_gate = source_id("D3");
    let d3_leg = pinned_leg(&d3, &d3_digest, &d3_gate, &d3_chunk, &d3_access);
    let cited = admitted(&annotation, &root, "xt-k3");
    let d3_date = span_of(&annotation, "D3", "D3.t").2;
    let extractor: Value = serde_json::from_str(&documents_payload(
        &perspective,
        None,
        None,
        &d3_leg,
        std::slice::from_ref(&cited),
    ))
    .expect("the payload is JSON");
    assert_eq!(extractor["document"]["date_quote"], d3_date);
    assert_eq!(extractor["cited_items"][0]["id"], "xt-k3");
    assert_eq!(
        extractor["cited_items"][0]["facts"],
        json!([
            span_of(&annotation, "D3", "D3.5").2,
            span_of(&annotation, "D3", "D3.6").2
        ])
    );
    let d3_claims = match validate_claim_output(
        &json!({ "claims": [claim_of(&annotation, "xt-m3", &["D3.4"], &[])] }),
        &d3_leg,
        std::slice::from_ref(&cited),
    ) {
        SpokeResult::Ok(claims) => claims,
        SpokeResult::Reject(reject) => panic!("the annotated claim validates: {reject:?}"),
    };
    let reviewer: Value = serde_json::from_str(&documents_review_payload(
        &perspective,
        None,
        None,
        &d3_leg,
        std::slice::from_ref(&cited),
        &d3_claims,
    ))
    .expect("the payload is JSON");
    assert_eq!(reviewer["document"]["date_quote"], d3_date);
    assert_eq!(reviewer["cited_items"][0]["id"], "xt-k3");
    let memory = match settle_claims(
        &mind,
        key,
        SUBJECT,
        &d3_leg,
        &reviewed(&d3_claims, &["accept"]),
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the memory claim settles: {reject:?}"),
    };
    assert_eq!(memory.len(), 1);
    assert_eq!(memory[0].record_ids.len(), 1);

    // The memory provenance names the pinned document, version, digest, span and empty prior.
    let provenance: String =
        sqlx::query_scalar("SELECT provenance_json FROM memory_records WHERE record_id = ?")
            .bind(&memory[0].item_id)
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the memory record's provenance");
    let provenance: Value = serde_json::from_str(&provenance).expect("the provenance is JSON");
    let span = &provenance["anchors"][0]["extensions"]["mindcore"]["quote_span"];
    let (fact_start, fact_end, _) = span_of(&annotation, "D3", "D3.4");
    assert_eq!(span["facts"][0]["documentId"], source_id("D3"));
    assert_eq!(span["facts"][0]["version"], 1);
    assert_eq!(span["facts"][0]["digest"], d3_digest);
    assert_eq!(
        (
            span["facts"][0]["byteStart"].as_u64().expect("a start"),
            span["facts"][0]["byteEnd"].as_u64().expect("an end"),
        ),
        (fact_start, fact_end)
    );
    assert_eq!(span["as_of"], "10 月 22 日");
    assert_eq!(span["prior"], json!([]));

    // D2's knowledge claim xt-k1 accepted, and the same claim rejected writes nothing.
    let d2 = document_bytes(&root, &annotation, "D2");
    let d2_digest = blake3::hash(d2.as_bytes()).to_hex().to_string();
    let d2_access = fixture_access(&annotation, &d2, "D2", view);
    let d2_chunk = line_chunk(&d2, "D2", "D2.3", &annotation);
    let d2_gate = source_id("D2");
    let d2_leg = pinned_leg(&d2, &d2_digest, &d2_gate, &d2_chunk, &d2_access);
    let d2_claims = match validate_claim_output(
        &json!({ "claims": [claim_of(&annotation, "xt-k1", &["D2.3"], &[])] }),
        &d2_leg,
        &[],
    ) {
        SpokeResult::Ok(claims) => claims,
        SpokeResult::Reject(reject) => panic!("the annotated claim validates: {reject:?}"),
    };
    let knowledge = match settle_claims(
        &mind,
        key,
        SUBJECT,
        &d2_leg,
        &reviewed(&d2_claims, &["accept"]),
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the knowledge claim settles: {reject:?}"),
    };
    assert_eq!(knowledge.len(), 1);
    assert_eq!(knowledge[0].record_ids.len(), 1);

    // Zero records for a rejected claim under a fresh run identity: a write would be a new
    // entry, so the unchanged count proves the rejection branch wrote nothing.
    let reject_key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_annotated_reject",
    };
    let entries_before: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id LIKE 'ing_%'")
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the entry count");
    let rejected = match settle_claims(
        &mind,
        reject_key,
        SUBJECT,
        &d2_leg,
        &reviewed(&d2_claims, &["reject"]),
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => {
            panic!("the rejected claim is not a failure: {reject:?}")
        }
    };
    assert!(rejected.is_empty());
    let entries_after: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id LIKE 'ing_%'")
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the entry count");
    assert_eq!(entries_after, entries_before);

    // An idempotent replay of the same rejection creates nothing either.
    let replayed_reject = match settle_claims(
        &mind,
        reject_key,
        SUBJECT,
        &d2_leg,
        &reviewed(&d2_claims, &["reject"]),
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => {
            panic!("the replayed rejection is no failure: {reject:?}")
        }
    };
    assert!(replayed_reject.is_empty());
    let entries_after_replayed_reject: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id LIKE 'ing_%'")
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the entry count");
    assert_eq!(entries_after_replayed_reject, entries_before);
    let text = item(&annotation, "xt-k1")["text"].as_str().expect("a text");
    let matching: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE payload LIKE ?")
            .bind(format!("%{text}%"))
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the matching rows");
    assert_eq!(matching, 1, "only the accepted entry carries the text");

    // The knowledge anchor keeps its document, version, span and digest.
    let entry = match mind.knowledge_get(&knowledge[0].item_id, None).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("the entry reads: {reject:?}"),
    };
    assert_eq!(entry.body.summary.as_deref(), Some(text));
    let anchor = serde_json::to_value(entry.source_anchor.expect("the entry's anchor"))
        .expect("the anchor is JSON");
    let (k_start, k_end, _) = span_of(&annotation, "D2", "D2.3");
    assert_eq!(anchor["source_id"], source_id("D2"));
    assert_eq!(anchor["span"]["start"].as_f64(), Some(k_start as f64));
    assert_eq!(anchor["span"]["end"].as_f64(), Some(k_end as f64));
    let fact = &anchor["extensions"]["mindcore"]["quote_span"]["facts"][0];
    assert_eq!(fact["documentId"], source_id("D2"));
    assert_eq!(fact["version"], 1);
    assert_eq!(fact["digest"], d2_digest);
    assert_eq!(
        (
            fact["byteStart"].as_u64().expect("a start"),
            fact["byteEnd"].as_u64().expect("an end"),
        ),
        (k_start, k_end)
    );

    // A replay writes nothing new and keeps the same record ids.
    let replay = match settle_claims(
        &mind,
        key,
        SUBJECT,
        &d3_leg,
        &reviewed(&d3_claims, &["accept"]),
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the replay settles: {reject:?}"),
    };
    assert_eq!(replay[0].record_ids, memory[0].record_ids);
    let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM memory_records")
        .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
        .await
        .expect("the record count");
    assert_eq!(records, 1);

    // A knowledge replay keeps the entry and its revision, and writes no second row.
    let knowledge_replay = match settle_claims(
        &mind,
        key,
        SUBJECT,
        &d2_leg,
        &reviewed(&d2_claims, &["accept"]),
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the knowledge replay settles: {reject:?}"),
    };
    assert_eq!(knowledge_replay[0].record_ids, knowledge[0].record_ids);
    let entry = match mind.knowledge_get(&knowledge[0].item_id, None).await {
        SpokeResult::Ok(entry) => entry,
        SpokeResult::Reject(reject) => panic!("the entry reads: {reject:?}"),
    };
    assert_eq!(entry.revision, Some(1));
    let entries_after_replay: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_entries WHERE entry_id LIKE 'ing_%'")
            .fetch_one(&mut *store.connection().acquire().await.expect("conn"))
            .await
            .expect("the entry count");
    assert_eq!(entries_after_replay, entries_before);
}
