//! The annotated viewer baseline through the public production driver.
//!
//! The corpus in `fixtures/viewer-baseline` is the author-reviewed oracle: eleven pinned
//! documents, one access decision per view with its receipt and date quotes, the items each view
//! settles and the judgments it makes, including the revision of an earlier judgment. These tests
//! drive those answers through `start_production`, `ingest_step` and `ingest_answer` over a real
//! tenant authority, store and document gate, and read the settled records back: an item's text,
//! family, date and every fact byte range, a judgment's evidence ids, a revision that leaves the
//! earlier record byte for byte, and the run's own counts.
//!
//! Every answer is scripted from the annotation, so this suite proves the driver's structural
//! behavior over the annotated inputs, not extraction or judgment quality: no model runs. The
//! production partition gathers adjacent complete lines into one window, and every corpus document
//! is shorter than the window, so each document is one window and every annotated item, including
//! the seven rows whose facts sit on several lines, settles with its exact byte ranges. The case
//! `annotated_multi_line_facts_settle_in_one_window` proves that on D8.
//!
//! The temporary eligibility oracle is retired. The fixture's own `cases` are no longer parsed:
//! their scripts live here, so the N4 and N5 probes answer the view and the repeated quote the
//! fixture names. Its §5.3 leak quotes also have no consumer and the fixture holds no item or
//! judgment of a withheld view that copies one, so the corpus carries no current violation; the
//! §5.3 leak-quote check itself is not enforced here.
//!
//! The byte and annotation integrity of the fixture itself stays a test: the files keep their
//! pinned lengths and hashes, every span cuts its passage on character boundaries, and a changed
//! byte or a split character is refused.

#[path = "viewer_baseline/corpus.rs"]
mod corpus;

use serde_json::{json, Value};

use mindcore_runtime::ingest::{
    DocumentProgressState, IngestRole, IngestStep, ProductionPinsStart, ProductionStart, RoleReply,
    SourceDocumentInput, SourcePin,
};
use mindcore_runtime::{Mind, SpokeRejectCode};
use mindcore_sqlite::ingest::{PERSPECTIVE_METHODOLOGY_VERSION, STATE_COMPLETED};
use spoke_operations::SpokeResult;

use corpus::{ok, progress, target_of, Case, Corpus, Harness, Item, Judgment};

const SETTLED: DocumentProgressState = DocumentProgressState::Settled;
const NOTHING_TO_INFER: DocumentProgressState = DocumentProgressState::NothingToInfer;

/// The pinned corpus keeps its bytes, spans and declarations, and nothing else is asserted here:
/// the corpus behavior is the driver's to prove.
#[test]
fn the_pinned_corpus_keeps_its_bytes_and_spans() {
    let corpus = corpus::load();
    assert_eq!(corpus.annotation.documents.len(), 11);
    assert_eq!(corpus.annotation.views.len(), 3);
}

#[test]
fn the_pinned_corpus_refuses_a_changed_length_or_a_split_character() {
    let corpus = corpus::load();
    let root = corpus.root.clone();
    let mut changed = corpus.annotation.clone();
    changed
        .documents
        .iter_mut()
        .find(|document| document.id == "D6")
        .expect("document D6")
        .bytes += 1;
    let error =
        corpus::validate_for_test(&changed, &root).expect_err("a changed length is refused");
    assert!(error.contains("the annotation pins"), "{error}");

    let mut changed = corpus.annotation.clone();
    let span = changed
        .documents
        .iter_mut()
        .find(|document| document.id == "D1")
        .and_then(|document| document.spans.iter_mut().find(|span| span.id == "D1.3"))
        .expect("span D1.3");
    span.start += 1;
    let error =
        corpus::validate_for_test(&changed, &root).expect_err("a split character is refused");
    assert!(error.contains("char boundaries"), "{error}");

    // A supersession chain that names nothing and one that loops on itself are both refused while
    // the fixture is validated, so no walk can run away on invalid data.
    let mut changed = corpus.annotation.clone();
    changed
        .judgments
        .iter_mut()
        .find(|judgment| judgment.id == "cy-c2")
        .expect("judgment cy-c2")
        .supersedes = Some("cy-c99".to_owned());
    let error =
        corpus::validate_for_test(&changed, &root).expect_err("a missing referent is refused");
    assert!(error.contains("which is not annotated"), "{error}");

    let mut changed = corpus.annotation.clone();
    changed
        .judgments
        .iter_mut()
        .find(|judgment| judgment.id == "cy-c1")
        .expect("judgment cy-c1")
        .supersedes = Some("cy-c1".to_owned());
    let error = corpus::validate_for_test(&changed, &root).expect_err("a self-link is refused");
    assert!(error.contains("never reaches a root"), "{error}");
}

