//! The `mindcore-perspective-v2` access leg over the pinned viewer baseline: the fixed prompt's
//! payload and window, the one closed schema, and the receipt and date anchors resolved in the
//! annotated bytes.
//!
//! The journal is the real one: a run is started through `mindcore_sqlite::ingest`, a decision is
//! checkpointed on its first chunk, a refused reply writes nothing and leaves the document
//! undecided, and a resumed pass reads and revalidates the stored answer instead of asking again.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mindcore_runtime::ingest::methodology::ReviewAction;
use mindcore_runtime::ingest::perspective::{
    access_payload, access_schema, access_window, claim_review_schema, claim_schema,
    documents_payload, documents_review_payload, is_supported, journaled_access, record_access,
    validate_access_output, validate_claim_output, validate_claim_review, AccessDecision,
    AccessQuote, AccessRecord, DocumentLeg, Perspective, PinnedDocument, ACCESS_PROMPT,
    ACCESS_WINDOW_BYTES, CLAIM_REVIEW_PROMPT, DOCUMENTS_PROMPT, MAX_CLAIMS_PER_CHUNK,
    MAX_DATE_QUOTE_BYTES, MAX_FACTS_PER_CLAIM, MAX_PRIOR_CITATIONS, MAX_RECEIPT_ANCHORS,
    METHODOLOGY_VERSION,
};
use mindcore_runtime::minds::ProfileInput;
use mindcore_runtime::Principal;
use mindcore_sqlite::ingest::{
    self, access_checkpoints, IngestChunk, RunKey, StartOutcome, PERSPECTIVE_METHODOLOGY_VERSION,
    STATE_DECLARED,
};
use mindcore_sqlite::{ConnectionHandle, MindStore, TenantAuthorities, TenantDb};
use serde_json::{json, Value};
use spoke_operations::{jcs_sha256_hex, SpokeReject, SpokeRejectCode, SpokeResult};
use tempfile::TempDir;

const FIXTURE: &str = "fixtures/viewer-baseline";
const TENANT: &str = "acme";
const SPACE: &str = "space_viewer";
const REQUESTER: &str = "caller_owner";
const RUN: &str = "run_viewer";

fn ok<T>(result: SpokeResult<T>) -> T {
    match result {
        SpokeResult::Ok(value) => value,
        SpokeResult::Reject(reject) => panic!("expected success, got {reject:?}"),
    }
}

fn refused<T>(result: SpokeResult<T>) -> SpokeReject {
    match result {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("expected a refusal"),
    }
}

fn assert_invalid<T>(result: SpokeResult<T>, contains: &str) {
    let reject = refused(result);
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
    assert!(
        reject.message.contains(contains),
        "{} does not mention {contains}",
        reject.message
    );
}

fn source_id(document_id: &str) -> String {
    format!("spec.{}", document_id.to_ascii_lowercase())
}

fn digest_of(document: &str) -> String {
    blake3::hash(document.as_bytes()).to_hex().to_string()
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

/// The annotated baseline, indexed by document and view, with its exact pinned bytes.
struct Corpus {
    root: PathBuf,
    annotation: Value,
}

impl Corpus {
    fn load() -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .join(FIXTURE);
        let raw = std::fs::read_to_string(root.join("annotation.json"))
            .expect("the annotated baseline is tracked");
        Self {
            root,
            annotation: serde_json::from_str(&raw).expect("the annotation is JSON"),
        }
    }

    fn entry(&self, document_id: &str) -> &Value {
        self.annotation["documents"]
            .as_array()
            .expect("documents")
            .iter()
            .find(|document| document["id"] == document_id)
            .unwrap_or_else(|| panic!("document {document_id} is annotated"))
    }

    fn bytes(&self, document_id: &str) -> String {
        let file = self.entry(document_id)["file"]
            .as_str()
            .expect("a pinned document file");
        std::fs::read_to_string(self.root.join(file)).expect("the pinned document")
    }

    fn span(&self, document_id: &str, span_id: &str) -> (usize, usize, String) {
        let span = self.entry(document_id)["spans"]
            .as_array()
            .expect("spans")
            .iter()
            .find(|span| span["id"] == span_id)
            .unwrap_or_else(|| panic!("span {span_id} is annotated"));
        (
            usize::try_from(span["start"].as_u64().expect("a span start")).expect("a bounded span"),
            usize::try_from(span["end"].as_u64().expect("a span end")).expect("a bounded span"),
            span["text"].as_str().expect("a span text").to_owned(),
        )
    }

    /// One annotated item, by the id the corpus gives it.
    fn item(&self, item_id: &str) -> &Value {
        self.annotation["items"]
            .as_array()
            .expect("items")
            .iter()
            .find(|item| item["id"] == item_id)
            .unwrap_or_else(|| panic!("item {item_id} is annotated"))
    }

    /// One annotated span by id, with the document that carries it.
    fn span_any(&self, span_id: &str) -> (String, usize, usize, String) {
        for document in self.annotation["documents"].as_array().expect("documents") {
            let document_id = document["id"].as_str().expect("a document id");
            let found = document["spans"]
                .as_array()
                .expect("spans")
                .iter()
                .find(|span| span["id"] == span_id);
            if let Some(span) = found {
                return (
                    document_id.to_owned(),
                    usize::try_from(span["start"].as_u64().expect("a span start"))
                        .expect("a bounded span"),
                    usize::try_from(span["end"].as_u64().expect("a span end"))
                        .expect("a bounded span"),
                    span["text"].as_str().expect("a span text").to_owned(),
                );
            }
        }
        panic!("span {span_id} is annotated");
    }

    /// One extractor claim for an annotated item, quoting the given annotated spans as its facts.
    fn claim(&self, item_id: &str, facts: &[&str], prior: &[&str]) -> Value {
        let item = self.item(item_id);
        json!({
            "family": item["family"],
            "kind": match item["family"].as_str().expect("a family") {
                "memory" => "observation",
                _ => "condition",
            },
            "text": item["text"],
            "as_of": item["date"],
            "facts": facts
                .iter()
                .map(|span| self.span_any(span).3)
                .collect::<Vec<_>>(),
            "prior": prior,
        })
    }

    /// One whole-document chunk, the material the documents leg reads.
    fn chunk(&self, document_id: &str) -> IngestChunk {
        let bytes = self.bytes(document_id);
        IngestChunk {
            chunk_id: format!("chunk.{document_id}"),
            document_id: source_id(document_id),
            version: 1,
            ordinal: 0,
            start: 0,
            end: u64::try_from(bytes.len()).expect("a bounded document"),
            digest: digest_of(&bytes),
            state: STATE_DECLARED.to_owned(),
            extractor_digest: None,
            reviewer_digest: None,
            reason: None,
        }
    }

    /// The ordinary line chunk that carries one fact, separate from the document's title line.
    ///
    /// The run's chunker ends a chunk at a newline, so the fact's own line is the material the
    /// documents leg really reads; the document's title date is not part of it.
    fn line_chunk(&self, document_id: &str, span_id: &str) -> IngestChunk {
        let bytes = self.bytes(document_id);
        let (start, end, _) = self.span(document_id, span_id);
        let line_start = bytes[..start].rfind('\n').map_or(0, |newline| newline + 1);
        let line_end = bytes[end..]
            .find('\n')
            .map_or(bytes.len(), |newline| end + newline + 1);
        let line = &bytes[line_start..line_end];
        IngestChunk {
            chunk_id: format!("chunk.{document_id}.{line_start}"),
            document_id: source_id(document_id),
            version: 1,
            ordinal: 0,
            start: line_start as u64,
            end: line_end as u64,
            digest: digest_of(line),
            state: STATE_DECLARED.to_owned(),
            extractor_digest: None,
            reviewer_digest: None,
            reason: None,
        }
    }

    /// One scripted case of the annotated baseline, by its case id.
    fn case(&self, case_id: &str) -> &Value {
        self.annotation["cases"]
            .as_array()
            .expect("cases")
            .iter()
            .find(|case| case["id"] == case_id)
            .unwrap_or_else(|| panic!("case {case_id} is annotated"))
    }

    /// The annotated access record of one document under one view.
    fn access(&self, document_id: &str, view_id: &str) -> AccessRecord {
        ok(validate_access_output(
            &self.decision(document_id, view_id),
            &self.bytes(document_id),
        ))
    }

    fn perspective(&self, view_id: &str) -> Perspective {
        let view = self.annotation["views"]
            .as_array()
            .expect("views")
            .iter()
            .find(|view| view["id"] == view_id)
            .unwrap_or_else(|| panic!("view {view_id} is annotated"));
        Perspective {
            name: view["name"].as_str().expect("a view name").to_owned(),
            tags: strings(&view["tags"]),
            description: view["description"].as_str().map(str::to_owned),
            aliases: strings(&view["aliases"]),
        }
    }

    /// The annotated access reply for one document and view, with its quotes in full.
    fn decision(&self, document_id: &str, view_id: &str) -> Value {
        let decision = &self.entry(document_id)["access"][view_id];
        let anchors: Vec<String> = decision["quotes"]
            .as_array()
            .expect("quotes")
            .iter()
            .map(|quote| {
                let span = quote.as_str().expect("a quote span id");
                self.span(document_id, span).2
            })
            .collect();
        let date = decision["date"]
            .as_str()
            .map(|span| self.span(document_id, span).2);
        json!({
            "access": decision["decision"],
            "anchors": anchors,
            "date_quote": date,
        })
    }
}

/// One real authority database with a journaled run over the corpus documents.
struct Journal {
    _dir: TempDir,
    root: PathBuf,
    _authorities: Arc<TenantAuthorities>,
    authority: Arc<TenantDb>,
}

impl Journal {
    fn connection(&self) -> &ConnectionHandle {
        &self.authority.connection
    }

    fn key(&self) -> RunKey<'static> {
        RunKey {
            space_id: SPACE,
            requester: REQUESTER,
            run_id: RUN,
        }
    }

    /// Reopen the authority database from its root, as a resumed run does after the app returns.
    async fn reopen(&mut self) {
        let authorities = Arc::new(ok(TenantAuthorities::open(self.root.clone()).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        self._authorities = authorities;
        self.authority = authority;
    }
}

/// Replace one journaled access digest, proving a corrupt checkpoint is refused, never re-asked.
async fn tamper_digest(journal: &Journal, document_id: &str) {
    sqlx::query("UPDATE ingest_chunks SET access_digest = ? WHERE document_id = ?")
        .bind("0".repeat(64))
        .bind(document_id)
        .execute(
            &mut *journal
                .connection()
                .acquire()
                .await
                .expect("the journal connection"),
        )
        .await
        .expect("the damaged digest");
}

/// The documents leg over one pinned document and its journaled access record.
fn document_leg<'a>(
    bytes: &'a str,
    chunk: &'a IngestChunk,
    access: &'a AccessRecord,
    document_id: &'a str,
    digest: &'a str,
) -> DocumentLeg<'a> {
    DocumentLeg {
        document: PinnedDocument {
            document_id,
            version: 1,
            digest,
            bytes,
        },
        chunk,
        access,
    }
}

