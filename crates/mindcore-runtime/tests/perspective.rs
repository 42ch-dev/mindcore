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

use mindcore_runtime::ingest::perspective::{
    access_payload, access_schema, access_window, is_supported, journaled_access, record_access,
    validate_access_output, AccessDecision, Perspective, ACCESS_WINDOW_BYTES, MAX_RECEIPT_ANCHORS,
    METHODOLOGY_VERSION,
};
use mindcore_runtime::minds::ProfileInput;
use mindcore_sqlite::ingest::{
    self, access_checkpoints, IngestChunk, RunKey, StartOutcome, PERSPECTIVE_METHODOLOGY_VERSION,
    STATE_DECLARED,
};
use mindcore_sqlite::{ConnectionHandle, TenantAuthorities, TenantDb};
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