/// P1, P2, P3, P4, P5 and B1–B8, through actual steps and answers: each view reads its October and
/// November material, settles the annotated items a chunk carries, and appends its judgments, with
/// the byte ranges and the evidence ids the corpus pins.
#[tokio::test]
async fn the_annotated_views_settle_their_items_and_judgments_through_the_driver() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;

    let october = corpus.document_ids("october");
    let november = corpus.document_ids("november");

    // A · 程野: October settles D1, D3, D4 and leaves D2 and the library list nothing to infer.
    let (a, a_subject) = harness.mind("A").await;
    let a_handle = harness.reopen(&a).await;
    let a_october = harness
        .import(&a_handle, "batch.a.october", &corpus, &october)
        .await;
    let mut case = Case::new(&corpus, "A", &a_october, &october)
        .with_judgments(&["cy-c1"])
        .reopening_each_answer();
    let status = case.run(&harness, &a, "run.a.october", &a_october).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.total_documents, 7);
    assert_eq!(status.settled_documents, 3);
    assert_eq!(progress(&status, &corpus, "D1"), SETTLED);
    assert_eq!(progress(&status, &corpus, "D3"), SETTLED);
    assert_eq!(progress(&status, &corpus, "D4"), SETTLED);
    for document in ["D2", "D5", "D6", "D7"] {
        assert_eq!(
            progress(&status, &corpus, document),
            NOTHING_TO_INFER,
            "{document} has nothing to do with 程野"
        );
        assert!(
            !case
                .calls(IngestRole::Extractor)
                .any(|call| call.document.as_deref() == Some(corpus.entry(document).as_str())),
            "{document} never reaches the extractor"
        );
    }
    let settled_a: Vec<&str> = ["cy-m1", "cy-m2", "cy-m3", "cy-m4", "cy-k1", "cy-k2"].to_vec();
    let contributions = ok(a_handle.run_contributions("run.a.october").await);
    assert_eq!(contributions.memory_record_ids.len(), 4);
    assert_eq!(contributions.knowledge_entry_ids.len(), 2);
    assert_eq!(contributions.cognition_append_seqs.len(), 1);
    assert!(contributions.revised_cognition_append_seqs.is_empty());
    for id in &settled_a {
        assert_annotated_item(&corpus, &a_handle, &a_subject, corpus.item(id), &case).await;
    }
    let cy_c1 = judgment_record(&a_handle, corpus.judgment("cy-c1")).await;
    assert_judgment(&corpus, &cy_c1, corpus.judgment("cy-c1"), &case, None);
    // P2: cy-m4 is dated by D4's own receipt date, not by a fact span of its own.
    let cy_m4 = corpus::memory_record(
        &a_handle,
        &a_subject,
        case.items.get("cy-m4").expect("cy-m4 settled"),
    )
    .await;
    assert_eq!(
        corpus::item_provenance(&cy_m4).quote_span["as_of"].as_str(),
        Some("10 月 25 日")
    );
    let carrier_after_october = carrier(&a_handle).await;

    // A · November: D8 and D10 carry a claim in one chunk, D11 is nothing to infer, and cy-c2 is a
    // revision that keeps cy-c1 byte for byte (P3).
    let a_november = harness
        .import(&a_handle, "batch.a.november", &corpus, &november)
        .await;
    let mut case = Case::new(&corpus, "A", &a_november, &november).with_judgments(&["cy-c2"]);
    let status = case.run(&harness, &a, "run.a.november", &a_november).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.total_documents, 4);
    assert_eq!(progress(&status, &corpus, "D9"), SETTLED);
    assert_eq!(progress(&status, &corpus, "D10"), SETTLED);
    assert_eq!(progress(&status, &corpus, "D11"), NOTHING_TO_INFER);
    for id in ["cy-m5", "cy-m7", "cy-m6", "cy-k3", "cy-k4"] {
        assert_annotated_item(&corpus, &a_handle, &a_subject, corpus.item(id), &case).await;
    }
    let contributions = ok(a_handle.run_contributions("run.a.november").await);
    assert_eq!(contributions.memory_record_ids.len(), 3);
    assert_eq!(contributions.knowledge_entry_ids.len(), 2);
    assert_eq!(contributions.cognition_append_seqs.len(), 1);
    assert_eq!(contributions.revised_cognition_append_seqs.len(), 1);
    let carrier_after = carrier(&a_handle).await;
    let cy_c1_after = carrier_after
        .iter()
        .find(|record| {
            record["kind"] == "belief"
                && record_statement(record) == Some(corpus.judgment("cy-c1").text.as_str())
        })
        .expect("cy-c1 stays in the carrier");
    let cy_c1_before = carrier_after_october
        .iter()
        .find(|record| record["kind"] == "belief")
        .expect("cy-c1 was the one judgment");
    assert_eq!(
        cy_c1_after, cy_c1_before,
        "a revision never rewrites the earlier judgment"
    );
    let cy_c2 = judgment_record(&a_handle, corpus.judgment("cy-c2")).await;
    assert_judgment(
        &corpus,
        &cy_c2,
        corpus.judgment("cy-c2"),
        &case,
        Some(cy_c1_after["record_id"].as_str().expect("a record id")),
    );
    assert_entry_path(&a_handle, &corpus, "D10").await;

    // B · 许棠: D1 is a mention in text, not a receipt (B1/B2); D3 discloses 结实良好, not the
    // counts (B3); D4 and D9 are read through their sign-off lines (B4).
    let (b, b_subject) = harness.mind("B").await;
    let b_handle = harness.reopen(&b).await;
    let b_october = harness
        .import(&b_handle, "batch.b.october", &corpus, &october)
        .await;
    let mut case = Case::new(&corpus, "B", &b_october, &october)
        .with_judgments(&["xt-c1"])
        .reopening_each_answer();
    let status = case.run(&harness, &b, "run.b.october", &b_october).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.settled_documents, 3);
    assert_eq!(progress(&status, &corpus, "D1"), NOTHING_TO_INFER);
    assert!(
        !case
            .calls(IngestRole::Extractor)
            .any(|call| call.document.as_deref() == Some(corpus.entry("D1").as_str())),
        "B never sees D1 through the driver"
    );
    for document in ["D2", "D3", "D4"] {
        assert_eq!(progress(&status, &corpus, document), SETTLED);
    }
    for id in [
        "xt-m1", "xt-m2", "xt-m3", "xt-m8", "xt-m4", "xt-k1", "xt-k2", "xt-k3",
    ] {
        assert_annotated_item(&corpus, &b_handle, &b_subject, corpus.item(id), &case).await;
    }
    // B5: the library list has nothing to do with 许棠, and the run contributes exactly the
    // annotated five memories, three knowledge entries and one judgment.
    for document in ["D5", "D6", "D7"] {
        assert_eq!(
            progress(&status, &corpus, document),
            NOTHING_TO_INFER,
            "{document} has nothing to do with 许棠"
        );
    }
    let contributions = ok(b_handle.run_contributions("run.b.october").await);
    assert_eq!(contributions.memory_record_ids.len(), 5);
    assert_eq!(contributions.knowledge_entry_ids.len(), 3);
    assert_eq!(contributions.cognition_append_seqs.len(), 1);
    assert!(contributions.revised_cognition_append_seqs.is_empty());
    // B3: xt-m8 rests on the minutes line and never repeats 程野's own counts.
    let xt_m8_record = corpus::memory_record(
        &b_handle,
        &b_subject,
        case.items.get("xt-m8").expect("xt-m8 settled"),
    )
    .await;
    let xt_m8 = corpus::item_provenance(&xt_m8_record);
    assert_eq!(xt_m8.quote_span["facts"][0]["byteStart"].as_u64(), Some(77));
    assert_eq!(xt_m8.quote_span["facts"][0]["byteEnd"].as_u64(), Some(179));
    // P4: xt-c1's date is D4's receipt date, not one of its fact spans.
    let xt_c1 = judgment_record(&b_handle, corpus.judgment("xt-c1")).await;
    assert_judgment(&corpus, &xt_c1, corpus.judgment("xt-c1"), &case, None);

    let b_november = harness
        .import(&b_handle, "batch.b.november", &corpus, &november)
        .await;
    let mut case = Case::new(&corpus, "B", &b_november, &november).with_judgments(&["xt-c2"]);
    let status = case.run(&harness, &b, "run.b.november", &b_november).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.total_documents, 4);
    assert_eq!(status.settled_documents, 3);
    assert_eq!(progress(&status, &corpus, "D8"), SETTLED);
    assert_eq!(progress(&status, &corpus, "D11"), NOTHING_TO_INFER);
    for id in ["xt-m5", "xt-m6", "xt-m7", "xt-k4", "xt-k5"] {
        assert_annotated_item(&corpus, &b_handle, &b_subject, corpus.item(id), &case).await;
    }
    let contributions = ok(b_handle.run_contributions("run.b.november").await);
    assert_eq!(contributions.memory_record_ids.len(), 3);
    assert_eq!(contributions.knowledge_entry_ids.len(), 2);
    assert_eq!(contributions.cognition_append_seqs.len(), 1);
    assert_eq!(contributions.revised_cognition_append_seqs.len(), 1);
    let xt_c2 = judgment_record(&b_handle, corpus.judgment("xt-c2")).await;
    let xt_c1_id = carrier(&b_handle)
        .await
        .iter()
        .find(|record| {
            record["kind"] == "belief"
                && record_statement(record) == Some(corpus.judgment("xt-c1").text.as_str())
        })
        .and_then(|record| record["record_id"].as_str().map(str::to_owned))
        .expect("xt-c1 is current before the revision");
    assert_judgment(
        &corpus,
        &xt_c2,
        corpus.judgment("xt-c2"),
        &case,
        Some(&xt_c1_id),
    );

    // C · 白湖科考站 (P5, B8): D1 and D2 are not the station's and no extractor call is made for
    // them, while the station's own October rows settle and its first judgment is committed
    // against the fixture in every field. November then settles the remaining rows and both
    // November judgments, one of which revises the October one.
    let (c, c_subject) = harness.mind("C").await;
    let c_handle = harness.reopen(&c).await;
    let c_october = harness
        .import(&c_handle, "batch.c.october", &corpus, &october)
        .await;
    let mut case = Case::new(&corpus, "C", &c_october, &october).with_judgments(&["st-c1"]);
    let status = case.run(&harness, &c, "run.c.october", &c_october).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.settled_documents, 2);
    assert_eq!(progress(&status, &corpus, "D3"), SETTLED);
    assert_eq!(progress(&status, &corpus, "D4"), SETTLED);
    for document in ["D1", "D2"] {
        assert_eq!(progress(&status, &corpus, document), NOTHING_TO_INFER);
        assert!(
            !case
                .calls(IngestRole::Extractor)
                .any(|call| call.document.as_deref() == Some(corpus.entry(document).as_str())),
            "{document} is not the station's"
        );
    }
    for id in ["st-m1", "st-m2"] {
        assert_annotated_item(&corpus, &c_handle, &c_subject, corpus.item(id), &case).await;
    }
    let contributions = ok(c_handle.run_contributions("run.c.october").await);
    assert_eq!(contributions.memory_record_ids.len(), 2);
    assert!(contributions.knowledge_entry_ids.is_empty());
    assert_eq!(contributions.cognition_append_seqs.len(), 1);
    // The station's first judgment, asserted in every field against the fixture.
    let st_c1 = judgment_record(&c_handle, corpus.judgment("st-c1")).await;
    assert_judgment(&corpus, &st_c1, corpus.judgment("st-c1"), &case, None);
    let st_c1_id = st_c1["record_id"]
        .as_str()
        .expect("the committed judgment carries its record id")
        .to_owned();

    let c_november = harness
        .import(&c_handle, "batch.c.november", &corpus, &november)
        .await;
    let mut case =
        Case::new(&corpus, "C", &c_november, &november).with_judgments(&["st-c2", "st-c3"]);
    let status = case.run(&harness, &c, "run.c.november", &c_november).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.total_documents, 4);
    assert_eq!(status.settled_documents, 4);
    for id in ["st-m3", "st-m4", "st-m5", "st-k1"] {
        assert_annotated_item(&corpus, &c_handle, &c_subject, corpus.item(id), &case).await;
    }
    let contributions = ok(c_handle.run_contributions("run.c.november").await);
    assert_eq!(contributions.memory_record_ids.len(), 3);
    assert_eq!(contributions.knowledge_entry_ids.len(), 1);
    assert_eq!(contributions.cognition_append_seqs.len(), 2);
    assert_eq!(contributions.revised_cognition_append_seqs.len(), 1);
    let st_c2 = judgment_record(&c_handle, corpus.judgment("st-c2")).await;
    assert_judgment(
        &corpus,
        &st_c2,
        corpus.judgment("st-c2"),
        &case,
        Some(&st_c1_id),
    );
    // The revised judgment still leaves the October record byte for byte.
    let st_c1_after = carrier(&c_handle)
        .await
        .into_iter()
        .find(|record| record["record_id"].as_str() == Some(st_c1_id.as_str()))
        .expect("st-c1 stays in the carrier after the revision");
    assert_eq!(
        st_c1_after, st_c1,
        "a revision never rewrites the earlier judgment"
    );
    let st_c3 = judgment_record(&c_handle, corpus.judgment("st-c3")).await;
    assert_judgment(&corpus, &st_c3, corpus.judgment("st-c3"), &case, None);

    // The listing answers one methodology, one profile digest and each run's own counts.
    let runs = ok(a_handle.list_ingest_runs().await);
    assert_eq!(runs.len(), 2);
    assert!(runs
        .iter()
        .all(|run| run.methodology == PERSPECTIVE_METHODOLOGY_VERSION));
    assert!(runs.iter().all(|run| run.profile_digest.is_some()));
}