async fn journal(corpus: &Corpus, documents: &[&str]) -> Journal {
    let dir = TempDir::new().expect("a temporary root");
    let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
    let authority = ok(authorities.for_tenant(TENANT).await);
    let sources: Vec<Value> = documents
        .iter()
        .map(|document| json!({ "document_id": source_id(document), "version": 1 }))
        .collect();
    // The journal's exclusivity guard reads the methodology from this manifest, so the run is
    // journaled under the storage authority's own constant, never a second copy of the string.
    let manifest = json!({
        "methodology_version": PERSPECTIVE_METHODOLOGY_VERSION,
        "sources": sources,
    });
    let manifest_digest = ok(jcs_sha256_hex(&manifest));
    let chunks: Vec<IngestChunk> = documents
        .iter()
        .enumerate()
        .map(|(ordinal, document)| {
            let bytes = corpus.bytes(document);
            IngestChunk {
                chunk_id: format!("chunk.{document}"),
                document_id: source_id(document),
                version: 1,
                ordinal: u32::try_from(ordinal).expect("a bounded run"),
                start: 0,
                end: u64::try_from(bytes.len()).expect("a bounded document"),
                digest: digest_of(&bytes),
                state: STATE_DECLARED.to_owned(),
                extractor_digest: None,
                reviewer_digest: None,
                reason: None,
            }
        })
        .collect();
    let outcome = ok(ingest::start_exclusive(
        &authority.connection,
        SPACE,
        REQUESTER,
        RUN,
        &manifest,
        &manifest_digest,
        chunks,
    )
    .await);
    assert!(
        matches!(outcome, StartOutcome::Created(_)),
        "a new test run"
    );
    Journal {
        root: dir.path().join("root"),
        _dir: dir,
        _authorities: authorities,
        authority,
    }
}

#[test]
fn the_access_call_sends_one_closed_payload_through_the_bounded_window() {
    let corpus = Corpus::load();
    assert!(is_supported(METHODOLOGY_VERSION));
    assert!(!is_supported("mindcore-source-memory-v1"));

    let document = corpus.bytes("D3");
    let window = access_window(&document);
    assert_eq!(window.head, document);
    assert!(window.tail.is_empty());

    // The payload's perspective is the saved definition, not a second field list.
    let profile = ProfileInput {
        name: "许棠".to_owned(),
        tags: vec!["后勤与设备".to_owned()],
        description: Some("负责燃料、补给与站内设备。".to_owned()),
        aliases: vec!["许师傅".to_owned()],
    };
    let perspective = Perspective::from(&profile);
    assert_eq!(perspective, corpus.perspective("B"));
    let payload: Value = serde_json::from_str(&access_payload(&perspective, None, &window))
        .expect("the payload is one JSON object");
    let members: BTreeSet<&str> = payload
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "methodology",
            "leg",
            "perspective",
            "source_note",
            "document_head",
            "document_tail",
        ])
    );
    assert_eq!(payload["methodology"], METHODOLOGY_VERSION);
    assert_eq!(payload["leg"], "access");
    assert_eq!(payload["perspective"]["name"], "许棠");
    assert_eq!(payload["perspective"]["aliases"], json!(["许师傅"]));
    assert!(payload["source_note"].is_null());
    assert_eq!(payload["document_head"], document);

    // The host validates the reply against this schema, so it must stay closed and complete.
    let schema = access_schema();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["access"]["enum"],
        json!(["experienced", "learned", "receipt", "own_record", "none"])
    );
    assert_eq!(
        schema["required"],
        json!(["access", "anchors", "date_quote"])
    );
    assert_eq!(
        schema["properties"]["anchors"]["maxItems"],
        json!(MAX_RECEIPT_ANCHORS)
    );
    assert_eq!(schema["properties"]["date_quote"]["maxLength"], json!(240));
    // The prompt mirrors the same bounds and the one unique receipt date rule.
    assert!(
        ACCESS_PROMPT.contains("one to 8 quotations"),
        "{ACCESS_PROMPT}"
    );
    assert!(
        ACCESS_PROMPT.contains("at most 240 bytes"),
        "{ACCESS_PROMPT}"
    );
    assert!(
        ACCESS_PROMPT.contains("occurs exactly once in the whole document"),
        "{ACCESS_PROMPT}"
    );
}

#[test]
fn the_access_window_reaches_short_documents_whole_and_keeps_long_ones_non_empty() {
    let short = "# 标题\n\n观测记录。\n";
    let window = access_window(short);
    assert_eq!(window.head, short);
    assert!(window.tail.is_empty());

    // The combined budget is inclusive: exactly 8,192 bytes of multi-byte text arrive whole.
    let exact = format!("{}ab", "白".repeat(2_730));
    assert_eq!(exact.len(), 2 * ACCESS_WINDOW_BYTES);
    let window = access_window(&exact);
    assert_eq!(window.head, exact);
    assert!(window.tail.is_empty());

    // One byte over the budget splits into two ends that never overlap or split a character.
    let over = format!("{exact}x");
    assert_eq!(over.len(), 2 * ACCESS_WINDOW_BYTES + 1);
    let window = access_window(&over);
    assert!(window.head.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.tail.len() <= ACCESS_WINDOW_BYTES);
    assert!(over.is_char_boundary(window.head.len()));
    let tail_start = over.len() - window.tail.len();
    assert!(over.is_char_boundary(tail_start));
    assert!(window.head.len() <= tail_start);
    assert!(window.head.len() + window.tail.len() <= 2 * ACCESS_WINDOW_BYTES);

    // A long paragraph after a short title keeps both ends: the head carries the body, not the
    // title alone, and the trailing newline does not empty the tail.
    let title = "# 白湖科考站 10 月 22 日观测\n";
    let titled = format!("{title}{}\n", "白湖".repeat(2_400));
    let window = access_window(&titled);
    assert!(window.head.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.head.len() > title.len());
    assert!(window.head.contains("白湖"));
    assert!(!window.tail.is_empty());
    assert!(window.tail.ends_with('\n'));
    assert!(titled.starts_with(&window.head));
    assert!(titled.ends_with(&window.tail));
    let tail_start = titled.len() - window.tail.len();
    assert!(window.head.len() <= tail_start);
    assert!(window.tail.contains("白湖"));
    assert!(titled.is_char_boundary(window.head.len()));
    assert!(titled.is_char_boundary(tail_start));

    // Short lines and one long paragraph mix: the head still reaches the paragraph.
    let mut mixed = String::from("# 标题\n");
    for line in 0..100 {
        mixed.push_str(&format!("第 {line} 行。\n"));
    }
    mixed.push_str(&"长篇段落".repeat(800));
    mixed.push('\n');
    let window = access_window(&mixed);
    assert!(window.head.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.tail.len() <= ACCESS_WINDOW_BYTES);
    assert!(!window.tail.is_empty());
    assert!(mixed.starts_with(&window.head));
    assert!(mixed.ends_with(&window.tail));
    assert!(mixed.is_char_boundary(window.head.len()));
    assert!(mixed.is_char_boundary(mixed.len() - window.tail.len()));
    assert!(window.head.len() <= mixed.len() - window.tail.len());

    // A single unbroken line past both ends is cut on scalar boundaries, never mid-character.
    let unbroken = "白".repeat(3_000);
    let window = access_window(&unbroken);
    assert!(window.head.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.tail.len() <= ACCESS_WINDOW_BYTES);
    assert!(unbroken.is_char_boundary(window.head.len()));
    assert!(unbroken.is_char_boundary(unbroken.len() - window.tail.len()));

    // Both cut points land inside multi-byte characters; the ends move to a scalar boundary.
    let multibyte = "白".repeat(2_731);
    assert_eq!(multibyte.len(), 8_193);
    let window = access_window(&multibyte);
    assert!(multibyte.is_char_boundary(window.head.len()));
    assert!(multibyte.is_char_boundary(multibyte.len() - window.tail.len()));
    assert!(window.head.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.tail.len() <= ACCESS_WINDOW_BYTES);

    // Equal-length lines reach the line-aligned branch at both ends: the head ends on a newline
    // and the tail starts one byte after one.
    let lines = "第一行。\n".repeat(700);
    assert!(lines.len() > 2 * ACCESS_WINDOW_BYTES);
    let window = access_window(&lines);
    assert!(window.head.ends_with('\n'));
    assert!(!window.tail.is_empty());
    let tail_start = lines.len() - window.tail.len();
    assert_eq!(lines.as_bytes()[tail_start - 1], b'\n');
    assert!(window.head.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.tail.len() <= ACCESS_WINDOW_BYTES);
    assert!(window.head.len() <= tail_start);
}

#[tokio::test]
async fn an_accepted_decision_is_journaled_and_a_resume_reads_the_stored_answer() {
    let corpus = Corpus::load();
    let mut journal = journal(&corpus, &["D3"]).await;
    let document = corpus.bytes("D3");
    let digest = digest_of(&document);
    let reply = corpus.decision("D3", "B");
    let (start, end, quote) = corpus.span("D3", "D3.1");

    let record = ok(record_access(
        journal.connection(),
        journal.key(),
        &source_id("D3"),
        &digest,
        &document,
        &reply,
    )
    .await);
    assert_eq!(record.access, AccessDecision::Experienced);
    assert_eq!(record.anchors.len(), 1);
    assert_eq!(record.anchors[0].text, quote);
    assert_eq!(
        (
            record.anchors[0].byte_start as usize,
            record.anchors[0].byte_end as usize
        ),
        (start, end)
    );
    assert_eq!(&document[start..end], quote);
    let (date_start, date_end, date_text) = corpus.span("D3", "D3.t");
    let date = record.date.as_ref().expect("the annotated date quote");
    assert_eq!(date.text, date_text);
    assert_eq!(
        (date.byte_start as usize, date.byte_end as usize),
        (date_start, date_end)
    );

    let checkpoints = ok(access_checkpoints(journal.connection(), journal.key()).await);
    assert_eq!(checkpoints.len(), 1);
    assert_eq!(checkpoints[0].document_id, source_id("D3"));
    assert_eq!(checkpoints[0].version, 1);
    let stored: Value =
        serde_json::from_str(&checkpoints[0].output).expect("the stored decision is JSON");
    assert_eq!(stored["access"], "experienced");
    assert_eq!(stored["anchors"], json!([quote]));
    assert_eq!(stored["date_quote"], json!(date_text));
    assert_eq!(checkpoints[0].digest, ok(jcs_sha256_hex(&stored)));

    // A resumed pass reads and revalidates the same decision; it asks no second question.
    let resumed = ok(journaled_access(
        journal.connection(),
        journal.key(),
        &source_id("D3"),
        1,
        &digest,
        &document,
    )
    .await)
    .expect("the decision is journaled");
    assert_eq!(resumed, record);

    // A reopened authority reads the same decision; the run is not asked again.
    journal.reopen().await;
    assert_eq!(
        ok(journaled_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            1,
            &digest,
            &document,
        )
        .await),
        Some(record.clone())
    );

    // A checkpoint bound to another version is a refusal, never empty work.
    let version = refused(
        journaled_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            2,
            &digest,
            &document,
        )
        .await,
    );
    assert_eq!(version.code, SpokeRejectCode::InternalError);
    assert!(version.message.contains("version"), "{}", version.message);

    // The same decision replays without rewriting; another valid decision conflicts.
    ok(record_access(
        journal.connection(),
        journal.key(),
        &source_id("D3"),
        &digest,
        &document,
        &reply,
    )
    .await);
    let changed = json!({
        "access": "learned",
        "anchors": [quote],
        "date_quote": date_text,
    });
    let conflict = refused(
        record_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            &digest,
            &document,
            &changed,
        )
        .await,
    );
    assert_eq!(conflict.code, SpokeRejectCode::IdempotencyConflict);
    assert_eq!(
        ok(access_checkpoints(journal.connection(), journal.key()).await),
        checkpoints
    );

    // Bytes other than the pinned version decide nothing.
    let other = corpus.bytes("D1");
    assert_invalid(
        record_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            &digest,
            &other,
            &reply,
        )
        .await,
        "pinned document version",
    );

    // A damaged digest is a corrupt checkpoint, not an undecided document.
    tamper_digest(&journal, &source_id("D3")).await;
    let corrupt = refused(
        journaled_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            1,
            &digest,
            &document,
        )
        .await,
    );
    assert_eq!(corrupt.code, SpokeRejectCode::InternalError);
    assert!(corrupt.message.contains("digest"), "{}", corrupt.message);
}