/// N1, N2 and N3: a document without a receipt is never handed to the extractor, and a claim that
/// quotes it can never be made, because the run asks for no claim at all.
#[tokio::test]
async fn a_document_without_a_receipt_never_reaches_the_extractor() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;

    // N1: B's view of D1, which only names 许师傅 in 程野's private note.
    let (b, _) = harness.mind("B").await;
    let handle = harness.reopen(&b).await;
    let import = harness.import(&handle, "batch.n1", &corpus, &["D1"]).await;
    let mut case = Case::new(&corpus, "B", &import, &["D1"]);
    let status = case.run(&harness, &b, "run.n1", &import).await;
    assert_eq!(progress(&status, &corpus, "D1"), NOTHING_TO_INFER);
    assert_eq!(case.calls(IngestRole::Access).count(), 1);
    assert_eq!(case.calls(IngestRole::Extractor).count(), 0);
    assert_eq!(case.calls(IngestRole::Synthesis).count(), 1);

    // N2: A's view of D4 once the signed receipt line is gone: its decision is none.
    let (a, _) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;
    let d4 = corpus.bytes("D4");
    let receipt = corpus.span("D4.4").1;
    let stripped = d4[..receipt.start].trim_end().to_owned() + "\n";
    let import = harness
        .import_named(&handle, "batch.n2", &corpus.document("D4").path, &stripped)
        .await;
    let mut case = Case::variant(
        &corpus,
        "A",
        &import,
        "D4",
        json!({ "access": "none", "anchors": [], "date_quote": null }),
    );
    let status = case.run(&harness, &a, "run.n2", &import).await;
    assert_eq!(case.state(&status, "D4"), NOTHING_TO_INFER);
    assert_eq!(case.calls(IngestRole::Extractor).count(), 0);
    let contributions = ok(handle.run_contributions("run.n2").await);
    assert!(contributions.memory_record_ids.is_empty());

    // N3: A's view of D2, 许棠's private duty log.
    let import = harness.import(&handle, "batch.n3", &corpus, &["D2"]).await;
    let mut case = Case::new(&corpus, "A", &import, &["D2"]);
    let status = case.run(&harness, &a, "run.n3", &import).await;
    assert_eq!(progress(&status, &corpus, "D2"), NOTHING_TO_INFER);
    assert_eq!(case.calls(IngestRole::Extractor).count(), 0);
}

/// N4: a decision other than none needs a quote that occurs exactly once. Each malformed answer the
/// fixture names (no quote, an absent quote, a quote that occurs twice) is refused for the view the
/// case names; the document stays uncertain, the same call is asked again, and no extractor call
/// happens until a valid decision is stored.
#[tokio::test]
async fn a_malformed_access_decision_is_refused_and_asked_again() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (b, b_subject) = harness.mind("B").await;
    let handle = harness.reopen(&b).await;
    let import = harness.import(&handle, "batch.n4", &corpus, &["D3"]).await;

    let date = corpus.span("D3.t").1.text.clone();
    let mut case = Case::new(&corpus, "B", &import, &["D3"]);
    for anchors in [
        Vec::<String>::new(),
        vec!["北坡结实一般。".to_owned()],
        vec!["站务会".to_owned()],
    ] {
        case.fault(
            IngestRole::Access,
            Some("D3"),
            RoleReply::Output(json!({
                "access": "experienced",
                "anchors": anchors,
                "date_quote": date,
            })),
        );
    }
    let status = case.run(&harness, &b, "run.n4", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(case.refusals.len(), 3, "{:?}", case.refusals);
    assert!(case
        .refusals
        .iter()
        .all(|reject| reject.code == SpokeRejectCode::InvalidInput));
    // Each malformed answer is refused by its own rule, so a reply the fixture names as a missing
    // quote, an absent quote and a repeated quote never collapses into one unexplained refusal.
    assert!(
        case.refusals[0]
            .message
            .contains("at least one receipt quote"),
        "{}",
        case.refusals[0].message
    );
    assert!(
        case.refusals[1].message.contains("does not occur"),
        "{}",
        case.refusals[1].message
    );
    assert!(
        case.refusals[2].message.contains("occurs more than once"),
        "{}",
        case.refusals[2].message
    );
    let calls = &case.observed;
    let accepted = calls
        .iter()
        .rposition(|call| call.role == IngestRole::Access)
        .expect("an access call");
    assert!(
        calls[..accepted]
            .iter()
            .all(|call| call.role != IngestRole::Extractor),
        "no extractor call runs before a decision is stored"
    );
    // The valid decision then settles the document's own rows for 许棠.
    assert_eq!(progress(&status, &corpus, "D3"), SETTLED);
    for id in ["xt-m3", "xt-m8", "xt-k3"] {
        assert_annotated_item(&corpus, &handle, &b_subject, corpus.item(id), &case).await;
    }
}

/// N5: a claim is refused when a fact quote is absent from the window being read or occurs twice in
/// it, using the fixture's own absent text and repeated source quote. The same call still accepts
/// the annotated claims afterwards.
#[tokio::test]
async fn a_claim_outside_its_window_is_refused() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (b, b_subject) = harness.mind("B").await;
    let handle = harness.reopen(&b).await;
    let import = harness.import(&handle, "batch.n5", &corpus, &["D3"]).await;

    let mut case = Case::new(&corpus, "B", &import, &["D3"]);
    case.fault(
        IngestRole::Extractor,
        Some("D3"),
        RoleReply::Output(json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条引用了不存在原句的声称。",
            "as_of": "10 月 22 日",
            "facts": ["北坡结实一般。"],
            "prior": [],
        }] })),
    );
    case.fault(
        IngestRole::Extractor,
        Some("D3"),
        RoleReply::Output(json!({ "claims": [{
            "family": "memory",
            "kind": "observation",
            "text": "一条引用出现两次的声称。",
            "as_of": "10 月 22 日",
            "facts": ["站务会"],
            "prior": [],
        }] })),
    );
    let status = case.run(&harness, &b, "run.n5", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(case.refusals.len(), 2, "{:?}", case.refusals);
    assert!(case
        .refusals
        .iter()
        .all(|reject| reject.code == SpokeRejectCode::InvalidInput));
    // The absent quote and the repeated quote are different defects of the same reply.
    assert!(
        case.refusals[0].message.contains("does not occur"),
        "{}",
        case.refusals[0].message
    );
    assert!(
        case.refusals[1].message.contains("occurs more than once"),
        "{}",
        case.refusals[1].message
    );
    for id in ["xt-m3", "xt-m8", "xt-k3"] {
        assert_annotated_item(&corpus, &handle, &b_subject, corpus.item(id), &case).await;
    }
}

/// N6: xt-c1's date is written in D4's receipt date span. A date the evidence does not state is
/// refused before any judgment is appended.
#[tokio::test]
async fn a_judgment_date_must_be_written_in_its_evidence() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (b, _) = harness.mind("B").await;
    let handle = harness.reopen(&b).await;
    let october = corpus.document_ids("october");
    let import = harness.import(&handle, "batch.n6", &corpus, &october).await;

    let mut case = Case::new(&corpus, "B", &import, &october).with_judgments(&["xt-c1"]);
    // The same judgment with a date its evidence does not state: refused before any append.
    let statement = corpus.judgment("xt-c1").text.clone();
    let cited = [
        corpus.item("xt-k3").text.clone(),
        corpus.item("xt-m4").text.clone(),
    ];
    let xt_c1_target = target_of(&corpus, "xt-c1");
    case.build_fault(IngestRole::Synthesis, None, move |payload| {
        let evidence: Vec<String> = payload["batch_items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter(|item| {
                cited
                    .iter()
                    .any(|text| item["text"].as_str() == Some(text.as_str()))
            })
            .filter_map(|item| item["id"].as_str().map(str::to_owned))
            .collect();
        RoleReply::Output(json!({ "judgments": [{
            "target": xt_c1_target,
            "statement": statement,
            "as_of": "10 月 20 日",
            "supersedes": null,
            "evidence": evidence,
        }] }))
    });
    let status = case.run(&harness, &b, "run.n6", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(case.refusals.len(), 1, "{:?}", case.refusals);
    assert_eq!(case.refusals[0].code, SpokeRejectCode::InvalidInput);
    // The refusal names the date rule, not a citation or schema defect of the same reply.
    assert!(
        case.refusals[0].message.contains("as_of"),
        "{}",
        case.refusals[0].message
    );
    let xt_c1 = judgment_record(&handle, corpus.judgment("xt-c1")).await;
    assert_eq!(
        xt_c1["extensions"]["mindcore"]["as_of"].as_str(),
        Some(corpus.judgment("xt-c1").date.as_str())
    );
}