#[tokio::test]
async fn a_missing_absent_or_ambiguous_receipt_is_refused_and_the_document_stays_undecided() {
    let corpus = Corpus::load();
    let journal = journal(&corpus, &["D3"]).await;
    let document = corpus.bytes("D3");
    let digest = digest_of(&document);
    let (_, _, date) = corpus.span("D3", "D3.t");
    let (_, _, quote) = corpus.span("D3", "D3.1");
    let too_many = vec![quote.clone(); MAX_RECEIPT_ANCHORS + 1];

    let refused_replies = [
        (
            json!({ "access": "experienced", "anchors": [], "date_quote": date }),
            "at least one receipt quote",
        ),
        (
            json!({ "access": "experienced", "anchors": ["北坡结实一般。"], "date_quote": date }),
            "does not occur in the document",
        ),
        (
            json!({ "access": "experienced", "anchors": ["站务会"], "date_quote": date }),
            "occurs more than once in the document",
        ),
        (
            json!({ "access": "none", "anchors": [], "date_quote": date }),
            "carries no date quote",
        ),
        (
            json!({ "access": "none", "anchors": [quote], "date_quote": null }),
            "carries no receipt quote",
        ),
        (
            json!({ "access": "none", "anchors": [], "date_quote": null, "note": "extra" }),
            "closed schema",
        ),
        (json!({ "access": "none", "anchors": [] }), "missing field"),
        (
            json!({ "access": "experienced", "anchors": too_many, "date_quote": date }),
            "at most 8 receipt quotes",
        ),
    ];
    for (case, (reply, expected)) in refused_replies.into_iter().enumerate() {
        let outcome = record_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            &digest,
            &document,
            &reply,
        )
        .await;
        let reject = match outcome {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("case {case} was accepted: {reply}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput, "{reject:?}");
        assert!(
            reject.message.contains(expected),
            "{} does not mention {expected}",
            reject.message
        );
        assert!(
            ok(access_checkpoints(journal.connection(), journal.key()).await).is_empty(),
            "a refused decision is not journaled: {reply}"
        );
    }

    // N4 leaves the document uncertain but undecided: the correct answer is still accepted and
    // only then is the document leg reachable.
    let accepted = ok(record_access(
        journal.connection(),
        journal.key(),
        &source_id("D3"),
        &digest,
        &document,
        &corpus.decision("D3", "B"),
    )
    .await);
    assert_eq!(accepted.access, AccessDecision::Experienced);
    assert_eq!(
        ok(access_checkpoints(journal.connection(), journal.key()).await).len(),
        1
    );
}

// A quote that repeats inside itself is two anchors, not one: the count is taken on every
// character boundary, so "aa" in "aaa" is ambiguous, while one occurrence — at the document's
// first or last byte — resolves to the exact span.
#[tokio::test]
async fn an_overlapping_repeat_is_ambiguous_while_edge_quotes_resolve() {
    let corpus = Corpus::load();
    let overlap_journal = journal(&corpus, &["D3"]).await;
    let overlapping = "aaa 北北北 𝄞𝄞𝄞 tail";
    let digest = digest_of(overlapping);
    let reply =
        |quote: &str| json!({ "access": "experienced", "anchors": [quote], "date_quote": null });
    for quote in ["aa", "北北", "𝄞𝄞"] {
        assert_invalid(
            record_access(
                overlap_journal.connection(),
                overlap_journal.key(),
                &source_id("overlap"),
                &digest,
                overlapping,
                &reply(quote),
            )
            .await,
            "occurs more than once",
        );
    }

    let document = corpus.bytes("D3");
    let digest = digest_of(&document);
    let start = "# 站务会议纪要";
    let first = journal(&corpus, &["D3"]).await;
    let record = ok(record_access(
        first.connection(),
        first.key(),
        &source_id("D3"),
        &digest,
        &document,
        &reply(start),
    )
    .await);
    assert_eq!(record.anchors.len(), 1);
    assert_eq!(record.anchors[0].byte_start, 0);
    assert_eq!(record.anchors[0].byte_end, start.len() as u64);

    let end = "白湖科考站站务会";
    let last = journal(&corpus, &["D3"]).await;
    let record = ok(record_access(
        last.connection(),
        last.key(),
        &source_id("D3"),
        &digest,
        &document,
        &reply(end),
    )
    .await);
    assert_eq!(record.anchors.len(), 1);
    assert_eq!(
        record.anchors[0].byte_start as usize,
        document.len() - end.len()
    );
    assert_eq!(record.anchors[0].byte_end as usize, document.len());
}

#[tokio::test]
async fn contrasting_admissions_resolve_to_the_annotated_bytes() {
    let corpus = Corpus::load();

    // A's own record on D1, and B's nothing on the same document in its own run.
    let own_run = journal(&corpus, &["D1"]).await;
    let d1 = corpus.bytes("D1");
    let own = ok(record_access(
        own_run.connection(),
        own_run.key(),
        &source_id("D1"),
        &digest_of(&d1),
        &d1,
        &corpus.decision("D1", "A"),
    )
    .await);
    assert_eq!(own.access, AccessDecision::OwnRecord);
    let (start, end, quote) = corpus.span("D1", "D1.1");
    assert_eq!(own.anchors[0].text, quote);
    assert_eq!(
        (
            own.anchors[0].byte_start as usize,
            own.anchors[0].byte_end as usize
        ),
        (start, end)
    );

    let mut none_run = journal(&corpus, &["D1"]).await;
    let none = ok(record_access(
        none_run.connection(),
        none_run.key(),
        &source_id("D1"),
        &digest_of(&d1),
        &d1,
        &corpus.decision("D1", "B"),
    )
    .await);
    assert_eq!(none.access, AccessDecision::None);
    assert!(none.anchors.is_empty());
    assert!(none.date.is_none());

    // A `none` decision also survives a reopen and is not asked again.
    none_run.reopen().await;
    assert_eq!(
        ok(journaled_access(
            none_run.connection(),
            none_run.key(),
            &source_id("D1"),
            1,
            &digest_of(&d1),
            &d1,
        )
        .await),
        Some(none)
    );

    // The station's receipt on D4: the signed-for line is both receipt and date span.
    let receipt_run = journal(&corpus, &["D4"]).await;
    let d4 = corpus.bytes("D4");
    let receipt = ok(record_access(
        receipt_run.connection(),
        receipt_run.key(),
        &source_id("D4"),
        &digest_of(&d4),
        &d4,
        &corpus.decision("D4", "A"),
    )
    .await);
    assert_eq!(receipt.access, AccessDecision::Receipt);
    let (start, end, quote) = corpus.span("D4", "D4.4");
    let date = receipt.date.as_ref().expect("D4.4 is the date span");
    assert_eq!(date.text, quote);
    assert_eq!(date.text, receipt.anchors[0].text);
    assert_eq!(
        (date.byte_start as usize, date.byte_end as usize),
        (start, end)
    );
}

#[test]
fn a_date_quote_never_begins_inside_a_longer_number() {
    let corpus = Corpus::load();
    let document = corpus.bytes("D4");

    let tail = json!({
        "access": "receipt",
        "anchors": ["白湖科考站 10 月 25 日签收，程野、许棠已阅。"],
        "date_quote": "1 月",
    });
    let reject = refused(validate_access_output(&tail, &document));
    assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    assert!(
        reject.message.contains("longer number"),
        "{}",
        reject.message
    );

    let whole = json!({
        "access": "receipt",
        "anchors": ["白湖科考站 10 月 25 日签收，程野、许棠已阅。"],
        "date_quote": "11 月",
    });
    let record = ok(validate_access_output(&whole, &document));
    let date = record.date.expect("the month quote resolves");
    assert_eq!(date.text, "11 月");
    assert_eq!(
        &document[date.byte_start as usize..date.byte_end as usize],
        "11 月"
    );

    // A date that is only the leading part of a longer number is refused at the other edge too.
    let prefix_document = "# 站务会议纪要 · 10 月 22 日\n\n出席：程野、许棠、站长。\n";
    let prefix = json!({
        "access": "experienced",
        "anchors": ["出席：程野、许棠、站长。"],
        "date_quote": "10 月 2",
    });
    let reject = refused(validate_access_output(&prefix, prefix_document));
    assert!(
        reject.message.contains("longer number"),
        "{}",
        reject.message
    );

    // A multi-byte quotation resolves to its exact UTF-8 span, never to the model's offsets.
    let document = "观测 🔭 记录\n日期 10 月 20 日\n";
    let reply = json!({
        "access": "experienced",
        "anchors": ["观测 🔭 记录"],
        "date_quote": "10 月 20 日",
    });
    let record = ok(validate_access_output(&reply, document));
    let (start, end) = (
        record.anchors[0].byte_start as usize,
        record.anchors[0].byte_end as usize,
    );
    assert!(document.is_char_boundary(start) && document.is_char_boundary(end));
    assert_eq!(&document[start..end], "观测 🔭 记录");
}

#[tokio::test]
async fn decided_documents_read_in_run_order_and_another_requester_sees_nothing() {
    let corpus = Corpus::load();
    let journal = journal(&corpus, &["D3", "D1"]).await;
    let d3 = corpus.bytes("D3");
    let d1 = corpus.bytes("D1");

    // Decide in the opposite order of the run to prove the read follows the journal.
    ok(record_access(
        journal.connection(),
        journal.key(),
        &source_id("D1"),
        &digest_of(&d1),
        &d1,
        &corpus.decision("D1", "B"),
    )
    .await);
    let d3_reply = corpus.decision("D3", "B");
    let d3_record = ok(record_access(
        journal.connection(),
        journal.key(),
        &source_id("D3"),
        &digest_of(&d3),
        &d3,
        &d3_reply,
    )
    .await);

    let checkpoints = ok(access_checkpoints(journal.connection(), journal.key()).await);
    assert_eq!(
        checkpoints
            .iter()
            .map(|checkpoint| checkpoint.document_id.as_str())
            .collect::<Vec<_>>(),
        vec![source_id("D3"), source_id("D1")]
    );
    assert_eq!(
        ok(journaled_access(
            journal.connection(),
            journal.key(),
            &source_id("D3"),
            1,
            &digest_of(&d3),
            &d3,
        )
        .await),
        Some(d3_record)
    );

    // Another requester's run id is not this run: it reads nothing and writes nothing.
    let other = RunKey {
        space_id: SPACE,
        requester: "caller_other",
        run_id: RUN,
    };
    assert!(ok(journaled_access(
        journal.connection(),
        other,
        &source_id("D3"),
        1,
        &digest_of(&d3),
        &d3,
    )
    .await)
    .is_none());
    assert_invalid(
        record_access(
            journal.connection(),
            other,
            &source_id("D3"),
            &digest_of(&d3),
            &d3,
            &d3_reply,
        )
        .await,
        "no chunk for this document",
    );
}

/// Every property name one schema declares, at any depth.
fn collect_members(schema: &Value, members: &mut BTreeSet<String>) {
    if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
        for (name, member) in properties {
            members.insert(name.clone());
            collect_members(member, members);
        }
    }
    if let Some(items) = schema.get("items") {
        collect_members(items, members);
    }
    if let Some(variants) = schema.get("oneOf").and_then(Value::as_array) {
        for variant in variants {
            collect_members(variant, members);
        }
    }
}

#[test]
fn the_documents_call_sends_the_receipt_and_the_chunk() {
    let corpus = Corpus::load();
    let bytes = corpus.bytes("D3");
    let digest = digest_of(&bytes);
    let document_id = source_id("D3");
    let chunk = corpus.chunk("D3");
    let access = corpus.access("D3", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let path = corpus.entry("D3")["path"].as_str();
    let perspective = corpus.perspective("B");
    let cited = Vec::new();

    let payload: Value =
        serde_json::from_str(&documents_payload(&perspective, None, path, &leg, &cited))
            .expect("the payload is one JSON object");
    let members: BTreeSet<&str> = payload
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        members,
        BTreeSet::from([
            "methodology",
            "leg",
            "perspective",
            "source_note",
            "document",
            "chunk_text",
            "cited_items",
        ])
    );
    assert_eq!(payload["methodology"], METHODOLOGY_VERSION);
    assert_eq!(payload["leg"], "documents");
    assert_eq!(payload["document"]["id"], document_id);
    assert_eq!(payload["document"]["version"], 1);
    assert_eq!(payload["document"]["path"], path.expect("the pinned path"));
    assert_eq!(payload["document"]["access"], "experienced");
    let (_, _, anchor) = corpus.span("D3", "D3.1");
    assert_eq!(payload["document"]["anchors"], json!([anchor]));
    let document_members: BTreeSet<&str> = payload["document"]
        .as_object()
        .expect("a document")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        document_members,
        BTreeSet::from(["id", "version", "path", "access", "anchors", "date_quote"])
    );
    assert_eq!(payload["chunk_text"], bytes);
    assert_eq!(payload["cited_items"], json!([]));

    // The reviewer reads the same document and chunk and the validated claims.
    let reply = json!({ "claims": [corpus.claim("xt-m3", &["D3.4"], &[])] });
    let claims = ok(validate_claim_output(&reply, &leg, &cited));
    let review: Value = serde_json::from_str(&documents_review_payload(
        &perspective,
        None,
        path,
        &leg,
        &cited,
        &claims,
    ))
    .expect("the payload is one JSON object");
    assert_eq!(review["leg"], "documents");
    assert_eq!(review["claims"][0]["index"], 0);
    assert_eq!(review["claims"][0]["family"], "memory");
    assert_eq!(review["claims"][0]["as_of"], corpus.item("xt-m3")["date"]);
    assert_eq!(
        review["claims"][0]["facts"],
        json!([corpus.span_any("D3.4").3])
    );

    // The extractor schema stays closed and bounded; the reviewer schema cannot name a fact.
    let schema = claim_schema();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["claims"]["maxItems"],
        json!(MAX_CLAIMS_PER_CHUNK)
    );
    let claim = &schema["properties"]["claims"]["items"];
    assert_eq!(claim["additionalProperties"], false);
    assert_eq!(
        claim["required"],
        json!(["family", "kind", "text", "as_of", "facts", "prior"])
    );
    assert_eq!(
        claim["properties"]["facts"]["maxItems"],
        json!(MAX_FACTS_PER_CLAIM)
    );
    assert_eq!(
        claim["properties"]["prior"]["maxItems"],
        json!(MAX_PRIOR_CITATIONS)
    );
    let reviewer = claim_review_schema();
    assert_eq!(reviewer["additionalProperties"], false);
    let mut members = BTreeSet::new();
    collect_members(reviewer, &mut members);
    for forbidden in ["facts", "prior", "as_of", "anchor", "family"] {
        assert!(
            !members.contains(forbidden),
            "the reviewer schema declares {forbidden}"
        );
    }
    // The prompts mirror the claim, fact, prior and date bounds and rules the validators apply.
    assert!(
        DOCUMENTS_PROMPT.contains("at most 32 claims"),
        "{DOCUMENTS_PROMPT}"
    );
    assert!(
        DOCUMENTS_PROMPT.contains("one to 8 quotations"),
        "{DOCUMENTS_PROMPT}"
    );
    assert!(
        DOCUMENTS_PROMPT.contains("at most 8 ids"),
        "{DOCUMENTS_PROMPT}"
    );
    assert!(
        DOCUMENTS_PROMPT.contains("inside one of the facts you quote"),
        "{DOCUMENTS_PROMPT}"
    );
    assert!(
        DOCUMENTS_PROMPT.contains("document.date_quote"),
        "{DOCUMENTS_PROMPT}"
    );
    assert!(
        DOCUMENTS_PROMPT.contains("part of a longer number"),
        "{DOCUMENTS_PROMPT}"
    );
    assert!(
        !DOCUMENTS_PROMPT.contains("or from chunk_text"),
        "the prompt must not advertise a date its validator refuses"
    );
}

#[test]
fn accepting_a_claim_resolves_its_fact_and_date_to_the_annotated_bytes() {
    let corpus = Corpus::load();
    for case_id in ["P1", "P2"] {
        let case = corpus.case(case_id);
        let view = case["view"].as_str().expect("a view");
        let document_id = case["document"].as_str().expect("a document");
        let item_id = case["claim"].as_str().expect("a claim");
        let span_id = case["span"].as_str().expect("a fact span");
        let bytes = corpus.bytes(document_id);
        let digest = digest_of(&bytes);
        let gate_id = source_id(document_id);
        let chunk = corpus.line_chunk(document_id, span_id);
        let access = corpus.access(document_id, view);
        assert_ne!(access.access, AccessDecision::None);
        let leg = document_leg(&bytes, &chunk, &access, &gate_id, &digest);
        let chunk_slice = &bytes[chunk.start as usize..chunk.end as usize];

        let reply = json!({ "claims": [corpus.claim(item_id, &[span_id], &[])] });
        let claims = ok(validate_claim_output(&reply, &leg, &[]));
        assert_eq!(claims.len(), 1, "{case_id}");
        let claim = &claims[0];
        let (start, end, text) = corpus.span(document_id, span_id);
        assert_eq!(claim.facts()[0].document_id, gate_id);
        assert_eq!(claim.facts()[0].version, 1);
        assert_eq!(claim.facts()[0].digest, digest);
        assert_eq!(
            (
                claim.facts()[0].byte_start as usize,
                claim.facts()[0].byte_end as usize
            ),
            (start, end)
        );
        assert_eq!(&bytes[start..end], text);

        // The date is located inside the document's annotated date span, never at the model's
        // offset.
        let date_span = corpus.entry(document_id)["access"][view]["date"]
            .as_str()
            .expect("a date span");
        let (date_start, date_end, date_text) = corpus.span(document_id, date_span);
        assert!(
            claim.as_of_span().byte_start as usize >= date_start
                && claim.as_of_span().byte_end as usize <= date_end,
            "{case_id}: {} is outside {date_span}",
            claim.as_of()
        );
        assert!(date_text.contains(claim.as_of()));
        assert_eq!(
            &bytes[claim.as_of_span().byte_start as usize..claim.as_of_span().byte_end as usize],
            claim.as_of()
        );

        // The fact's line does not carry the title date, yet both legs see the validated receipt
        // date; neither receives extra document lines.
        assert!(chunk_slice.contains(text.as_str()));
        assert!(!chunk_slice.contains(date_text.as_str()), "{case_id}");
        assert!(!chunk_slice.contains(claim.as_of()), "{case_id}");
        let perspective = corpus.perspective(view);
        let extractor: Value =
            serde_json::from_str(&documents_payload(&perspective, None, None, &leg, &[]))
                .expect("the payload is JSON");
        assert_eq!(extractor["document"]["date_quote"], date_text, "{case_id}");
        assert_eq!(extractor["chunk_text"], chunk_slice, "{case_id}");
        assert!(!extractor["chunk_text"]
            .as_str()
            .expect("a chunk text")
            .contains(date_text.as_str()));
        assert!(!extractor["chunk_text"]
            .as_str()
            .expect("a chunk text")
            .contains(claim.as_of()));
        let reviewer: Value = serde_json::from_str(&documents_review_payload(
            &perspective,
            None,
            None,
            &leg,
            &[],
            &claims,
        ))
        .expect("the payload is JSON");
        assert_eq!(reviewer["document"]["date_quote"], date_text, "{case_id}");
        assert_eq!(reviewer["chunk_text"], chunk_slice, "{case_id}");

        let reviewed = ok(validate_claim_review(
            &json!({ "decisions": [{ "index": 0, "action": "accept", "reason": "the bytes support it" }] }),
            &claims,
        ));
        assert_eq!(reviewed[0].action(), ReviewAction::Accept);
        assert_eq!(reviewed[0].claim(), claim);
    }
}

#[test]
fn a_document_without_a_receipt_refuses_every_claim() {
    let corpus = Corpus::load();
    let stripped = json!({ "access": "none", "anchors": [], "date_quote": null });
    let cases = [
        ("N1", "B", "D1", "D1.3", None),
        ("N2", "A", "D4", "D4.2", Some(stripped)),
        ("N3", "A", "D2", "D2.2", None),
    ];
    for (case_id, view, document_id, span_id, forced) in cases {
        let bytes = corpus.bytes(document_id);
        let digest = digest_of(&bytes);
        let gate_id = source_id(document_id);
        let chunk = corpus.chunk(document_id);
        let access = match forced {
            Some(reply) => ok(validate_access_output(&reply, &bytes)),
            None => corpus.access(document_id, view),
        };
        assert_eq!(access.access, AccessDecision::None, "{case_id}");
        let leg = document_leg(&bytes, &chunk, &access, &gate_id, &digest);
        let (_, _, fact) = corpus.span(document_id, span_id);
        let reply = json!({
            "claims": [{
                "family": "memory",
                "kind": "observation",
                "text": "一条声称",
                "as_of": "10 月 22 日",
                "facts": [fact],
                "prior": [],
            }]
        });
        assert_invalid(validate_claim_output(&reply, &leg, &[]), "no receipt");
    }
}