/// N7: a judgment cites only items this Mind settled. Another view's item id and an id no settled
/// item answers are both refused, and a batch may not name one target twice.
#[tokio::test]
async fn a_judgment_cannot_cite_another_views_or_unsettled_item() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;

    // A settles cy-m1, which B's Mind must never accept as its own evidence.
    let (a, _) = harness.mind("A").await;
    let a_handle = harness.reopen(&a).await;
    let october = corpus.document_ids("october");
    let a_import = harness
        .import(&a_handle, "batch.n7.a", &corpus, &october)
        .await;
    let mut a_case = Case::new(&corpus, "A", &a_import, &october).with_judgments(&["cy-c1"]);
    a_case.run(&harness, &a, "run.n7.a", &a_import).await;
    let foreign = a_case.items.get("cy-m1").expect("A settled cy-m1").clone();

    // B's own October judgment is the predecessor the November probe names.
    let (b, _) = harness.mind("B").await;
    let handle = harness.reopen(&b).await;
    let october_import = harness
        .import(&handle, "batch.n7.b.october", &corpus, &october)
        .await;
    let mut october_case =
        Case::new(&corpus, "B", &october_import, &october).with_judgments(&["xt-c1"]);
    october_case
        .run(&harness, &b, "run.n7.b.october", &october_import)
        .await;
    let xt_c1_id = judgment_record(&handle, corpus.judgment("xt-c1")).await["record_id"]
        .as_str()
        .expect("xt-c1 carries its record id")
        .to_owned();

    let nov = corpus.document_ids("november");
    let import = harness
        .import(&handle, "batch.n7.b.november", &corpus, &nov)
        .await;
    let mut case = Case::new(&corpus, "B", &import, &nov).with_judgments(&["xt-c2"]);
    let xt_c1_target = target_of(&corpus, "xt-c1");
    // A settled item of another Mind and an id nothing settled: each reply is otherwise the
    // shape of a valid revision, so the refusal is the citation.
    for evidence in [
        vec![foreign.clone()],
        vec!["ing_00000000000000000000000000000000".to_owned()],
    ] {
        case.fault(
            IngestRole::Synthesis,
            None,
            RoleReply::Output(json!({ "judgments": [{
                "target": xt_c1_target,
                "statement": "一条引用了不可引用条目的判断。",
                "as_of": "11 月 21 日",
                "supersedes": xt_c1_id.clone(),
                "evidence": evidence,
            }] })),
        );
    }
    // Two entries that are each a valid revision on their own — real ids settled by this batch,
    // the current judgment as predecessor, dates its evidence states — differing only in their
    // target, which both name. The second must be refused by the duplicate-target guard, not by a
    // citation, date or predecessor defect.
    let first_statement = corpus.judgment("xt-c2").text.clone();
    let first_as_of = corpus.judgment("xt-c2").date.clone();
    let first_evidence: Vec<String> = corpus
        .judgment("xt-c2")
        .evidence
        .iter()
        .map(|id| corpus.item(id).text.clone())
        .collect();
    let second_evidence = corpus.item("xt-k5").text.clone();
    let second_statement = "同批内重复目标的第二条。".to_owned();
    let predecessor = xt_c1_id.clone();
    case.build_fault(IngestRole::Synthesis, None, move |payload| {
        let batch: Vec<(String, String)> = payload["batch_items"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|item| {
                Some((
                    item["text"].as_str()?.to_owned(),
                    item["id"].as_str()?.to_owned(),
                ))
            })
            .collect();
        let id_of = |text: &str| {
            batch
                .iter()
                .find(|(settled, _)| settled == text)
                .map(|(_, id)| id.clone())
                .unwrap_or_else(|| panic!("the batch settled the cited row: {text}"))
        };
        let first: Vec<String> = first_evidence.iter().map(|text| id_of(text)).collect();
        let second = id_of(&second_evidence);
        RoleReply::Output(json!({ "judgments": [{
            "target": xt_c1_target,
            "statement": first_statement,
            "as_of": first_as_of,
            "supersedes": predecessor,
            "evidence": first,
        }, {
            "target": xt_c1_target,
            "statement": second_statement,
            "as_of": "11 月 21 日",
            "supersedes": predecessor,
            "evidence": [second],
        }] }))
    });
    let status = case.run(&harness, &b, "run.n7.b.november", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(case.refusals.len(), 3, "{:?}", case.refusals);
    assert!(case
        .refusals
        .iter()
        .all(|reject| reject.code == SpokeRejectCode::InvalidInput));
    assert!(
        case.refusals[0]
            .message
            .contains("not a settled item of this Mind"),
        "the foreign id is refused as a citation: {}",
        case.refusals[0].message
    );
    assert!(
        case.refusals[1]
            .message
            .contains("not a settled item of this Mind"),
        "the unknown id is refused as a citation: {}",
        case.refusals[1].message
    );
    assert!(
        case.refusals[2].message.contains("repeats target"),
        "the duplicate target is refused by its own guard: {}",
        case.refusals[2].message
    );
    let xt_c2 = judgment_record(&handle, corpus.judgment("xt-c2")).await;
    assert_judgment(
        &corpus,
        &xt_c2,
        corpus.judgment("xt-c2"),
        &case,
        Some(&xt_c1_id),
    );
    let contributions = ok(handle.run_contributions("run.n7.b.november").await);
    assert_eq!(contributions.cognition_append_seqs.len(), 1);
    let beliefs = carrier(&handle)
        .await
        .into_iter()
        .filter(|record| record["kind"] == "belief")
        .count();
    assert_eq!(beliefs, 2, "the October judgment and its revision");
}