#[test]
fn a_fact_that_is_absent_or_occurs_twice_refuses_the_claim() {
    let corpus = Corpus::load();
    let bytes = corpus.bytes("D3");
    let digest = digest_of(&bytes);
    let document_id = source_id("D3");
    let chunk = corpus.chunk("D3");
    let access = corpus.access("D3", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let date = corpus.span("D3", "D3.t").2;

    for (fact, expected) in [
        ("北坡结实一般。", "does not occur in the chunk"),
        ("站务会", "occurs more than once in the chunk"),
    ] {
        let reply = json!({
            "claims": [{
                "family": "memory",
                "kind": "observation",
                "text": "一条声称",
                "as_of": date,
                "facts": [fact],
                "prior": [],
            }]
        });
        assert_invalid(validate_claim_output(&reply, &leg, &[]), expected);
    }
}

#[test]
fn a_claim_date_must_be_written_where_its_evidence_is() {
    let corpus = Corpus::load();

    // A date the document never wrote is refused.
    let bytes = corpus.bytes("D3");
    let digest = digest_of(&bytes);
    let document_id = source_id("D3");
    let chunk = corpus.chunk("D3");
    let access = corpus.access("D3", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let mut claim = corpus.claim("xt-m3", &["D3.4"], &[]);
    claim["as_of"] = json!("11 月 21 日");
    assert_invalid(
        validate_claim_output(&json!({ "claims": [claim] }), &leg, &[]),
        "does not occur in the document",
    );

    // A date that only occurs as the tail of a longer number never settles.
    let bytes = corpus.bytes("D4");
    let digest = digest_of(&bytes);
    let document_id = source_id("D4");
    let chunk = corpus.chunk("D4");
    let access = corpus.access("D4", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let mut claim = corpus.claim("xt-m4", &["D4.2"], &[]);
    claim["as_of"] = json!("1 月");
    assert_invalid(
        validate_claim_output(&json!({ "claims": [claim] }), &leg, &[]),
        "longer number",
    );

    // A date that is only the leading part of a longer number never settles either.
    let bytes = corpus.bytes("D4");
    let digest = digest_of(&bytes);
    let document_id = source_id("D4");
    let chunk = corpus.chunk("D4");
    let access = corpus.access("D4", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let mut claim = corpus.claim("xt-m4", &["D4.2"], &[]);
    claim["as_of"] = json!("10 月 2");
    assert_invalid(
        validate_claim_output(&json!({ "claims": [claim] }), &leg, &[]),
        "longer number",
    );

    // A date carried inside the fact span itself settles there.
    let bytes = corpus.bytes("D2");
    let digest = digest_of(&bytes);
    let document_id = source_id("D2");
    let chunk = corpus.chunk("D2");
    let access = corpus.access("D2", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let claims = ok(validate_claim_output(
        &json!({ "claims": [corpus.claim("xt-m2", &["D2.4"], &[])] }),
        &leg,
        &[],
    ));
    let (start, end, _) = corpus.span("D2", "D2.4");
    assert!(claims[0].as_of_span().byte_start as usize >= start);
    assert!(claims[0].as_of_span().byte_end as usize <= end);
    assert_eq!(
        &bytes
            [claims[0].as_of_span().byte_start as usize..claims[0].as_of_span().byte_end as usize],
        "10 月 14 日"
    );
}

#[test]
fn the_reviewer_decides_every_claim_once_and_cannot_replace_evidence() {
    let corpus = Corpus::load();
    let bytes = corpus.bytes("D3");
    let digest = digest_of(&bytes);
    let document_id = source_id("D3");
    let chunk = corpus.chunk("D3");
    let access = corpus.access("D3", "B");
    let leg = document_leg(&bytes, &chunk, &access, &document_id, &digest);
    let claims = ok(validate_claim_output(
        &json!({
            "claims": [
                corpus.claim("xt-m3", &["D3.4"], &[]),
                corpus.claim("xt-k3", &["D3.5", "D3.6"], &[]),
                corpus.claim("cy-m2", &["D3.2"], &[]),
            ]
        }),
        &leg,
        &[],
    ));
    assert_eq!(claims.len(), 3);

    // The mixed reply uses the closed schema's exact shapes: accept and reject carry no
    // replacement, and a revise carries its replacement inside `content`.
    let reviewed = ok(validate_claim_review(
        &json!({ "decisions": [
            { "index": 0, "action": "accept", "reason": "the minutes record it" },
            {
                "index": 1,
                "action": "revise",
                "kind": "equipment",
                "content": { "text": "柴油库存四十桶，可用到 12 月 5 日。" },
                "reason": "the truer statement"
            },
            { "index": 2, "action": "reject", "reason": "the chunk does not support it" }
        ] }),
        &claims,
    ));
    assert_eq!(reviewed.len(), 3);
    assert_eq!(reviewed[0].action(), ReviewAction::Accept);
    assert_eq!(reviewed[0].kind(), "observation");
    assert_eq!(reviewed[1].action(), ReviewAction::Revise);
    assert_eq!(reviewed[1].kind(), "equipment");
    assert_eq!(reviewed[1].text(), "柴油库存四十桶，可用到 12 月 5 日。");
    assert_eq!(reviewed[2].action(), ReviewAction::Reject);
    assert_eq!(reviewed[2].kind(), claims[2].kind());
    assert_eq!(reviewed[2].text(), claims[2].text());
    // A revise never moves the facts, the date or the citations.
    assert_eq!(reviewed[1].claim().facts(), claims[1].facts());
    assert_eq!(reviewed[1].claim().as_of(), claims[1].as_of());
    assert_eq!(reviewed[1].claim().as_of_span(), claims[1].as_of_span());
    assert_eq!(reviewed[1].claim().prior(), claims[1].prior());

    let refusals = [
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok" }
            ] }),
            "decisions for 3 claims",
        ),
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok" },
                { "index": 0, "action": "accept", "reason": "again" },
                { "index": 1, "action": "accept", "reason": "ok" }
            ] }),
            "more than once",
        ),
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok", "facts": ["x"] },
                { "index": 1, "action": "accept", "reason": "ok" },
                { "index": 2, "action": "accept", "reason": "ok" }
            ] }),
            "closed schema",
        ),
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok", "content": { "text": "x" } },
                { "index": 1, "action": "accept", "reason": "ok" },
                { "index": 2, "action": "accept", "reason": "ok" }
            ] }),
            "does not revise",
        ),
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok" },
                { "index": 1, "action": "accept", "reason": "ok" },
                { "index": 3, "action": "accept", "reason": "ok" }
            ] }),
            "which this chunk did not yield",
        ),
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok" },
                { "index": 1, "action": "revise", "reason": "no text" },
                { "index": 2, "action": "accept", "reason": "ok" }
            ] }),
            "no replacement text",
        ),
        (
            // A bare top-level text is not a member of the closed schema.
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok" },
                { "index": 1, "action": "revise", "text": "柴油库存四十桶。", "reason": "bare text" },
                { "index": 2, "action": "accept", "reason": "ok" }
            ] }),
            "closed schema",
        ),
        (
            json!({ "decisions": [
                { "index": 0, "action": "accept", "reason": "ok" },
                { "index": 1, "action": "revise", "content": { "text": "" }, "reason": "empty" },
                { "index": 2, "action": "accept", "reason": "ok" }
            ] }),
            "empty replacement text",
        ),
    ];
    for (reply, expected) in refusals {
        assert_invalid(validate_claim_review(&reply, &claims), expected);
    }
}

/// One `10 月 14 日` receipt line, used where the receipt carries no date of its own.
const UNDATED: &str = "# 记录 · 10 月 20 日\n记录：补给船 10 月 14 日到站。\n";

fn whole_chunk(document: &str, document_id: &str) -> IngestChunk {
    IngestChunk {
        chunk_id: format!("chunk.{document_id}"),
        document_id: document_id.to_owned(),
        version: 1,
        ordinal: 0,
        start: 0,
        end: u64::try_from(document.len()).expect("a bounded document"),
        digest: digest_of(document),
        state: STATE_DECLARED.to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

fn quote_of(document: &str, text: &str) -> AccessQuote {
    let start = document.find(text).expect("the passage is in the document");
    AccessQuote {
        text: text.to_owned(),
        byte_start: start as u64,
        byte_end: (start + text.len()) as u64,
    }
}

#[test]
fn a_receipt_without_a_date_renders_null_and_dates_only_inside_a_fact() {
    let document = UNDATED;
    let digest = digest_of(document);
    let chunk = whole_chunk(document, "spec.alpha");
    let access = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![quote_of(document, "记录：补给船 10 月 14 日到站。")],
        date: None,
    };
    let leg = document_leg(document, &chunk, &access, "spec.alpha", &digest);
    let perspective = Perspective {
        name: "白湖科考站".to_owned(),
        tags: Vec::new(),
        description: None,
        aliases: Vec::new(),
    };
    let extractor: Value =
        serde_json::from_str(&documents_payload(&perspective, None, None, &leg, &[]))
            .expect("the payload is JSON");
    assert!(extractor["document"]["date_quote"].is_null());
    assert_eq!(extractor["chunk_text"], document);

    let claim = json!({
        "family": "memory",
        "kind": "observation",
        "text": "补给船 10 月 14 日到站。",
        "as_of": "10 月 14 日",
        "facts": ["记录：补给船 10 月 14 日到站。"],
        "prior": [],
    });
    let claims = ok(validate_claim_output(
        &json!({ "claims": [claim] }),
        &leg,
        &[],
    ));
    let reviewer: Value = serde_json::from_str(&documents_review_payload(
        &perspective,
        None,
        None,
        &leg,
        &[],
        &claims,
    ))
    .expect("the payload is JSON");
    assert!(reviewer["document"]["date_quote"].is_null());

    // Without a receipt date, a date outside the fact spans has nowhere to be written.
    let outside = json!({
        "family": "memory",
        "kind": "observation",
        "text": "一条声称",
        "as_of": "10 月 20 日",
        "facts": ["记录：补给船 10 月 14 日到站。"],
        "prior": [],
    });
    assert_invalid(
        validate_claim_output(&json!({ "claims": [outside] }), &leg, &[]),
        "not written inside",
    );
}

#[test]
fn an_overlapping_quote_is_never_exactly_once() {
    let document = "白白白\n";
    let rejecting = refused(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": ["白白"],
            "date_quote": null,
        }),
        document,
    ));
    assert!(
        rejecting.message.contains("occurs more than once"),
        "{}",
        rejecting.message
    );

    let digest = digest_of(document);
    let chunk = whole_chunk(document, "spec.alpha");
    let access = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![quote_of(document, "白白白")],
        date: None,
    };
    let leg = document_leg(document, &chunk, &access, "spec.alpha", &digest);
    let reply = json!({ "claims": [{
        "family": "memory",
        "kind": "observation",
        "text": "一条声称",
        "as_of": "白白白",
        "facts": ["白白"],
        "prior": [],
    }] });
    assert_invalid(
        validate_claim_output(&reply, &leg, &[]),
        "occurs more than once in the chunk",
    );
}

#[test]
fn the_documents_reply_bounds_refuse_before_any_claim() {
    let document = UNDATED;
    let digest = digest_of(document);
    let chunk = whole_chunk(document, "spec.alpha");
    let access = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![quote_of(document, "记录：补给船 10 月 14 日到站。")],
        date: Some(quote_of(document, "记录：补给船 10 月 14 日到站。")),
    };
    let leg = document_leg(document, &chunk, &access, "spec.alpha", &digest);
    let base = json!({
        "family": "memory",
        "kind": "observation",
        "text": "补给船 10 月 14 日到站。",
        "as_of": "10 月 14 日",
        "facts": ["记录：补给船 10 月 14 日到站。"],
        "prior": [],
    });

    let too_many_claims = json!({ "claims": vec![base.clone(); MAX_CLAIMS_PER_CHUNK + 1] });
    assert_invalid(
        validate_claim_output(&too_many_claims, &leg, &[]),
        "more than the 32",
    );

    let mut too_many_facts = base.clone();
    too_many_facts["facts"] = json!(vec![
        "记录：补给船 10 月 14 日到站。";
        MAX_FACTS_PER_CLAIM + 1
    ]);
    assert_invalid(
        validate_claim_output(&json!({ "claims": [too_many_facts] }), &leg, &[]),
        "one to 8 is the bound",
    );

    let mut too_many_prior = base;
    too_many_prior["prior"] = json!((0..MAX_PRIOR_CITATIONS + 1)
        .map(|i| format!("ke_{i}"))
        .collect::<Vec<_>>());
    assert_invalid(
        validate_claim_output(&json!({ "claims": [too_many_prior] }), &leg, &[]),
        "more than the 8",
    );
}

#[test]
fn the_access_date_quote_is_bounded_and_visible() {
    // Exactly 240 UTF-8 bytes is admitted.
    let date = "日".repeat(MAX_DATE_QUOTE_BYTES / 3);
    assert_eq!(date.len(), MAX_DATE_QUOTE_BYTES);
    let document = format!("# 记录\n\n{date}\n");
    let record = ok(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": ["# 记录"],
            "date_quote": date,
        }),
        &document,
    ));
    assert_eq!(
        record.date.expect("the date resolves").text.len(),
        MAX_DATE_QUOTE_BYTES
    );

    // One byte beyond refuses; the quote is never truncated.
    let long = format!("{date}a");
    assert_eq!(long.len(), MAX_DATE_QUOTE_BYTES + 1);
    let document = format!("# 记录\n\n{long}\n");
    let reject = refused(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": ["# 记录"],
            "date_quote": long,
        }),
        &document,
    ));
    assert!(
        reject.message.contains("more than the 240"),
        "{}",
        reject.message
    );

    // A date in the middle of a long document is outside the head and tail the model read.
    let head = "# 记录 · 10 月 20 日\n";
    let filler = "填".repeat(3_000);
    let middle = format!("{}\n", "中".repeat(10));
    let tail = "尾部 10 月 21 日\n";
    let document = format!("{head}{filler}{middle}{filler}{tail}");
    assert!(document.len() > 2 * ACCESS_WINDOW_BYTES);
    let reject = refused(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": [head],
            "date_quote": "中中中中中中中中中中",
        }),
        &document,
    ));
    assert!(reject.message.contains("window"), "{}", reject.message);

    // The head date and the tail date are both inside the window the model read.
    let head_record = ok(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": [head],
            "date_quote": "10 月 20 日",
        }),
        &document,
    ));
    assert_eq!(head_record.date.expect("the head date").text, "10 月 20 日");
    let tail_record = ok(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": [head],
            "date_quote": "10 月 21 日",
        }),
        &document,
    ));
    assert_eq!(tail_record.date.expect("the tail date").text, "10 月 21 日");
}

#[test]
fn a_quote_longer_than_its_source_or_chunk_refuses() {
    // An anchor longer than the document is refused, never a panic.
    let document = "记录\n";
    let oversized = format!("{document}x");
    let anchor = refused(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": [oversized.clone()],
            "date_quote": null,
        }),
        document,
    ));
    assert!(
        anchor.message.contains("does not occur in the document"),
        "{}",
        anchor.message
    );

    // A date quote longer than the document is refused by the document lookup before the
    // 240-byte bound is consulted.
    let date = refused(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": ["记录"],
            "date_quote": oversized.clone(),
        }),
        document,
    ));
    assert!(
        date.message.contains("does not occur in the document"),
        "{}",
        date.message
    );

    // A fact longer than the chunk and an as_of longer than the document are both refused.
    let digest = digest_of(document);
    let chunk = whole_chunk(document, "spec.alpha");
    let access = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![quote_of(document, "记录")],
        date: None,
    };
    let leg = document_leg(document, &chunk, &access, "spec.alpha", &digest);
    let fact = refused(validate_claim_output(
        &json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条声称",
            "as_of": "记录",
            "facts": [oversized.clone()],
            "prior": [],
        }] }),
        &leg,
        &[],
    ));
    assert!(
        fact.message.contains("does not occur in the chunk"),
        "{}",
        fact.message
    );
    let as_of = refused(validate_claim_output(
        &json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条声称",
            "as_of": oversized,
            "facts": ["记录"],
            "prior": [],
        }] }),
        &leg,
        &[],
    ));
    assert!(
        as_of.message.contains("does not occur in the document"),
        "{}",
        as_of.message
    );
}

#[test]
fn a_matching_quote_can_equal_its_source_and_empty_quotes_refuse() {
    let document = "白白白";
    let digest = digest_of(document);
    let chunk = whole_chunk(document, "spec.alpha");
    let access = AccessRecord {
        access: AccessDecision::Experienced,
        anchors: vec![quote_of(document, document)],
        date: None,
    };
    let leg = document_leg(document, &chunk, &access, "spec.alpha", &digest);
    let claims = ok(validate_claim_output(
        &json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条声称",
            "as_of": "白白白",
            "facts": ["白白白"],
            "prior": [],
        }] }),
        &leg,
        &[],
    ));
    assert_eq!(
        (
            claims[0].facts()[0].byte_start,
            claims[0].facts()[0].byte_end
        ),
        (0, 9)
    );
    assert_eq!(claims[0].as_of_span().byte_start, 0);
    assert_eq!(claims[0].as_of_span().byte_end, 9);

    // Empty quotations refuse before any match is attempted.
    assert_invalid(
        validate_access_output(
            &json!({
                "access": "experienced",
                "anchors": [""],
                "date_quote": null,
            }),
            document,
        ),
        "is empty",
    );
    assert_invalid(
        validate_access_output(
            &json!({
                "access": "experienced",
                "anchors": ["白白白"],
                "date_quote": "",
            }),
            document,
        ),
        "is empty",
    );
    assert_invalid(
        validate_claim_output(
            &json!({ "claims": [{
                "family": "memory",
                "kind": "observation",
                "text": "一条声称",
                "as_of": "白白白",
                "facts": [""],
                "prior": [],
            }] }),
            &leg,
            &[],
        ),
        "empty fact",
    );
    assert_invalid(
        validate_claim_output(
            &json!({ "claims": [{
                "family": "memory",
                "kind": "observation",
                "text": "一条声称",
                "as_of": "",
                "facts": ["白白白"],
                "prior": [],
            }] }),
            &leg,
            &[],
        ),
        "no as_of date",
    );
}

#[test]
fn a_receipt_date_must_occur_exactly_once() {
    let document = "记录 · 10 月 20 日\n\n再记 · 10 月 20 日\n";
    let reject = refused(validate_access_output(
        &json!({
            "access": "experienced",
            "anchors": ["记录"],
            "date_quote": "10 月 20 日",
        }),
        document,
    ));
    assert!(
        reject.message.contains("more than once"),
        "{}",
        reject.message
    );
}

/// One authenticated Mind over a temporary tenant, for the public production entry.
struct DriverFixture {
    _dir: TempDir,
    store: MindStore,
    repos: Arc<mindcore_runtime::TenantRepos>,
    principal: Principal,
    mind: String,
    journal: PathBuf,
}

impl DriverFixture {
    async fn open() -> Self {
        let dir = TempDir::new().expect("a temporary authority root");
        let authorities = Arc::new(ok(TenantAuthorities::open(dir.path().join("root")).await));
        let authority = ok(authorities.for_tenant(TENANT).await);
        let repos = Arc::new(mindcore_runtime::TenantRepos::new(Arc::clone(&authorities)));
        ok(repos.for_tenant(TENANT).await);
        ok(mindcore_runtime::activation::activate(&authority.connection).await);
        let store = MindStore::open(&authority.directory.join("authority.sqlite3"))
            .await
            .expect("the authority store");
        let caller = mindcore_base::boundary::CallerId::new(REQUESTER);
        let created = ok(mindcore_runtime::minds::create(
            &store,
            &mindcore_runtime::minds::CreateMind {
                mind_id: None,
                display_name: Some("Public Driver".to_owned()),
                owner: caller.clone(),
            },
        )
        .await);
        ok(mindcore_runtime::minds::save_profile(
            &store,
            &caller,
            &created.id,
            &ProfileInput {
                name: "Wren".to_owned(),
                tags: vec!["林务".to_owned()],
                description: None,
                aliases: vec![],
            },
        )
        .await);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": REQUESTER,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the host principal");
        let journal = dir.path().join("journal");
        std::fs::create_dir_all(&journal).expect("the journal medium");
        DriverFixture {
            _dir: dir,
            store,
            repos,
            principal,
            mind: created.id.as_str().to_owned(),
            journal,
        }
    }

    async fn handle(&self) -> mindcore_runtime::Mind {
        ok(mindcore_runtime::Mind::open_authenticated(
            &self.store,
            self.principal.clone(),
            &self.mind,
            &self.repos,
        )
        .await)
        .with_journal_publisher(mindcore_runtime::journal_dir(self.journal.clone()))
    }
}

const PUBLIC_DOC: &str = "# 观测记录 · 10 月 22 日\n观测：华山松结实良好。\n";

fn public_reply(
    request: &mindcore_runtime::ingest::RoleRequest,
) -> mindcore_runtime::ingest::RoleReply {
    use mindcore_runtime::ingest::{IngestRole, RoleReply};
    let payload: Value = serde_json::from_str(&request.payload).expect("a JSON payload");
    match request.role {
        IngestRole::Access => RoleReply::Output(json!({
            "access": "experienced",
            "anchors": ["观测：华山松结实良好。"],
            "date_quote": "观测记录 · 10 月 22 日",
        })),
        IngestRole::Extractor => {
            let chunk = payload["chunk_text"].as_str().unwrap_or_default();
            if chunk.contains("观测：") {
                RoleReply::Output(json!({ "claims": [{
                    "family": "memory",
                    "kind": "observation",
                    "text": "华山松结实良好。",
                    "as_of": "10 月 22 日",
                    "facts": ["观测：华山松结实良好。"],
                    "prior": [],
                }] }))
            } else {
                RoleReply::Output(json!({ "claims": [] }))
            }
        }
        IngestRole::Reviewer if request.document_id.is_none() => RoleReply::Output(json!({
            "decisions": payload["judgments"]
                .as_array()
                .map(|judgments| judgments.iter().enumerate().map(|(index, _)| {
                    json!({ "index": index, "action": "accept", "reason": "supported" })
                }).collect::<Vec<_>>())
                .unwrap_or_default(),
        })),
        IngestRole::Reviewer => RoleReply::Output(json!({
            "decisions": payload["claims"]
                .as_array()
                .map(|claims| claims.iter().enumerate().map(|(index, _)| {
                    json!({ "index": index, "action": "accept", "reason": "supported" })
                }).collect::<Vec<_>>())
                .unwrap_or_default(),
        })),
        IngestRole::Synthesis => RoleReply::Output(json!({ "judgments": [] })),
    }
}