/// N8: a judgment that repeats the current statement for its target, citing items the current
/// judgment already rests on, appends nothing and leaves the carrier byte for byte.
#[tokio::test]
async fn a_repeated_current_judgment_appends_nothing() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, _) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;

    let october = corpus.document_ids("october");
    let a_october = harness
        .import(&handle, "batch.n8.october", &corpus, &october)
        .await;
    let mut case = Case::new(&corpus, "A", &a_october, &october)
        .with_judgments(&["cy-c1"])
        .reopening_each_answer();
    case.run(&harness, &a, "run.n8.october", &a_october).await;

    let november = corpus.document_ids("november");
    let a_november = harness
        .import(&handle, "batch.n8.november", &corpus, &november)
        .await;
    let mut case = Case::new(&corpus, "A", &a_november, &november).with_judgments(&["cy-c2"]);
    case.run(&harness, &a, "run.n8.november", &a_november).await;
    let current = corpus.judgment("cy-c2");
    let evidence: Vec<String> = current
        .evidence
        .iter()
        .map(|id| {
            case.items
                .get(id)
                .unwrap_or_else(|| panic!("{id} settled in the November run"))
                .clone()
        })
        .collect();
    let before = carrier(&handle).await;

    // A document with nothing to infer still closes the run's judgment leg: the repeat is judged
    // against the current judgment and writes nothing.
    let quiet = harness
        .import_named(
            &handle,
            "batch.n8.quiet",
            "备注/设备清单.md",
            "设备清单\n\n梯子两把。\n",
        )
        .await;
    let repeat = json!({
        "target": target_of(&corpus, "cy-c2"),
        "statement": current.text,
        "as_of": current.date,
        "supersedes": null,
        "evidence": evidence,
    });
    let mut case = Case::variant(
        &corpus,
        "A",
        &quiet,
        "D5",
        json!({ "access": "none", "anchors": [], "date_quote": null }),
    )
    .with_explicit_judgments(vec![repeat]);
    let status = case.run(&harness, &a, "run.n8.quiet", &quiet).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert!(case.refusals.is_empty(), "{:?}", case.refusals);
    let after = carrier(&handle).await;
    assert_eq!(before, after, "a repeated judgment appends nothing");
    let contributions = ok(handle.run_contributions("run.n8.quiet").await);
    assert!(contributions.cognition_append_seqs.is_empty());
    assert!(contributions.revised_cognition_append_seqs.is_empty());
    assert_eq!(case.calls(IngestRole::Synthesis).count(), 1);
    assert_eq!(case.calls(IngestRole::Reviewer).count(), 1);
}

/// B7 and §5.4: the same UTF-8 content under another path is one document, and a finished run makes
/// it `analyzed` so the host never re-imports it.
#[tokio::test]
async fn the_same_bytes_under_another_path_are_one_analyzed_document() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, _) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;
    let bytes = corpus.bytes("D1");
    let identity = corpus.entry("D1");

    let aliases = [
        SourceDocumentInput {
            bytes: bytes.clone(),
            path: Some("日志/观测日志-10月20日.md".to_owned()),
        },
        SourceDocumentInput {
            bytes: bytes.clone(),
            path: Some("副本/观测日志-10月20日.md".to_owned()),
        },
    ];
    let before = ok(handle.source_identities(&aliases).await);
    assert_eq!(before.len(), 2);
    assert!(before.iter().all(|source| source.entry_id == identity));
    assert!(before
        .iter()
        .all(|source| !source.present && !source.analyzed));

    let import = ok(handle.import_source_documents("batch.b7", &aliases).await).result;
    assert_eq!(import.documents.len(), 1, "one content is one document");
    assert_eq!(import.documents[0].entry_id, identity);

    let mut case = Case::new(&corpus, "A", &import, &["D1"]);
    case.run(&harness, &a, "run.b7", &import).await;

    let after = ok(handle.source_identities(&aliases).await);
    assert!(after
        .iter()
        .all(|source| source.present && source.analyzed && source.entry_id == identity));
    // The admitted path is the first one the ordered import declared.
    let view = ok(handle.read_source_at(&identity, None).await);
    assert_eq!(
        view.path.as_deref(),
        Some("日志/观测日志-10月20日.md"),
        "the first admitted path is the one the document keeps"
    );

    // A duplicate's invalid display path is the caller's answer, never an alias dropped with the
    // bytes: the batch refuses before it declares, and no document is stored.
    let invalid_alias = [
        SourceDocumentInput {
            bytes: corpus.bytes("D5"),
            path: Some("站务/图书角登记.md".to_owned()),
        },
        SourceDocumentInput {
            bytes: corpus.bytes("D5"),
            path: Some("../escape.md".to_owned()),
        },
    ];
    let refused = match handle
        .import_source_documents("batch.b7.invalid", &invalid_alias)
        .await
    {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("the invalid alias path was accepted"),
    };
    assert_eq!(refused.code, SpokeRejectCode::InvalidInput, "{refused:?}");
    assert!(
        refused
            .message
            .contains("the source display path is invalid"),
        "{}",
        refused.message
    );
    assert!(
        matches!(
            handle.read_source_at(&corpus.entry("D5"), None).await,
            SpokeResult::Reject(_)
        ),
        "the refused batch stored no document"
    );
}

/// B7 overlap: an ordered selection mixing an already analyzed document with one this Mind has
/// never read reports each source's disposition in declared order, and the run over the unread
/// source leaves the earlier analysis and its evidence in place.
#[tokio::test]
async fn an_overlapping_selection_analyzes_only_its_unread_source() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, a_subject) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;

    // D1 is imported and read: a finished run settles it in full.
    let seeded = harness
        .import(&handle, "batch.overlap.seed", &corpus, &["D1"])
        .await;
    let mut seed_case = Case::new(&corpus, "A", &seeded, &["D1"]);
    seed_case
        .run(&harness, &a, "run.overlap.seed", &seeded)
        .await;
    assert!(!seed_case.items.is_empty(), "the seed run settled D1");

    // A later batch overlaps in declared order: the same content under another path, then a
    // document this Mind has never read.
    let overlapping = [
        SourceDocumentInput {
            bytes: corpus.bytes("D1"),
            path: Some("副本/观测日志-10月20日.md".to_owned()),
        },
        SourceDocumentInput {
            bytes: corpus.bytes("D8"),
            path: Some(corpus.document("D8").path.clone()),
        },
    ];
    let before = ok(handle.source_identities(&overlapping).await);
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].entry_id, corpus.entry("D1"));
    assert_eq!(before[1].entry_id, corpus.entry("D8"));
    assert!(
        before[0].present && before[0].analyzed,
        "the earlier document is already analyzed"
    );
    assert!(
        !before[1].present && !before[1].analyzed,
        "the fresh document is unread"
    );

    // The host imports only what this Mind does not hold, then pins the unread source alone: the
    // ordered pins branch is the mixed selection's route over already present material.
    let fresh = ok(handle
        .import_source_documents("batch.overlap.fresh", &[overlapping[1].clone()])
        .await)
    .result;
    assert_eq!(fresh.documents.len(), 1);
    let pins: Vec<SourcePin> = fresh
        .documents
        .iter()
        .map(|document| SourcePin {
            entry_id: document.entry_id.clone(),
            version: document.version,
            digest: document.digest.clone(),
        })
        .collect();
    let started = ok(handle
        .start_production_pins(&ProductionPinsStart {
            run_id: "run.overlap.fresh".to_owned(),
            sources: pins,
            source_note: None,
        })
        .await);
    assert_eq!(started.total_documents, 1);

    let mut case = Case::new(&corpus, "A", &fresh, &["D8"]);
    let status = case.run(&harness, &a, "run.overlap.fresh", &fresh).await;
    assert_eq!(progress(&status, &corpus, "D8"), SETTLED);

    // Both sources now answer analyzed, in the batch's own declared order.
    let after = ok(handle.source_identities(&overlapping).await);
    assert!(after[0].present && after[0].analyzed);
    assert!(after[1].present && after[1].analyzed);

    // The earlier analysis is untouched: every item the seed run settled still reads back under
    // its own record id with its annotated passage.
    for id in seed_case.items.keys().cloned().collect::<Vec<_>>() {
        assert_annotated_item(&corpus, &handle, &a_subject, corpus.item(&id), &seed_case).await;
    }
}