/// Whether a reviewer schema's decisions declare the `kind` member a revise may replace.
fn schema_has_kind(schema: &Value) -> bool {
    schema["properties"]["decisions"]["items"]["oneOf"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|variant| variant["properties"].get("kind").is_some())
}

#[tokio::test]
async fn the_public_production_session_drives_a_run_from_outside_the_crate() {
    use mindcore_runtime::ingest::{IngestRole, IngestStep, ProductionStart, SourceDocumentInput};
    let fixture = DriverFixture::open().await;
    let handle = fixture.handle().await;
    let imported = ok(handle
        .import_source_documents(
            "batch.public",
            &[SourceDocumentInput {
                bytes: PUBLIC_DOC.to_owned(),
                path: Some("notes/public.md".to_owned()),
            }],
        )
        .await)
    .result;
    let status = ok(handle
        .start_production(&ProductionStart {
            run_id: "run.public".to_owned(),
            import: imported,
            source_note: Some("a public note".to_owned()),
        })
        .await);
    assert_eq!(status.total_documents, 1);
    assert_eq!(status.settled_documents, 0);

    let mut saw_extractor = false;
    let mut saw_reviewer = false;
    let mut saw_synthesis = false;
    let mut finished = None;
    for _ in 0..30 {
        let step = ok(handle.ingest_step("run.public").await);
        match step {
            IngestStep::Finished(status) => {
                finished = Some(status);
                break;
            }
            IngestStep::Needs(request) => {
                let payload: Value =
                    serde_json::from_str(&request.payload).expect("the payload is ordinary JSON");
                assert_eq!(payload["methodology"], METHODOLOGY_VERSION);
                assert!(!request.call_id.is_empty());
                match request.role {
                    IngestRole::Access => {
                        assert_eq!(request.output_schema, *access_schema());
                        assert_eq!(request.system_prompt, ACCESS_PROMPT);
                        assert!(request.document_id.is_some());
                    }
                    IngestRole::Extractor => {
                        saw_extractor = true;
                        assert_eq!(request.output_schema, *claim_schema());
                        assert_eq!(request.system_prompt, DOCUMENTS_PROMPT);
                        assert_eq!(payload["leg"], "documents");
                    }
                    IngestRole::Reviewer if request.document_id.is_none() => {
                        saw_reviewer = true;
                        assert_eq!(payload["leg"], "judgments");
                        assert_ne!(request.system_prompt, CLAIM_REVIEW_PROMPT);
                        assert!(request.system_prompt.contains("judgments"));
                        assert!(
                            !schema_has_kind(&request.output_schema),
                            "a judgment revision carries no kind"
                        );
                    }
                    IngestRole::Reviewer => {
                        saw_reviewer = true;
                        assert_eq!(
                            request.output_schema,
                            *claim_review_schema(),
                            "the documents reviewer answers the decision schema"
                        );
                        assert_ne!(request.output_schema, *claim_schema());
                        assert!(
                            schema_has_kind(&request.output_schema),
                            "a claim revision may replace the kind"
                        );
                    }
                    IngestRole::Synthesis => {
                        saw_synthesis = true;
                        assert_eq!(payload["leg"], "judgments");
                        assert!(payload["batch_items"].is_array());
                    }
                }
                let reply: mindcore_runtime::ingest::RoleReply = public_reply(&request);
                ok(handle
                    .ingest_answer("run.public", &request.call_id, &reply)
                    .await);
            }
        }
    }
    let status = finished.expect("the public run finishes");
    assert_eq!(status.state, "completed");
    assert_eq!(status.settled_documents, 1);
    assert!(saw_extractor && saw_reviewer && saw_synthesis);

    let contributions = ok(handle.run_contributions("run.public").await);
    assert_eq!(contributions.run_id, "run.public");
    assert_eq!(contributions.memory_record_ids.len(), 1);
    let runs = ok(handle.list_ingest_runs().await);
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].run_id, "run.public");
    assert_eq!(runs[0].methodology, METHODOLOGY_VERSION);
    let view = ok(handle.ingest_status_view("run.public").await);
    assert_eq!(view.state, "completed");
}

#[tokio::test]
async fn invalid_access_without_a_quote_is_uncertain_on_reopen() {
    retry_invalid_access(json!([]), "at least one receipt quote").await;
}

#[tokio::test]
async fn invalid_access_with_an_absent_quote_is_uncertain_on_reopen() {
    retry_invalid_access(json!(["北坡结实一般。"]), "does not occur").await;
}

#[tokio::test]
async fn invalid_access_with_a_repeated_quote_is_uncertain_on_reopen() {
    retry_invalid_access(json!(["观测"]), "occurs more than once").await;
}

async fn retry_invalid_access(anchors: Value, reason: &str) {
    use mindcore_runtime::ingest::{
        DocumentProgressState::{Pending, Settled, Uncertain},
        IngestRole, IngestStep, ProductionStart, RoleReply, SourceDocumentInput,
    };

    let fixture = DriverFixture::open().await;
    let handle = fixture.handle().await;
    let sources = [PUBLIC_DOC, MEMO_DOC].map(|bytes| SourceDocumentInput {
        bytes: bytes.to_owned(),
        path: None,
    });
    let import = ok(handle.import_source_documents("batch.n4", &sources).await).result;
    ok(handle
        .start_production(&ProductionStart {
            run_id: RUN.to_owned(),
            import,
            source_note: None,
        })
        .await);
    let first = ok(handle.ingest_step(RUN).await);
    let IngestStep::Needs(access) = &first else {
        panic!("expected an access request");
    };
    assert_eq!(access.role, IngestRole::Access);
    let invalid = RoleReply::Output(json!({
        "access": "learned", "anchors": anchors, "date_quote": null,
    }));
    assert_eq!(
        refused(handle.ingest_answer(RUN, "wrong_call", &invalid).await).code,
        SpokeRejectCode::InvalidInput
    );
    let before = ok(handle.ingest_status_view(RUN).await);
    assert!(before.documents.iter().all(|doc| doc.state == Pending));
    assert_invalid(
        handle.ingest_answer(RUN, &access.call_id, &invalid).await,
        reason,
    );
    drop(handle);

    let handle = fixture.handle().await;
    let status = ok(handle.ingest_status_view(RUN).await);
    assert_eq!(status.settled_documents, 0);
    assert_eq!(status.documents[0].state, Uncertain);
    assert_eq!(status.documents[1].state, Pending);
    assert_eq!(ok(handle.ingest_step(RUN).await), first);
    let contributions = ok(handle.run_contributions(RUN).await);
    assert!(contributions.memory_record_ids.is_empty());
    assert!(contributions.knowledge_entry_ids.is_empty());

    let first_id = &access.call_id;
    let mut step = ok(handle
        .ingest_answer(RUN, first_id, &public_reply(access))
        .await);
    assert_eq!(
        refused(handle.ingest_answer(RUN, first_id, &invalid).await).code,
        SpokeRejectCode::IdempotencyConflict
    );
    let pending = ok(handle.ingest_status_view(RUN).await);
    assert_eq!(pending.documents[0].state, Pending);
    for role in [IngestRole::Extractor, IngestRole::Reviewer] {
        let IngestStep::Needs(request) = step else {
            panic!("expected {role:?}");
        };
        assert_eq!(request.role, role);
        step = ok(handle
            .ingest_answer(RUN, &request.call_id, &public_reply(&request))
            .await);
    }
    let IngestStep::Needs(second) = &step else {
        panic!("the second document is still pending");
    };
    assert_eq!(second.role, IngestRole::Access);
    let settled = ok(handle.run_contributions(RUN).await);
    assert_eq!(settled.memory_record_ids.len(), 1);
    let missing = RoleReply::Output(json!({
        "access": "learned", "anchors": [], "date_quote": null,
    }));
    assert_invalid(
        handle.ingest_answer(RUN, &second.call_id, &missing).await,
        "at least one receipt quote",
    );
    let status = ok(handle.ingest_status_view(RUN).await);
    assert_eq!(status.settled_documents, 1);
    assert_eq!(status.documents[0].state, Settled);
    assert_eq!(status.documents[1].state, Uncertain);
    assert_eq!(ok(handle.ingest_step(RUN).await), step);
    let finished = drive_public(&handle, RUN, memo_reply).await.expect("retry");
    assert_eq!(finished.settled_documents, 2);
    let final_ids = ok(handle.run_contributions(RUN).await);
    assert_eq!(final_ids.memory_record_ids, settled.memory_record_ids);
    assert_eq!(final_ids.knowledge_entry_ids.len(), 1);
}

/// The memo document: one knowledge claim whose date is written in its receipt quote.
const MEMO_DOC: &str = "# 备忘 · 11 月 28 日\n补给船 11 月 28 日到站。\n";

/// The scripted host for the memo document: a dated receipt and one knowledge claim.
fn memo_reply(
    request: &mindcore_runtime::ingest::RoleRequest,
) -> mindcore_runtime::ingest::RoleReply {
    use mindcore_runtime::ingest::{IngestRole, RoleReply};
    if request.role == IngestRole::Extractor {
        return RoleReply::Output(json!({ "claims": [{
            "family": "knowledge",
            "kind": "observation",
            "text": "补给船 11 月 28 日到站。",
            "as_of": "11 月 28 日",
            "facts": ["补给船 11 月 28 日到站。"],
            "prior": [],
        }] }));
    }
    if request.role == IngestRole::Access {
        return RoleReply::Output(json!({
            "access": "experienced",
            "anchors": ["补给船 11 月 28 日到站。"],
            "date_quote": "备忘 · 11 月 28 日",
        }));
    }
    public_reply(request)
}

/// The scripted host for the observation document: the same receipt, one knowledge claim.
fn knowledge_reply(
    request: &mindcore_runtime::ingest::RoleRequest,
) -> mindcore_runtime::ingest::RoleReply {
    use mindcore_runtime::ingest::{IngestRole, RoleReply};
    if request.role == IngestRole::Extractor {
        return RoleReply::Output(json!({ "claims": [{
            "family": "knowledge",
            "kind": "observation",
            "text": "华山松结实良好。",
            "as_of": "10 月 22 日",
            "facts": ["观测：华山松结实良好。"],
            "prior": [],
        }] }));
    }
    public_reply(request)
}

/// Drive one public run, answering every call from `reply`; a refusal the run raises answers `Err`.
async fn drive_public(
    handle: &mindcore_runtime::Mind,
    run_id: &str,
    mut reply: impl FnMut(&mindcore_runtime::ingest::RoleRequest) -> mindcore_runtime::ingest::RoleReply,
) -> Result<mindcore_runtime::ingest::IngestStatusView, SpokeReject> {
    use mindcore_runtime::ingest::IngestStep;
    for _ in 0..40 {
        match handle.ingest_step(run_id).await {
            SpokeResult::Reject(reject) => return Err(reject),
            SpokeResult::Ok(IngestStep::Finished(status)) => return Ok(status),
            SpokeResult::Ok(IngestStep::Needs(request)) => {
                let reply = reply(&request);
                if let SpokeResult::Reject(reject) =
                    handle.ingest_answer(run_id, &request.call_id, &reply).await
                {
                    return Err(reject);
                }
            }
        }
    }
    panic!("the public run did not finish inside the scripted bound");
}

impl DriverFixture {
    /// A second authorized caller of this Mind: its grant copies the owner's capabilities.
    async fn peer(&self, peer: &str) -> mindcore_runtime::Mind {
        let mut lease = self
            .store
            .connection()
            .acquire()
            .await
            .expect("the authority connection");
        sqlx::query(
            "INSERT INTO memory_grants \
             (grant_id, space_id, subject_id, principal_id, capabilities_json, \
              context_ids_json, shared_access, expires_at, revoked_at, revision, created_at) \
             SELECT ?, space_id, subject_id, ?, capabilities_json, context_ids_json, \
                    shared_access, expires_at, revoked_at, revision, created_at \
             FROM memory_grants WHERE space_id = ? AND principal_id = ?",
        )
        .bind(format!("grt_{peer}"))
        .bind(peer)
        .bind(&self.mind)
        .bind(REQUESTER)
        .execute(&mut *lease)
        .await
        .expect("the peer's grant");
        drop(lease);
        let principal: Principal = serde_json::from_value(json!({
            "principal_id": peer,
            "extensions": {"mindcore": {"tenant": TENANT}},
        }))
        .expect("the peer principal");
        ok(mindcore_runtime::Mind::open_authenticated(
            &self.store,
            principal,
            &self.mind,
            &self.repos,
        )
        .await)
        .with_journal_publisher(mindcore_runtime::journal_dir(self.journal.clone()))
    }
}

const PEER: &str = "caller_peer";

#[tokio::test]
async fn a_prior_receipt_date_resolves_for_another_writer_after_a_later_none_decision() {
    cite_prior_receipt(false).await;
}

#[tokio::test]
async fn a_prior_receipt_still_dates_a_judgment_when_this_run_rates_the_same_pin_none() {
    cite_prior_receipt(true).await;
}

async fn cite_prior_receipt(reselect: bool) {
    use mindcore_runtime::ingest::{
        source_identity, DocumentProgressState, IngestRole, ProductionPinsStart, ProductionStart,
        RoleReply, SourceDocumentInput, SourcePin,
    };
    let fixture = DriverFixture::open().await;
    let owner = fixture.handle().await;
    let peer = fixture.peer(PEER).await;

    // Another writer decides the observation document and judges the fact it settled.
    let peer_import = ok(peer
        .import_source_documents(
            "batch.peer",
            &[SourceDocumentInput {
                bytes: PUBLIC_DOC.to_owned(),
                path: None,
            }],
        )
        .await)
    .result;
    ok(peer
        .start_production(&ProductionStart {
            run_id: "run.peer".to_owned(),
            import: peer_import,
            source_note: None,
        })
        .await);
    let mut cited = None;
    let status = drive_public(&peer, "run.peer", |request| {
        if request.role != IngestRole::Synthesis {
            return knowledge_reply(request);
        }
        let payload: Value = serde_json::from_str(&request.payload).expect("a JSON payload");
        let id = payload["batch_items"][0]["id"]
            .as_str()
            .expect("the peer settled one item");
        cited = Some(id.to_owned());
        RoleReply::Output(json!({ "judgments": [{
            "target": "stands",
            "statement": "华山松结实良好。",
            "as_of": "10 月 22 日",
            "supersedes": null,
            "evidence": [id],
        }] }))
    })
    .await
    .expect("the peer's run completes");
    assert_eq!(status.state, "completed");
    let cited = cited.expect("the peer judged its settled item");

    // The owner rates the same version `none` on a later run: the dated receipt of the earlier
    // run, taken by another writer, must survive both facts.
    let identity = source_identity(PUBLIC_DOC);
    let prior = SourcePin {
        entry_id: identity.entry_id,
        version: 1,
        digest: identity.digest,
    };
    let none = RoleReply::Output(json!({
        "access": "none",
        "anchors": [],
        "date_quote": null,
    }));
    ok(owner
        .start_production_pins(&ProductionPinsStart {
            run_id: "run.none".to_owned(),
            sources: vec![prior.clone()],
            source_note: None,
        })
        .await);
    let status = drive_public(&owner, "run.none", |request| {
        if request.document_id.is_some() {
            assert_eq!(request.role, IngestRole::Access);
            return none.clone();
        }
        public_reply(request)
    })
    .await
    .expect("the none run completes");
    assert_eq!(status.state, "completed");

    // A later run of the owner's cites the peer's item on its receipt date alone: the date is
    // written in the receipt quote and nowhere in the cited fact.
    let memo_import = ok(owner
        .import_source_documents(
            "batch.cite",
            &[SourceDocumentInput {
                bytes: MEMO_DOC.to_owned(),
                path: None,
            }],
        )
        .await)
    .result;
    if reselect {
        let memo = &memo_import.documents[0];
        ok(owner
            .start_production_pins(&ProductionPinsStart {
                run_id: "run.cite".to_owned(),
                sources: vec![
                    prior.clone(),
                    SourcePin {
                        entry_id: memo.entry_id.clone(),
                        version: memo.version,
                        digest: memo.digest.clone(),
                    },
                ],
                source_note: None,
            })
            .await);
    } else {
        ok(owner
            .start_production(&ProductionStart {
                run_id: "run.cite".to_owned(),
                import: memo_import,
                source_note: None,
            })
            .await);
    }
    let status = drive_public(&owner, "run.cite", |request| {
        if request.document_id.as_deref() == Some(prior.entry_id.as_str()) {
            assert_eq!(
                request.role,
                IngestRole::Access,
                "none permits no extraction"
            );
            return none.clone();
        }
        if request.role != IngestRole::Synthesis {
            return memo_reply(request);
        }
        let payload: Value = serde_json::from_str(&request.payload).expect("a JSON payload");
        assert_eq!(payload["current_judgments"][0]["evidence"], json!([cited]));
        assert_eq!(payload["batch_items"].as_array().expect("items").len(), 1);
        assert_eq!(
            payload["batch_items"][0]["facts"][0]["document_date"],
            "备忘 · 11 月 28 日"
        );
        let fresh = payload["batch_items"][0]["id"]
            .as_str()
            .expect("the run settled one item");
        RoleReply::Output(json!({ "judgments": [{
            "target": "supply",
            "statement": "补给船在封冻前到站。",
            "as_of": "10 月 22 日",
            "supersedes": null,
            "evidence": [fresh, cited],
        }] }))
    })
    .await
    .expect("the citing run completes");
    assert_eq!(status.state, "completed");
    if reselect {
        let old = &status.documents[0];
        assert_eq!(old.document_id, prior.entry_id);
        assert_eq!(old.version, prior.version);
        assert_eq!(old.state, DocumentProgressState::NothingToInfer);
        assert_eq!(status.settled_documents, 1);
    }
    let contributions = ok(owner.run_contributions("run.cite").await);
    assert_eq!(
        contributions.cognition_append_seqs.len(),
        1,
        "the dated judgment settled"
    );
}

#[tokio::test]
async fn a_replaced_settled_anchor_refuses_the_run_instead_of_citing_it() {
    use mindcore_runtime::ingest::{IngestRole, ProductionStart, SourceDocumentInput};
    let fixture = DriverFixture::open().await;
    let owner = fixture.handle().await;

    // The owner settles a knowledge fact and judges it, so a current judgment cites it.
    let first_import = ok(owner
        .import_source_documents(
            "batch.anchor",
            &[SourceDocumentInput {
                bytes: PUBLIC_DOC.to_owned(),
                path: None,
            }],
        )
        .await)
    .result;
    ok(owner
        .start_production(&ProductionStart {
            run_id: "run.anchor".to_owned(),
            import: first_import,
            source_note: None,
        })
        .await);
    let mut settled = None;
    let status = drive_public(&owner, "run.anchor", |request| {
        use mindcore_runtime::ingest::RoleReply;
        if request.role != IngestRole::Synthesis {
            return knowledge_reply(request);
        }
        let payload: Value = serde_json::from_str(&request.payload).expect("a JSON payload");
        let id = payload["batch_items"][0]["id"]
            .as_str()
            .expect("the owner settled one item");
        settled = Some(id.to_owned());
        RoleReply::Output(json!({ "judgments": [{
            "target": "stands",
            "statement": "华山松结实良好。",
            "as_of": "10 月 22 日",
            "supersedes": null,
            "evidence": [id],
        }] }))
    })
    .await
    .expect("the settling run completes");
    assert_eq!(status.state, "completed");
    let settled = settled.expect("the owner judged its settled item");

    // An authorized writer keeps the entry's summary and replaces its source anchor with the
    // document's receipt quote and a later date: the same text now names other evidence.
    let mut entry = ok(owner.knowledge_get(&settled, None).await);
    let anchor = entry
        .source_anchor
        .take()
        .expect("the entry carries an anchor");
    let mut anchor = serde_json::to_value(&anchor).expect("the anchor prints");
    let quote = PUBLIC_DOC
        .find("观测记录 · 10 月 22 日")
        .expect("the quote occurs");
    let span = &mut anchor["extensions"]["mindcore"]["quote_span"];
    span["as_of"] = json!("11 月 28 日");
    span["facts"][0]["byteStart"] = json!(quote);
    span["facts"][0]["byteEnd"] = json!(quote + "观测记录 · 10 月 22 日".len());
    let revision = entry.revision;
    entry.source_anchor = Some(serde_json::from_value(anchor).expect("the anchor reads back"));
    ok(owner.knowledge_put(entry, revision, "tamper.anchor").await);

    // A later run whose current judgment cites the substituted artifact refuses, rather than
    // reading the replaced anchor as prior evidence.
    let second_import = ok(owner
        .import_source_documents(
            "batch.replaced",
            &[SourceDocumentInput {
                bytes: MEMO_DOC.to_owned(),
                path: None,
            }],
        )
        .await)
    .result;
    ok(owner
        .start_production(&ProductionStart {
            run_id: "run.replaced".to_owned(),
            import: second_import,
            source_note: None,
        })
        .await);
    let refusal = drive_public(&owner, "run.replaced", memo_reply)
        .await
        .expect_err("a substituted anchor is not prior evidence");
    assert_eq!(refusal.code, SpokeRejectCode::InternalError, "{refusal:?}");
    assert!(
        refusal.message.contains(&settled),
        "{} names the artifact it cannot read back",
        refusal.message
    );
}