#[tokio::test]
#[should_panic(expected = "judgment cy-c2 supersedes cy-c1, which has no current id")]
async fn a_scripted_revision_requires_its_current_predecessor() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, _) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;
    let evidence = ["D8", "D10"];
    let import = harness
        .import(&handle, "batch.revision", &corpus, &evidence)
        .await;
    let mut case = Case::new(&corpus, "A", &import, &evidence).with_judgments(&["cy-c2"]);
    case.run(&harness, &a, "run.revision", &import).await;
}

/// B9 and §5.5: a failed answer leaves the document uncertain, the same call is asked again, no
/// item from it exists, and once it settles the run ends with no duplicate.
#[tokio::test]
async fn an_uncertain_document_settles_once_on_retry() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, a_subject) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;
    // The November revision needs cy-c1 and its two October sources.
    let october = ["D1", "D3"];
    let seed = harness
        .import(&handle, "batch.b9.october", &corpus, &october)
        .await;
    Case::new(&corpus, "A", &seed, &october)
        .with_judgments(&["cy-c1"])
        .run(&harness, &a, "run.b9.october", &seed)
        .await;

    let november = corpus.document_ids("november");
    let import = harness
        .import(&handle, "batch.b9", &corpus, &november)
        .await;
    let mut case = Case::new(&corpus, "A", &import, &november).with_judgments(&["cy-c2"]);

    ok(handle
        .start_production(&ProductionStart {
            run_id: "run.b9".to_owned(),
            import: import.clone(),
            source_note: None,
        })
        .await);
    let first = match ok(handle.ingest_step("run.b9").await) {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("the run starts with D8's access call"),
    };
    assert_eq!(first.role, IngestRole::Access);
    assert_eq!(
        first.document_id.as_deref(),
        Some(corpus.entry("D8").as_str())
    );
    let asked_again = match ok(handle
        .ingest_answer(
            "run.b9",
            &first.call_id,
            &RoleReply::Failed("no confirmed answer".to_owned()),
        )
        .await)
    {
        IngestStep::Needs(request) => request,
        IngestStep::Finished(_) => panic!("a failed answer is not terminal"),
    };
    assert_eq!(asked_again.call_id, first.call_id);
    assert_eq!(asked_again.role, IngestRole::Access);
    assert_eq!(asked_again.document_id, first.document_id);
    let status = ok(handle.ingest_status_view("run.b9").await);
    assert_eq!(status.settled_documents, 0);
    assert_eq!(
        progress(&status, &corpus, "D8"),
        DocumentProgressState::Uncertain
    );
    let cy_k3 = corpus.item("cy-k3");
    assert!(ok(handle.knowledge_list().await)
        .iter()
        .all(|entry| entry.body.summary.as_deref() != Some(cy_k3.text.as_str())));
    // Continue: the same call is answered correctly and the document settles once.
    let status = case.run(&harness, &a, "run.b9", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(progress(&status, &corpus, "D8"), SETTLED);
    assert_annotated_item(&corpus, &handle, &a_subject, cy_k3, &case).await;
    let contributions = ok(handle.run_contributions("run.b9").await);
    assert_eq!(contributions.revised_cognition_append_seqs.len(), 1);
    assert_eq!(
        contributions.knowledge_entry_ids.len(),
        2,
        "cy-k3 and cy-k4, once each"
    );
    let entries = ok(handle.knowledge_list().await);
    assert_eq!(
        entries
            .iter()
            .filter(|entry| entry.body.summary.as_deref() == Some(cy_k3.text.as_str()))
            .count(),
        1,
        "the retried document left no second record"
    );
}

/// B5 and §5.6: a batch with nothing to infer reports every document as such and settles nothing.
#[tokio::test]
async fn an_empty_batch_reports_nothing_to_infer() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, _) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;
    let quiet = ["D5", "D6", "D7"];
    let import = harness
        .import(&handle, "batch.empty", &corpus, &quiet)
        .await;
    let mut case = Case::new(&corpus, "A", &import, &quiet);
    let status = case.run(&harness, &a, "run.empty", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert_eq!(status.total_documents, 3);
    assert_eq!(status.settled_documents, 0);
    for document in quiet {
        assert_eq!(progress(&status, &corpus, document), NOTHING_TO_INFER);
    }
    assert_eq!(case.calls(IngestRole::Extractor).count(), 0);
    assert_eq!(case.calls(IngestRole::Synthesis).count(), 1);
    let contributions = ok(handle.run_contributions("run.empty").await);
    assert!(contributions.memory_record_ids.is_empty());
    assert!(contributions.knowledge_entry_ids.is_empty());
    assert!(contributions.cognition_append_seqs.is_empty());
    assert!(carrier(&handle).await.is_empty());
}

/// The production partition gathers adjacent lines into one window, so an item whose facts sit on
/// several lines settles as one item with all three byte ranges: the rows the earlier line-chunk
/// contract could not carry now settle from a single extractor call.
#[tokio::test]
async fn annotated_multi_line_facts_settle_in_one_window() {
    let corpus = corpus::load();
    let harness = Harness::open(&corpus).await;
    let (a, a_subject) = harness.mind("A").await;
    let handle = harness.reopen(&a).await;
    let import = harness
        .import(&handle, "batch.window", &corpus, &["D8"])
        .await;

    let mut case = Case::new(&corpus, "A", &import, &["D8"]);
    let status = case.run(&harness, &a, "run.window", &import).await;
    assert_eq!(status.state, STATE_COMPLETED);
    assert!(case.refusals.is_empty(), "{:?}", case.refusals);
    // A short document is one window: one extractor call carries every row of the view.
    assert_eq!(case.calls(IngestRole::Extractor).count(), 1);

    let cy_m5 = corpus.item("cy-m5");
    assert_eq!(
        cy_m5.facts.len(),
        3,
        "the annotated item quotes three lines"
    );
    assert_annotated_item(&corpus, &handle, &a_subject, cy_m5, &case).await;
    assert_annotated_item(&corpus, &handle, &a_subject, corpus.item("cy-k3"), &case).await;
    // The record carries all three facts of the item that crosses lines.
    let record = corpus::memory_record(
        &handle,
        &a_subject,
        case.items.get("cy-m5").expect("cy-m5 settled"),
    )
    .await;
    let provenance = corpus::item_provenance(&record);
    let facts = provenance.quote_span["facts"]
        .as_array()
        .expect("the reference set");
    assert_eq!(facts.len(), 3);
    for (fact, id) in facts.iter().zip(&cy_m5.facts) {
        let (_, span) = corpus.span(id);
        assert_eq!(fact["byteStart"].as_u64(), Some(span.start as u64), "{id}");
        assert_eq!(fact["byteEnd"].as_u64(), Some(span.end as u64), "{id}");
    }
    assert_eq!(progress(&status, &corpus, "D8"), SETTLED);
}

async fn carrier(mind: &Mind) -> Vec<Value> {
    let entry = ok(mind.knowledge_get(mind.carrier_entry_id(), None).await);
    mindcore_base::cognition::carrier_records(&entry)
}

fn record_statement(record: &Value) -> Option<&str> {
    record["extensions"]["mindcore"]["statement"].as_str()
}

/// The committed judgment record for one annotated judgment, or a panic naming the carrier.
async fn judgment_record(mind: &Mind, judgment: &Judgment) -> Value {
    carrier(mind)
        .await
        .into_iter()
        .find(|record| {
            record["kind"] == "belief" && record_statement(record) == Some(judgment.text.as_str())
        })
        .unwrap_or_else(|| panic!("the judgment {} is not committed", judgment.id))
}

/// Assert a judgment record against the corpus: its target, statement, date, evidence ids and,
/// when given, the record it supersedes.
fn assert_judgment(
    corpus: &Corpus,
    record: &Value,
    judgment: &Judgment,
    case: &Case<'_>,
    supersedes: Option<&str>,
) {
    assert_eq!(
        record["target"]["target_id"].as_str(),
        Some(target_of(corpus, &judgment.id).as_str())
    );
    assert_eq!(record_statement(record), Some(judgment.text.as_str()));
    assert_eq!(
        record["extensions"]["mindcore"]["as_of"].as_str(),
        Some(judgment.date.as_str())
    );
    let evidence: Vec<&str> = record["basis"]["evidence"]
        .as_array()
        .expect("the record carries its evidence")
        .iter()
        .filter_map(|reference| reference["id"].as_str())
        .collect();
    let expected: Vec<String> = judgment
        .evidence
        .iter()
        .map(|id| {
            case.items
                .get(id)
                .unwrap_or_else(|| panic!("judgment {} cited {id} is settled", judgment.id))
                .clone()
        })
        .collect();
    assert_eq!(evidence, expected);
    assert_eq!(
        record["extensions"]["mindcore"]["supersedes"].as_str(),
        supersedes
    );
}

/// Assert one annotated item against the record or entry it settled under: text, family, date, its
/// document and every fact's exact byte range and digest.
async fn assert_annotated_item(
    corpus: &Corpus,
    mind: &Mind,
    subject: &str,
    item: &Item,
    case: &Case<'_>,
) {
    let id = case
        .items
        .get(&item.id)
        .unwrap_or_else(|| panic!("item {} did not settle", item.id))
        .clone();
    let settled = match item.family.as_str() {
        "memory" => {
            let record = corpus::memory_record(mind, subject, &id).await;
            assert_eq!(
                record["content"]["text"].as_str(),
                Some(item.text.as_str()),
                "{id}"
            );
            record
        }
        _ => {
            let entry = corpus::knowledge_entry(mind, &id).await;
            assert_eq!(
                entry["body"]["summary"].as_str(),
                Some(item.text.as_str()),
                "{id}"
            );
            entry
        }
    };
    // Replay every fact's passage from the pinned bytes through the public source read: a record's
    // byte range always cuts the annotated text, never what the model saw.
    let (pinned, _) = corpus.span(&item.facts[0]);
    let source = ok(mind
        .read_source_at(&corpus.entry(&pinned.id), Some(1))
        .await);
    assert_eq!(
        source.bytes,
        corpus.bytes(&pinned.id),
        "{id}: the pinned bytes replay"
    );
    for fact_id in &item.facts {
        let (owner, span) = corpus.span(fact_id);
        assert_eq!(
            owner.id, pinned.id,
            "{fact_id} is in the item's own document"
        );
        assert_eq!(
            &source.bytes[span.start..span.end],
            span.text.as_str(),
            "{fact_id}"
        );
    }
    let provenance = corpus::item_provenance(&settled);
    let first = &item.facts[0];
    let (document, span) = corpus.span(first);
    assert_eq!(
        provenance.source_id,
        Some(corpus.entry(&document.id).as_str()),
        "{id}"
    );
    let quote_span = provenance.quote_span;
    assert_eq!(
        quote_span["byte_start"].as_u64(),
        Some(span.start as u64),
        "{id}"
    );
    assert_eq!(
        quote_span["byte_end"].as_u64(),
        Some(span.end as u64),
        "{id}"
    );
    assert_eq!(
        quote_span["as_of"].as_str(),
        Some(item.date.as_str()),
        "{id}"
    );
    let facts = quote_span["facts"]
        .as_array()
        .unwrap_or_else(|| panic!("{id} carries its fact set: {quote_span:#?}"));
    assert_eq!(facts.len(), item.facts.len(), "{id}");
    for (fact, fact_id) in facts.iter().zip(&item.facts) {
        let (owner, span) = corpus.span(fact_id);
        assert_eq!(
            fact["documentId"].as_str(),
            Some(corpus.entry(&owner.id).as_str()),
            "{fact_id}"
        );
        assert_eq!(fact["version"].as_u64(), Some(1), "{fact_id}");
        assert_eq!(
            fact["byteStart"].as_u64(),
            Some(span.start as u64),
            "{fact_id}"
        );
        assert_eq!(fact["byteEnd"].as_u64(), Some(span.end as u64), "{fact_id}");
        assert_eq!(
            fact["digest"].as_str(),
            Some(corpus.digest(&owner.id).as_str()),
            "{fact_id}"
        );
    }
}

/// Assert the display path and the pinned bytes a document version keeps after settling.
async fn assert_entry_path(mind: &Mind, corpus: &Corpus, document: &str) {
    let view = ok(mind.read_source_at(&corpus.entry(document), None).await);
    assert_eq!(view.bytes, corpus.bytes(document));
    assert_eq!(
        view.path.as_deref(),
        Some(corpus.document(document).path.as_str())
    );
}
