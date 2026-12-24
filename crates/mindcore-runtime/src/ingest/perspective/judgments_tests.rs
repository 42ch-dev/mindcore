//! Judgments-leg tests over the shared annotated fixture: the internal admitted-evidence, carrier
//! and settlement seams stay crate-private, so their tests live beside the leg rather than in the
//! public integration suite. The fixture helpers are shared with `documents_tests`.

use std::collections::BTreeSet;

use super::documents_tests::*;
use super::*;

use crate::ingest::methodology::ReviewAction;
use crate::mind::Mind;
use mindcore_base::cognition::carrier_records;
use mindcore_sqlite::MindStore;
use spoke_schemas::KnowledgeEntry;
use tempfile::TempDir;

/// Render one payload or panic with the refusal; a test asserts the payload, not the rejection.
fn payload_text(result: SpokeResult<String>) -> String {
    match result {
        SpokeResult::Ok(text) => text,
        SpokeResult::Reject(reject) => panic!("the payload renders: {reject:?}"),
    }
}

fn judgment_of<'a>(annotation: &'a Value, id: &str) -> &'a Value {
    annotation["judgments"]
        .as_array()
        .expect("judgments")
        .iter()
        .find(|judgment| judgment["id"] == id)
        .unwrap_or_else(|| panic!("judgment {id} is annotated"))
}

fn owned_pins(
    annotation: &Value,
    root: &std::path::Path,
    document_ids: &[&str],
) -> Vec<(String, String, String)> {
    document_ids
        .iter()
        .map(|document_id| {
            let bytes = document_bytes(root, annotation, document_id);
            let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
            (source_id(document_id), bytes, digest)
        })
        .collect()
}

fn pin_slice(owned: &[(String, String, String)]) -> Vec<PinnedDocument<'_>> {
    owned
        .iter()
        .map(|(id, bytes, digest)| PinnedDocument {
            document_id: id,
            version: 1,
            digest,
            bytes,
        })
        .collect()
}

/// One admitted item with the validated receipt dates of the documents its facts cite.
fn judgment_item(
    annotation: &Value,
    root: &std::path::Path,
    item_id: &str,
    view: &str,
) -> JudgmentItem {
    let item = admitted(annotation, root, item_id);
    let mut documents: Vec<(String, String, String)> = Vec::new();
    for fact in item.facts() {
        if documents.iter().any(|(id, _, _)| id == &fact.document_id) {
            continue;
        }
        let entry = fact
            .document_id
            .trim_start_matches("spec.")
            .to_ascii_uppercase();
        let bytes = document_bytes(root, annotation, &entry);
        let digest = blake3::hash(bytes.as_bytes()).to_hex().to_string();
        documents.push((fact.document_id.clone(), bytes, digest));
    }
    let mut dates = Vec::new();
    for (document_id, bytes, _) in &documents {
        let entry = document_id.trim_start_matches("spec.").to_ascii_uppercase();
        let access = fixture_access(annotation, bytes, &entry, view);
        if let Some(date) = access.date {
            dates.push(JudgmentDate::new(document_id, 1, date));
        }
    }
    let pins = documents
        .iter()
        .map(|(id, bytes, digest)| PinnedDocument {
            document_id: id,
            version: 1,
            digest,
            bytes,
        })
        .collect::<Vec<_>>();
    match JudgmentItem::new(item, dates, &pins) {
        SpokeResult::Ok(item) => item,
        SpokeResult::Reject(reject) => panic!("the judgment item builds: {reject:?}"),
    }
}

fn current(annotation: &Value, id: &str, target: &str, facts: &[&JudgmentItem]) -> CurrentJudgment {
    let judgment = judgment_of(annotation, id);
    let fact_texts = facts
        .iter()
        .flat_map(|item| item.item().fact_texts().iter().cloned())
        .collect();
    let evidence = facts
        .iter()
        .map(|item| item.item().item_id().to_owned())
        .collect();
    CurrentJudgment::new(
        id,
        target,
        judgment["text"].as_str().expect("a statement"),
        judgment["date"].as_str().expect("a date"),
        fact_texts,
        evidence,
    )
}

fn judgment_reply(
    target: &str,
    statement: &str,
    as_of: &str,
    supersedes: Option<&str>,
    evidence: &[&str],
) -> Value {
    json!({ "judgments": [{
            "target": target,
            "statement": statement,
            "as_of": as_of,
            "supersedes": supersedes,
            "evidence": evidence,
        }] })
}

fn reviewed_judgments(judgments: &[ValidatedJudgment], actions: &[&str]) -> Vec<ReviewedJudgment> {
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
    match validate_judgment_review(&json!({ "decisions": decisions }), judgments) {
        SpokeResult::Ok(reviewed) => reviewed,
        SpokeResult::Reject(reject) => panic!("the judgment review validates: {reject:?}"),
    }
}

fn carrier(mind: &Mind) -> KnowledgeEntry {
    match futures_executor::block_on(mind.knowledge_get(mind.carrier_entry_id(), None)) {
        SpokeResult::Ok(carrier) => carrier,
        SpokeResult::Reject(reject) => panic!("the carrier reads: {reject:?}"),
    }
}

fn repeated_judgment_items(count: usize) -> Vec<JudgmentItem> {
    let document = "记录 10 月 22 日：华山松结实良好。\n";
    let digest = blake3::hash(document.as_bytes()).to_hex().to_string();
    let quote = passage(document, "10 月 22 日");
    let fact = EvidenceRef {
        document_id: "spec.alpha".to_owned(),
        version: 1,
        byte_start: 0,
        byte_end: document.len() as u64,
        digest: digest.clone(),
    };
    let dates = vec![JudgmentDate::new("spec.alpha", 1, quote)];
    let pins = [PinnedDocument {
        document_id: "spec.alpha",
        version: 1,
        digest: &digest,
        bytes: document,
    }];
    (0..count)
        .map(|index| {
            let item = match AdmittedItem::admit(
                &format!("ke_{index}"),
                ItemFamily::Memory,
                "一条记录",
                "10 月 22 日",
                std::slice::from_ref(&fact),
                &pins,
            ) {
                SpokeResult::Ok(item) => item,
                SpokeResult::Reject(reject) => panic!("the admitted item builds: {reject:?}"),
            };
            match JudgmentItem::new(item, dates.clone(), &pins) {
                SpokeResult::Ok(item) => item,
                SpokeResult::Reject(reject) => panic!("the judgment item builds: {reject:?}"),
            }
        })
        .collect()
}

#[tokio::test]
async fn p3_a_changed_judgment_supersedes_and_keeps_the_earlier_record() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let target = "north_slope_mice";

    // The October run settles the earlier judgment over its own items.
    let cy_m1 = judgment_item(&annotation, &root, "cy-m1", "A");
    let cy_m2 = judgment_item(&annotation, &root, "cy-m2", "A");
    let owned_october = owned_pins(&annotation, &root, &["D1", "D3"]);
    let pins_october = pin_slice(&owned_october);
    let october_items = [cy_m1.clone(), cy_m2.clone()];
    let october_batch = JudgmentBatch {
        settled_in_run: &october_items,
        admitted: &october_items,
        current: &[],
        pins: &pins_october,
    };
    let cy_c1 = judgment_of(&annotation, "cy-c1");
    let october_reply = judgment_reply(
        target,
        cy_c1["text"].as_str().expect("a statement"),
        cy_c1["date"].as_str().expect("a date"),
        None,
        &["cy-m1", "cy-m2"],
    );
    let october_judgments = match validate_judgment_output(&october_reply, &october_batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the earlier judgment validates: {reject:?}"),
    };
    assert!(!october_judgments[0].repeats_current());
    let october_key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_october_judgments",
    };
    let earlier_settled = match settle_judgments(
        &mind,
        october_key,
        0,
        &reviewed_judgments(&october_judgments, &["accept"]),
        &october_items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the earlier judgment settles: {reject:?}"),
    };
    assert_eq!(earlier_settled.len(), 1);
    let earlier_carrier = carrier(&mind);
    let earlier_records = carrier_records(&earlier_carrier);
    assert_eq!(earlier_records.len(), 1);
    let earlier_bytes =
        serde_json::to_string(&earlier_records[0]).expect("the earlier record prints");
    let current = match current_judgments(&earlier_carrier, &october_items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };
    assert_eq!(current.len(), 1);
    assert_eq!(current[0].target(), target);
    assert_eq!(current[0].id(), earlier_settled[0].record_id);

    // The November run revises it, citing the current judgment's record id.
    let cy_k3 = judgment_item(&annotation, &root, "cy-k3", "A");
    let cy_k4 = judgment_item(&annotation, &root, "cy-k4", "A");
    let owned_november = owned_pins(&annotation, &root, &["D8", "D10"]);
    let pins_november = pin_slice(&owned_november);
    let november_items = [cy_k3.clone(), cy_k4.clone()];
    let admitted = [cy_m1.clone(), cy_m2.clone(), cy_k3.clone(), cy_k4.clone()];
    let november_batch = JudgmentBatch {
        settled_in_run: &november_items,
        admitted: &admitted,
        current: &current,
        pins: &pins_november,
    };
    let cy_c2 = judgment_of(&annotation, "cy-c2");
    let november_reply = judgment_reply(
        target,
        cy_c2["text"].as_str().expect("a statement"),
        cy_c2["date"].as_str().expect("a date"),
        Some(current[0].id()),
        &["cy-k3", "cy-k4"],
    );
    let november_judgments = match validate_judgment_output(&november_reply, &november_batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => {
            panic!("the changed judgment validates: {reject:?}")
        }
    };
    let span = november_judgments[0]
        .as_of_span()
        .expect("the changed judgment's date resolves");
    let (date_start, date_end, _) = span_of(&annotation, "D10", "D10.t");
    assert!(span.byte_start >= date_start && span.byte_end <= date_end);
    let november_key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_november_judgments",
    };
    let settled = match settle_judgments(
        &mind,
        november_key,
        0,
        &reviewed_judgments(&november_judgments, &["accept"]),
        &november_items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the changed judgment settles: {reject:?}"),
    };
    assert_eq!(settled.len(), 1);
    let after = carrier_records(&carrier(&mind));
    assert_eq!(after.len(), 2);
    assert_eq!(
        serde_json::to_string(&after[0]).expect("the earlier record prints"),
        earlier_bytes,
        "the earlier record stays byte for byte"
    );
    assert_eq!(after[1]["target"]["target_id"], json!(target));
    assert_eq!(
        after[1]["extensions"]["mindcore"]["statement"],
        json!(cy_c2["text"])
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["as_of"],
        json!("11 月 21 日")
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["as_of_span"]["document_id"],
        json!("spec.d10")
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["as_of_span"]["byte_start"],
        json!(span.byte_start)
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["as_of_span"]["byte_end"],
        json!(span.byte_end)
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["supersedes"],
        json!(current[0].id())
    );
    let evidence: Vec<&str> = after[1]["basis"]["evidence"]
        .as_array()
        .expect("evidence")
        .iter()
        .map(|reference| reference["id"].as_str().expect("an id"))
        .collect();
    assert_eq!(evidence, ["cy-k3", "cy-k4"]);
    let current_after = match current_judgments(&carrier(&mind), &admitted) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };
    assert_eq!(current_after.len(), 1);
    assert_eq!(current_after[0].statement(), cy_c2["text"]);
}

#[tokio::test]
async fn p4_a_new_judgment_takes_its_date_from_the_cited_document() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the new judgment validates: {reject:?}"),
    };
    let span = judgments[0]
        .as_of_span()
        .expect("the new judgment's date resolves");
    let (start, end, _) = span_of(&annotation, "D4", "D4.4");
    assert!(span.byte_start >= start && span.byte_end <= end);
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_p4_judgments",
    };
    let settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the new judgment settles: {reject:?}"),
    };
    assert_eq!(settled.len(), 1);
    let records = carrier_records(&carrier(&mind));
    assert_eq!(records.len(), 1);
    assert_eq!(
        records[0]["extensions"]["mindcore"]["statement"],
        json!(xt_c1["text"])
    );
    assert_eq!(
        records[0]["extensions"]["mindcore"]["as_of"],
        json!("10 月 25 日")
    );
    assert_eq!(
        records[0]["extensions"]["mindcore"]["as_of_span"]["document_id"],
        json!("spec.d4")
    );
}

#[tokio::test]
async fn p5_a_collective_judgment_cites_only_its_own_settled_items() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let st_m1 = judgment_item(&annotation, &root, "st-m1", "C");
    let owned = owned_pins(&annotation, &root, &["D3"]);
    let pins = pin_slice(&owned);
    let items = [st_m1.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let st_c1 = judgment_of(&annotation, "st-c1");
    let reply = judgment_reply(
        "net_purchase",
        st_c1["text"].as_str().expect("a statement"),
        st_c1["date"].as_str().expect("a date"),
        None,
        &["st-m1"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the collective judgment validates: {reject:?}"),
    };
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_p5_judgments",
    };
    let settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the collective judgment settles: {reject:?}"),
    };
    assert_eq!(settled.len(), 1);

    // Another view's item is not a settled item of this Mind for the station.
    let foreign = judgment_reply("net_purchase", "一条声称", "10 月 22 日", None, &["cy-m1"]);
    let reject = match validate_judgment_output(&foreign, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("another view's item is refused"),
    };
    assert!(
        reject.message.contains("not a settled item of this Mind"),
        "{}",
        reject.message
    );
}

#[tokio::test]
async fn n6_a_misplaced_date_is_refused() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 20 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let reject = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a misplaced date is refused"),
    };
    assert!(
        reject
            .message
            .contains("does not occur in the cited evidence"),
        "{}",
        reject.message
    );
    drop(mind);
}

#[tokio::test]
async fn n7_unsettled_and_foreign_evidence_are_refused() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    for foreign in ["xt-m5", "cy-m1"] {
        let reply = judgment_reply(
            "freeze_window",
            xt_c1["text"].as_str().expect("a statement"),
            "10 月 25 日",
            None,
            &[foreign],
        );
        let reject = match validate_judgment_output(&reply, &batch) {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("{foreign} is not a settled item here"),
        };
        assert!(
            reject.message.contains("not a settled item of this Mind"),
            "{foreign}: {}",
            reject.message
        );
    }
    drop(mind);
}

#[tokio::test]
async fn n8_a_repeated_statement_appends_nothing() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let target = "north_slope_mice";
    let cy_k3 = judgment_item(&annotation, &root, "cy-k3", "A");
    let cy_k4 = judgment_item(&annotation, &root, "cy-k4", "A");
    let cy_m1 = judgment_item(&annotation, &root, "cy-m1", "A");
    let cy_m2 = judgment_item(&annotation, &root, "cy-m2", "A");
    let owned = owned_pins(&annotation, &root, &["D8", "D10"]);
    let pins = pin_slice(&owned);
    let run_items = [cy_k3.clone(), cy_k4.clone()];
    let admitted = [cy_m1.clone(), cy_m2.clone(), cy_k3.clone(), cy_k4.clone()];
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_n8_judgments",
    };
    let cy_c2 = judgment_of(&annotation, "cy-c2");
    let first_batch = JudgmentBatch {
        settled_in_run: &run_items,
        admitted: &admitted,
        current: &[],
        pins: &pins,
    };
    let first_reply = judgment_reply(
        target,
        cy_c2["text"].as_str().expect("a statement"),
        cy_c2["date"].as_str().expect("a date"),
        None,
        &["cy-k3", "cy-k4"],
    );
    let first = match validate_judgment_output(&first_reply, &first_batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the current judgment validates: {reject:?}"),
    };
    let settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&first, &["accept"]),
        &run_items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the current judgment settles: {reject:?}"),
    };
    assert_eq!(settled.len(), 1);
    let carrier_before = carrier(&mind);
    let records_before = carrier_records(&carrier_before);
    let revision_before = carrier_before.revision;
    let current = match current_judgments(&carrier_before, &admitted) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };

    // The same statement, supported only by the current judgment's visible evidence and nothing
    // settled in this batch, appends nothing.
    let repeat_batch = JudgmentBatch {
        settled_in_run: &[],
        admitted: &admitted,
        current: &current,
        pins: &pins,
    };
    let repeat_reply = judgment_reply(
        target,
        cy_c2["text"].as_str().expect("a statement"),
        "11 月 21 日",
        None,
        &["cy-k3", "cy-k4"],
    );
    let repeated = match validate_judgment_output(&repeat_reply, &repeat_batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the repeated judgment validates: {reject:?}"),
    };
    assert!(repeated[0].repeats_current());
    let appended = match settle_judgments(
        &mind,
        key,
        1,
        &reviewed_judgments(&repeated, &["accept"]),
        &admitted,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => {
            panic!("the repeated judgment is no failure: {reject:?}")
        }
    };
    assert!(appended.is_empty());
    let carrier_after = carrier(&mind);
    assert_eq!(carrier_after.revision, revision_before);
    assert_eq!(carrier_records(&carrier_after), records_before);
}

#[tokio::test]
async fn duplicate_targets_and_the_batch_bounds_refuse() {
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let duplicate = json!({ "judgments": [
            { "target": "same", "statement": "one", "as_of": "10 月 22 日", "supersedes": null, "evidence": ["xt-k3"] },
            { "target": "same", "statement": "two", "as_of": "10 月 22 日", "supersedes": null, "evidence": ["xt-k3"] }
        ] });
    let reject = match validate_judgment_output(&duplicate, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a duplicate target is refused"),
    };
    assert!(
        reject.message.contains("repeats target"),
        "{}",
        reject.message
    );

    let many: Vec<Value> = (0..MAX_JUDGMENTS_PER_BATCH + 1)
        .map(|index| {
            json!({
                "target": format!("target_{index}"),
                "statement": "one",
                "as_of": "10 月 25 日",
                "supersedes": null,
                "evidence": ["xt-k3"],
            })
        })
        .collect();
    let reject = match validate_judgment_output(&json!({ "judgments": many }), &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("an over-bound reply is refused"),
    };
    assert!(
        reject.message.contains("more than the 32"),
        "{}",
        reject.message
    );

    let mut evidence = Vec::new();
    for index in 0..MAX_JUDGMENT_EVIDENCE + 1 {
        evidence.push(if index == 0 {
            "xt-k3".to_owned()
        } else {
            format!("item_{index}")
        });
    }
    let over_evidence = json!({ "judgments": [{
            "target": "one",
            "statement": "one",
            "as_of": "10 月 25 日",
            "supersedes": null,
            "evidence": evidence,
        }] });
    let reject = match validate_judgment_output(&over_evidence, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("an over-bound evidence list is refused"),
    };
    assert!(
        reject.message.contains("one to 8 is the bound"),
        "{}",
        reject.message
    );

    let over_items = repeated_judgment_items(MAX_BATCH_ITEMS + 1);
    let over_batch = JudgmentBatch {
        settled_in_run: &over_items,
        admitted: &[],
        current: &[],
        pins: &[],
    };
    let reject = match validate_judgment_output(&json!({ "judgments": [] }), &over_batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("an over-bound batch is refused"),
    };
    assert!(
        reject.message.contains("more than the 256"),
        "{}",
        reject.message
    );

    let current: Vec<CurrentJudgment> = (0..MAX_CURRENT_JUDGMENTS + 1)
        .map(|index| {
            CurrentJudgment::new(
                &format!("j{index}"),
                &format!("target_{index}"),
                "one",
                "10 月 25 日",
                Vec::new(),
                Vec::new(),
            )
        })
        .collect();
    let over_current = JudgmentBatch {
        settled_in_run: &[],
        admitted: &[],
        current: &current,
        pins: &[],
    };
    let reject = match validate_judgment_output(&json!({ "judgments": [] }), &over_current) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("an over-bound current set is refused"),
    };
    assert!(
        reject.message.contains("more than the 128"),
        "{}",
        reject.message
    );
}

#[tokio::test]
async fn bounded_batches_append_in_ordinal_order() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let target = "freeze_window";
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_ordinal_judgments",
    };
    let first_batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let first_reply = judgment_reply(
        target,
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let first = match validate_judgment_output(&first_reply, &first_batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the first batch validates: {reject:?}"),
    };
    let first_settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&first, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the first batch settles: {reject:?}"),
    };
    let current = match current_judgments(&carrier(&mind), &items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };
    let second_statement = format!("{}（复核）", xt_c1["text"].as_str().expect("a statement"));
    let second_batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &current,
        pins: &pins,
    };
    let second_reply = judgment_reply(
        target,
        &second_statement,
        "10 月 25 日",
        Some(current[0].id()),
        &["xt-k3", "xt-m4"],
    );
    let second = match validate_judgment_output(&second_reply, &second_batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the second batch validates: {reject:?}"),
    };
    let second_settled = match settle_judgments(
        &mind,
        key,
        1,
        &reviewed_judgments(&second, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the second batch settles: {reject:?}"),
    };
    assert_eq!(second_settled.len(), 1);
    assert_ne!(first_settled[0].record_id, second_settled[0].record_id);
    assert_eq!(carrier_records(&carrier(&mind)).len(), 2);
    let current_after = match current_judgments(&carrier(&mind), &items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };
    assert_eq!(current_after[0].statement(), second_statement);
}

#[tokio::test]
async fn a_replayed_settlement_returns_the_committed_record() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the judgment validates: {reject:?}"),
    };
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_replay_judgments",
    };
    let first = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the judgment settles: {reject:?}"),
    };
    let carrier_before = carrier(&mind);
    let replayed = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the replay settles: {reject:?}"),
    };
    assert_eq!(replayed[0].record_id, first[0].record_id);
    let carrier_after = carrier(&mind);
    assert_eq!(carrier_after.revision, carrier_before.revision);
    assert_eq!(
        carrier_records(&carrier_after).len(),
        1,
        "a replay appends no second record"
    );
}

#[test]
fn the_judgments_payloads_render_the_batch_the_dates_and_the_current_history() {
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let current = current(&annotation, "xt-c1", "freeze_window", &[&xt_k3, &xt_m4]);
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: std::slice::from_ref(&current),
        pins: &pins,
    };
    let perspective = perspective_of(&annotation, "B");
    let payload: Value =
        serde_json::from_str(&payload_text(synthesis_payload(&perspective, None, &batch)))
            .expect("the payload is JSON");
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
            "batch_items",
            "current_judgments",
        ])
    );
    assert_eq!(payload["methodology"], METHODOLOGY_VERSION);
    assert_eq!(payload["leg"], "judgments");
    assert_eq!(payload["batch_items"][0]["id"], "xt-k3");
    assert_eq!(
        payload["batch_items"][0]["facts"][0]["document_id"],
        "spec.d3"
    );
    assert_eq!(payload["batch_items"][0]["facts"][0]["version"], 1);
    assert_eq!(
        payload["batch_items"][0]["facts"][0]["document_date"],
        json!(span_of(&annotation, "D3", "D3.t").2)
    );
    assert_eq!(
        payload["batch_items"][0]["facts"][0]["text"],
        json!(span_of(&annotation, "D3", "D3.5").2)
    );
    assert_eq!(
        payload["batch_items"][0]["facts"][1]["text"],
        json!(span_of(&annotation, "D3", "D3.6").2)
    );
    assert_eq!(
        payload["batch_items"][0]["facts"][1]["document_date"],
        json!(span_of(&annotation, "D3", "D3.t").2)
    );
    assert_eq!(payload["current_judgments"][0]["id"], "xt-c1");
    assert_eq!(payload["current_judgments"][0]["target"], "freeze_window");
    assert_eq!(
        payload["current_judgments"][0]["statement"],
        judgment_of(&annotation, "xt-c1")["text"]
    );
    assert_eq!(
        payload["current_judgments"][0]["evidence"],
        json!(["xt-k3", "xt-m4"])
    );

    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the judgment validates: {reject:?}"),
    };
    let review: Value = serde_json::from_str(&payload_text(synthesis_review_payload(
        &perspective,
        None,
        &batch,
        &judgments,
    )))
    .expect("the payload is JSON");
    assert_eq!(review["judgments"][0]["index"], 0);
    assert_eq!(review["judgments"][0]["target"], "freeze_window");
    assert!(review["judgments"][0]["supersedes"].is_null());
    assert_eq!(
        review["judgments"][0]["evidence"],
        json!(["xt-k3", "xt-m4"])
    );
}

#[test]
fn judgment_reviews_replace_only_the_statement() {
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the judgment validates: {reject:?}"),
    };
    let revised = match validate_judgment_review(
        &json!({ "decisions": [{
                "index": 0,
                "action": "revise",
                "content": { "text": "按往年封冻时间，11 月 28 日的班次能在封冻前完成。" },
                "reason": "the truer statement",
            }] }),
        &judgments,
    ) {
        SpokeResult::Ok(reviewed) => reviewed,
        SpokeResult::Reject(reject) => panic!("the revise validates: {reject:?}"),
    };
    assert_eq!(revised[0].action(), ReviewAction::Revise);
    assert_eq!(
        revised[0].statement(),
        "按往年封冻时间，11 月 28 日的班次能在封冻前完成。"
    );
    assert_eq!(revised[0].judgment().as_of(), "10 月 25 日");
    assert_eq!(revised[0].judgment().evidence(), ["xt-k3", "xt-m4"]);

    // A judgment carries no kind: the closed decoder refuses the member itself, for every value,
    // rather than accepting the default silently.
    for kind in ["belief", "judgment"] {
        let with_kind = validate_judgment_review(
            &json!({ "decisions": [{
                    "index": 0,
                    "action": "revise",
                    "kind": kind,
                    "content": { "text": "一条替换" },
                    "reason": "with a kind",
                }] }),
            &judgments,
        );
        let reject = match with_kind {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("a judgment with kind {kind} is refused"),
        };
        assert!(
            reject.message.contains("closed schema"),
            "{}",
            reject.message
        );
    }
    // The replacement lives in `content.text`; a bare top-level text is not a member.
    let bare = validate_judgment_review(
        &json!({ "decisions": [{
                "index": 0,
                "action": "revise",
                "text": "一条替换",
                "reason": "bare text",
            }] }),
        &judgments,
    );
    let reject = match bare {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a bare replacement text is refused"),
    };
    assert!(
        reject.message.contains("closed schema"),
        "{}",
        reject.message
    );
    let accept_with_text = validate_judgment_review(
        &json!({ "decisions": [{
                "index": 0,
                "action": "accept",
                "content": { "text": "一条替换" },
                "reason": "with a replacement",
            }] }),
        &judgments,
    );
    let reject = match accept_with_text {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a replacement on accept is refused"),
    };
    assert!(
        reject.message.contains("does not revise"),
        "{}",
        reject.message
    );
}
#[tokio::test]
async fn a_supersede_that_is_not_current_and_a_rejection_append_nothing() {
    let (_dir, _store, mind) = mind().await;
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let statement = xt_c1["text"].as_str().expect("a statement");

    // No current judgment exists, so nothing can be superseded.
    let bogus = judgment_reply(
        "freeze_window",
        statement,
        "10 月 25 日",
        Some("cog_missing"),
        &["xt-k3", "xt-m4"],
    );
    let reject = match validate_judgment_output(&bogus, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a supersede of no current judgment is refused"),
    };
    assert!(
        reject.message.contains("not a current judgment"),
        "{}",
        reject.message
    );

    // A rejected judgment settles nothing.
    let reply = judgment_reply(
        "freeze_window",
        statement,
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the judgment validates: {reject:?}"),
    };
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_rejected_judgments",
    };
    let settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["reject"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the rejection is no failure: {reject:?}"),
    };
    assert!(settled.is_empty());
    assert!(
        carrier_records(&carrier(&mind)).is_empty(),
        "a rejected judgment appends no record"
    );
}
/// The B-view setup: two run items over D3/D4, their pins, and one settled current judgment.
async fn b_view_current(
    run_id: &'static str,
) -> (
    TempDir,
    MindStore,
    Mind,
    Value,
    std::path::PathBuf,
    JudgmentItem,
    JudgmentItem,
    Vec<(String, String, String)>,
    String,
) {
    let (root, annotation) = fixture();
    let (dir, store, mind) = mind().await;
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the current judgment validates: {reject:?}"),
    };
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id,
    };
    let settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the current judgment settles: {reject:?}"),
    };
    let current_id = settled[0].record_id.clone();
    (
        dir, store, mind, annotation, root, xt_k3, xt_m4, owned, current_id,
    )
}

#[tokio::test]
async fn revise_from_an_unchanged_synthesis_appends_a_superseding_record() {
    let (_dir, _store, mind, annotation, _root, xt_k3, xt_m4, owned, current_id) =
        b_view_current("run_revise_from").await;
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let carrier_before = carrier(&mind);
    let records_before = carrier_records(&carrier_before);
    let earlier = serde_json::to_string(&records_before[0]).expect("the earlier record");
    let current = match current_judgments(&carrier_before, &items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };
    // The synthesis repeats the current statement, so it names no supersede.
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let repeat = judgment_reply(
        "freeze_window",
        xt_c1["text"].as_str().expect("a statement"),
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &current,
        pins: &pins,
    };
    let judgments = match validate_judgment_output(&repeat, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the repeat validates: {reject:?}"),
    };
    assert!(judgments[0].repeats_current());
    assert!(
        judgments[0].as_of_span().is_some(),
        "the repeat's date resolves"
    );
    let revised = "按往年封冻时间，11 月 28 日的班次能在封冻前完成。";
    let review = match validate_judgment_review(
        &json!({ "decisions": [{
                "index": 0,
                "action": "revise",
                "content": { "text": revised },
                "reason": "a truer statement",
            }] }),
        &judgments,
    ) {
        SpokeResult::Ok(reviewed) => reviewed,
        SpokeResult::Reject(reject) => panic!("the revise validates: {reject:?}"),
    };
    assert!(!review[0].unchanged());
    assert_eq!(review[0].supersedes(), Some(current_id.as_str()));
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_revise_from",
    };
    let settled = match settle_judgments(&mind, key, 1, &review, &items).await {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the revised change settles: {reject:?}"),
    };
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].statement, revised);
    let after = carrier_records(&carrier(&mind));
    assert_eq!(after.len(), 2);
    assert_eq!(
        serde_json::to_string(&after[0]).expect("the earlier record"),
        earlier,
        "the earlier record stays byte for byte"
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["statement"],
        json!(revised)
    );
    assert_eq!(
        after[1]["extensions"]["mindcore"]["supersedes"],
        json!(current_id)
    );
}

#[tokio::test]
async fn revise_to_the_current_statement_appends_nothing() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, owned, current_id) =
        b_view_current("run_revise_to").await;
    let pins = pin_slice(&owned);
    let items = [xt_k3, xt_m4];
    let carrier_before = carrier(&mind);
    let records_before = carrier_records(&carrier_before);
    let revision_before = carrier_before.revision;
    let current = match current_judgments(&carrier_before, &items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("the current judgments read: {reject:?}"),
    };
    // The synthesis proposes a different statement, naming the current record.
    let proposal = judgment_reply(
        "freeze_window",
        "按往年封冻时间，11 月 28 日的班次能在封冻前完成。",
        "10 月 25 日",
        Some(&current_id),
        &["xt-k3", "xt-m4"],
    );
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &current,
        pins: &pins,
    };
    let judgments = match validate_judgment_output(&proposal, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the proposal validates: {reject:?}"),
    };
    // The reviewer revises it back to the current statement: nothing to append.
    let review = match validate_judgment_review(
        &json!({ "decisions": [{
                "index": 0,
                "action": "revise",
                "content": { "text": current[0].statement() },
                "reason": "the current statement is the true one",
            }] }),
        &judgments,
    ) {
        SpokeResult::Ok(reviewed) => reviewed,
        SpokeResult::Reject(reject) => panic!("the revise validates: {reject:?}"),
    };
    assert!(review[0].unchanged());
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_revise_to",
    };
    let settled = match settle_judgments(&mind, key, 1, &review, &items).await {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the revise-to-current is no failure: {reject:?}"),
    };
    assert!(settled.is_empty());
    let carrier_after = carrier(&mind);
    assert_eq!(carrier_after.revision, revision_before);
    assert_eq!(carrier_records(&carrier_after), records_before);
}

#[tokio::test]
async fn a_divergent_replay_is_refused_as_an_idempotency_conflict() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, owned, _current_id) =
        b_view_current("run_divergent").await;
    let pins = pin_slice(&owned);
    let items = [xt_k3, xt_m4];
    let carrier_before = carrier(&mind);
    let records_before = carrier_records(&carrier_before);
    // The same run/batch/target with another statement is not the committed judgment.
    let divergent = judgment_reply(
        "freeze_window",
        "按往年封冻时间，11 月 28 日的班次能在封冻前完成。",
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let judgments = match validate_judgment_output(&divergent, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the divergent reply validates: {reject:?}"),
    };
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_divergent",
    };
    let reject = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a divergent replay is refused"),
    };
    assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
    assert!(
        reject.message.contains("differs from this replay"),
        "{}",
        reject.message
    );
    assert_eq!(carrier_records(&carrier(&mind)), records_before);
}

#[tokio::test]
async fn a_partial_replay_reads_the_committed_record_and_keeps_its_revision() {
    let (root, annotation) = fixture();
    let (_dir, _store, mind) = mind().await;
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let xt_c1 = judgment_of(&annotation, "xt-c1");
    let reply = json!({ "judgments": [
            {
                "target": "freeze_window",
                "statement": xt_c1["text"],
                "as_of": "10 月 25 日",
                "supersedes": null,
                "evidence": ["xt-k3", "xt-m4"],
            },
            {
                "target": "road_open",
                "statement": "封冻前完成北坡道路的清理。",
                "as_of": "10 月 25 日",
                "supersedes": null,
                "evidence": ["xt-k3", "xt-m4"],
            },
        ] });
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: &[],
        pins: &pins,
    };
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("both judgments validate: {reject:?}"),
    };
    let reviewed = reviewed_judgments(&judgments, &["accept", "accept"]);
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_partial",
    };
    // The first write committed; the second did not. A retry of the batch replays the first
    // from its stored record and appends only the second.
    let first = match settle_judgments(&mind, key, 0, &reviewed[..1], &items).await {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the first judgment settles: {reject:?}"),
    };
    assert_eq!(first.len(), 1);
    let retried = match settle_judgments(&mind, key, 0, &reviewed, &items).await {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the partial replay settles: {reject:?}"),
    };
    assert_eq!(retried.len(), 2);
    assert_eq!(retried[0].record_id, first[0].record_id);
    assert_eq!(retried[0].revision, first[0].revision);
    assert_eq!(
        retried[0].statement,
        xt_c1["text"].as_str().expect("a statement")
    );
    assert_eq!(retried[1].statement, "封冻前完成北坡道路的清理。");
    assert_eq!(carrier_records(&carrier(&mind)).len(), 2);
    // A later batch raises the carrier revision; the replay still reports the commit's own.
    let third = judgment_reply(
        "third_topic",
        "第三条判断。",
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let later = match validate_judgment_output(&third, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the later judgment validates: {reject:?}"),
    };
    let later_settled = match settle_judgments(
        &mind,
        key,
        1,
        &reviewed_judgments(&later, &["accept"]),
        &items,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the later judgment settles: {reject:?}"),
    };
    assert!(later_settled[0].revision > retried[0].revision);
    let replayed = match settle_judgments(&mind, key, 0, &reviewed[..1], &items).await {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the later replay settles: {reject:?}"),
    };
    assert_eq!(replayed[0].revision, first[0].revision);
}

#[test]
fn a_judgment_may_not_supersede_another_target() {
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let current = current(&annotation, "xt-c1", "freeze_window", &[&xt_k3, &xt_m4]);
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: std::slice::from_ref(&current),
        pins: &pins,
    };
    let reply = judgment_reply(
        "road_open",
        "封冻前完成北坡道路的清理。",
        "10 月 25 日",
        Some(current.id()),
        &["xt-k3", "xt-m4"],
    );
    let reject = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("another target's judgment is not a valid supersede"),
    };
    assert!(
        reject.message.contains("another target's judgment"),
        "{}",
        reject.message
    );
}

#[test]
fn a_changed_judgment_needs_an_item_from_this_run() {
    let (root, annotation) = fixture();
    let cy_m1 = judgment_item(&annotation, &root, "cy-m1", "A");
    let owned = owned_pins(&annotation, &root, &["D1"]);
    let pins = pin_slice(&owned);
    let current = current(&annotation, "xt-c1", "freeze_window", &[&cy_m1]);
    let date = item(&annotation, "cy-m1")["date"]
        .as_str()
        .expect("an item date");
    let batch = JudgmentBatch {
        settled_in_run: &[],
        admitted: std::slice::from_ref(&cy_m1),
        current: std::slice::from_ref(&current),
        pins: &pins,
    };
    let reply = judgment_reply(
        "freeze_window",
        "按往年封冻时间，11 月 28 日的班次能在封冻前完成。",
        date,
        Some(current.id()),
        &["cy-m1"],
    );
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the change validates: {reject:?}"),
    };
    assert!(!judgments[0].repeats_current());
    let reject = match validate_judgment_review(
        &json!({ "decisions": [{ "index": 0, "action": "accept", "reason": "supported" }] }),
        &judgments,
    ) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a change with no run item is refused"),
    };
    assert!(
        reject.message.contains("cites no item settled in this run"),
        "{}",
        reject.message
    );
}

#[test]
fn a_judgment_date_must_be_written_where_its_evidence_is() {
    let (root, annotation) = fixture();
    let cy_m1 = judgment_item(&annotation, &root, "cy-m1", "A");
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let owned = owned_pins(&annotation, &root, &["D1", "D3", "D4"]);
    let pins = pin_slice(&owned);
    // A date that occurs nowhere in the cited evidence.
    let nowhere = judgment_reply(
        "freeze_window",
        "一条判断。",
        "10 月 25 日",
        None,
        &["cy-m1"],
    );
    let batch = JudgmentBatch {
        settled_in_run: std::slice::from_ref(&cy_m1),
        admitted: std::slice::from_ref(&cy_m1),
        current: &[],
        pins: &pins,
    };
    let reject = match validate_judgment_output(&nowhere, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a date outside the cited evidence is refused"),
    };
    assert!(
        reject
            .message
            .contains("does not occur in the cited evidence"),
        "{}",
        reject.message
    );
    // A prefix of a longer number in the cited evidence is not a date.
    let prefix = judgment_reply("freeze_window", "一条判断。", "10 月 2", None, &["xt-k3"]);
    let batch = JudgmentBatch {
        settled_in_run: std::slice::from_ref(&xt_k3),
        admitted: std::slice::from_ref(&xt_k3),
        current: &[],
        pins: &pins,
    };
    let reject = match validate_judgment_output(&prefix, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a numeric prefix is refused"),
    };
    assert!(
        reject.message.contains("part of a longer number"),
        "{}",
        reject.message
    );
}

#[tokio::test]
async fn a_changed_judgment_dates_from_a_prior_runs_document() {
    let (root, annotation) = fixture();
    let (_dir, _store, mind) = mind().await;
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let cy_k4 = judgment_item(&annotation, &root, "cy-k4", "A");
    let owned = owned_pins(&annotation, &root, &["D3", "D10"]);
    let pins = pin_slice(&owned);
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let run_items = [xt_k3.clone(), xt_m4.clone()];
    let d10_digest = owned
        .iter()
        .find(|(id, _, _)| id == "spec.d10")
        .map(|(_, _, digest)| digest.clone())
        .expect("the prior document's pin");
    let current = current(&annotation, "cy-c1", "north_slope_mice", &[&cy_k4]);
    let cy_c2 = judgment_of(&annotation, "cy-c2");
    let reply = judgment_reply(
        "north_slope_mice",
        cy_c2["text"].as_str().expect("a statement"),
        "11 月 21 日",
        Some(current.id()),
        &["xt-k3", "cy-k4"],
    );
    let admitted = [xt_k3, xt_m4, cy_k4];
    let batch = JudgmentBatch {
        settled_in_run: &run_items,
        admitted: &admitted,
        current: std::slice::from_ref(&current),
        pins: &pins,
    };
    let judgments = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the prior-date judgment validates: {reject:?}"),
    };
    let span = judgments[0].as_of_span().expect("the date resolves");
    assert!(span.byte_start < span.byte_end);
    let key = RunKey {
        space_id: mind.row().id.as_str(),
        requester: OWNER,
        run_id: "run_prior_date",
    };
    let settled = match settle_judgments(
        &mind,
        key,
        0,
        &reviewed_judgments(&judgments, &["accept"]),
        &admitted,
    )
    .await
    {
        SpokeResult::Ok(settled) => settled,
        SpokeResult::Reject(reject) => panic!("the prior-date judgment settles: {reject:?}"),
    };
    assert_eq!(settled.len(), 1);
    let record = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one record");
    let evidence: Vec<&str> = record["basis"]["evidence"]
        .as_array()
        .expect("evidence")
        .iter()
        .map(|reference| reference["id"].as_str().expect("an id"))
        .collect();
    assert_eq!(evidence, ["xt-k3", "cy-k4"]);
    let pointer = &record["extensions"]["mindcore"]["as_of_span"];
    assert_eq!(pointer["document_id"], json!("spec.d10"));
    assert_eq!(pointer["version"], json!(1));
    assert_eq!(pointer["digest"], json!(d10_digest));
    assert_eq!(pointer["byte_start"], json!(span.byte_start));
    assert_eq!(pointer["byte_end"], json!(span.byte_end));
}

#[test]
fn the_judgment_payloads_refuse_an_over_bound_batch() {
    let (root, annotation) = fixture();
    let perspective = perspective_of(&annotation, "B");
    let accepted = repeated_judgment_items(MAX_BATCH_ITEMS);
    let batch = JudgmentBatch {
        settled_in_run: &accepted,
        admitted: &accepted,
        current: &[],
        pins: &[],
    };
    assert!(synthesis_payload(&perspective, None, &batch).is_ok());
    let over = repeated_judgment_items(MAX_BATCH_ITEMS + 1);
    let batch = JudgmentBatch {
        settled_in_run: &over,
        admitted: &over,
        current: &[],
        pins: &[],
    };
    let reject = match synthesis_payload(&perspective, None, &batch) {
        SpokeResult::Reject(reject) => reject,
        _ => panic!("an over-bound batch is refused"),
    };
    assert!(
        reject.message.contains("more than the 256"),
        "{}",
        reject.message
    );
    let current: Vec<CurrentJudgment> = (0..MAX_CURRENT_JUDGMENTS)
        .map(|index| {
            CurrentJudgment::new(
                &format!("j{index}"),
                &format!("target_{index}"),
                "one",
                "10 月 25 日",
                Vec::new(),
                Vec::new(),
            )
        })
        .collect();
    let batch = JudgmentBatch {
        settled_in_run: &[],
        admitted: &[],
        current: &current,
        pins: &[],
    };
    assert!(synthesis_payload(&perspective, None, &batch).is_ok());
    let mut over = current;
    over.push(CurrentJudgment::new(
        "j_extra",
        "target_extra",
        "one",
        "10 月 25 日",
        Vec::new(),
        Vec::new(),
    ));
    let batch = JudgmentBatch {
        settled_in_run: &[],
        admitted: &[],
        current: &over,
        pins: &[],
    };
    let reject = match synthesis_payload(&perspective, None, &batch) {
        SpokeResult::Reject(reject) => reject,
        _ => panic!("an over-bound current set is refused"),
    };
    assert!(
        reject.message.contains("more than the 128"),
        "{}",
        reject.message
    );
    drop(root);
}

#[tokio::test]
async fn current_judgments_fail_closed_when_evidence_is_not_admitted() {
    let (_dir, _store, mind, _annotation, _root, _xt_k3, _xt_m4, _owned, _current_id) =
        b_view_current("run_fail_closed").await;
    let reject = match current_judgments(&carrier(&mind), &[]) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a current judgment's missing evidence is refused"),
    };
    assert!(
        reject.message.contains("not admitted to this batch"),
        "{}",
        reject.message
    );
}

#[test]
fn a_synthesis_change_must_name_the_current_judgment() {
    let (root, annotation) = fixture();
    let xt_k3 = judgment_item(&annotation, &root, "xt-k3", "B");
    let xt_m4 = judgment_item(&annotation, &root, "xt-m4", "B");
    let owned = owned_pins(&annotation, &root, &["D3", "D4"]);
    let pins = pin_slice(&owned);
    let items = [xt_k3.clone(), xt_m4.clone()];
    let current = current(&annotation, "xt-c1", "freeze_window", &[&xt_k3, &xt_m4]);
    let batch = JudgmentBatch {
        settled_in_run: &items,
        admitted: &items,
        current: std::slice::from_ref(&current),
        pins: &pins,
    };
    let reply = judgment_reply(
        "freeze_window",
        "按往年封冻时间，11 月 28 日的班次能在封冻前完成。",
        "10 月 25 日",
        None,
        &["xt-k3", "xt-m4"],
    );
    let reject = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a changed synthesis without a supersede is refused"),
    };
    assert!(
        reject.message.contains("without superseding"),
        "{}",
        reject.message
    );
    assert!(reject.message.contains(current.id()), "{}", reject.message);
}

fn collect_members(schema: &Value, members: &mut BTreeSet<String>) {
    match schema {
        Value::Object(map) => {
            if let Some(Value::Object(properties)) = map.get("properties") {
                members.extend(properties.keys().cloned());
            }
            for value in map.values() {
                collect_members(value, members);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_members(item, members);
            }
        }
        _ => {}
    }
}

#[test]
fn the_judgments_role_declares_closed_schemas_without_kind() {
    let schema = judgment_schema();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["judgments"]["maxItems"],
        json!(MAX_JUDGMENTS_PER_BATCH)
    );
    let judgment = &schema["properties"]["judgments"]["items"];
    assert_eq!(judgment["additionalProperties"], false);
    assert_eq!(
        judgment["required"],
        json!(["target", "statement", "as_of", "supersedes", "evidence"])
    );
    assert_eq!(
        judgment["properties"]["evidence"]["maxItems"],
        json!(MAX_JUDGMENT_EVIDENCE)
    );
    let reviewer = judgment_review_schema();
    let mut members = BTreeSet::new();
    collect_members(reviewer, &mut members);
    for forbidden in [
        "target",
        "statement",
        "as_of",
        "supersedes",
        "evidence",
        "kind",
    ] {
        assert!(
            !members.contains(forbidden),
            "the judgment reviewer schema declares {forbidden}"
        );
    }
    assert!(members.contains("content"));
    assert!(members.contains("text"));
    let decision = &reviewer["properties"]["decisions"]["items"];
    assert!(decision.get("oneOf").is_none());
    assert_eq!(decision["additionalProperties"], json!(false));
    assert_eq!(
        decision["required"],
        json!(["index", "action", "reason", "content"])
    );
    assert_eq!(
        decision["properties"]["content"]["type"],
        json!(["object", "null"])
    );
    assert!(SYNTHESIS_PROMPT.contains("current_judgments"));
    assert!(JUDGMENT_REVIEW_PROMPT.contains("no kind"));
}

#[test]
fn an_empty_synthesis_has_an_empty_review_and_payload() {
    let (root, annotation) = fixture();
    let perspective = perspective_of(&annotation, "B");
    let empty: [JudgmentItem; 0] = [];
    let batch = JudgmentBatch {
        settled_in_run: &empty,
        admitted: &empty,
        current: &[],
        pins: &[],
    };
    let judgments = match validate_judgment_output(&json!({ "judgments": [] }), &batch) {
        SpokeResult::Ok(judgments) => judgments,
        SpokeResult::Reject(reject) => panic!("the empty synthesis validates: {reject:?}"),
    };
    assert!(judgments.is_empty());
    let review: Value = serde_json::from_str(&payload_text(synthesis_review_payload(
        &perspective,
        None,
        &batch,
        &judgments,
    )))
    .expect("the payload is JSON");
    assert_eq!(review["judgments"], json!([]));
    let reviewed = match validate_judgment_review(&json!({ "decisions": [] }), &judgments) {
        SpokeResult::Ok(reviewed) => reviewed,
        SpokeResult::Reject(reject) => panic!("the empty review validates: {reject:?}"),
    };
    assert!(reviewed.is_empty());
    let reject = match validate_judgment_review(
        &json!({ "decisions": [{ "index": 0, "action": "accept", "reason": "none" }] }),
        &judgments,
    ) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a decision for no judgment is refused"),
    };
    assert!(
        reject.message.contains("1 decisions for 0 claims"),
        "{}",
        reject.message
    );
    drop(root);
}

#[test]
fn an_unapproved_prior_id_is_refused() {
    let (root, annotation) = fixture();
    let cy_m1 = judgment_item(&annotation, &root, "cy-m1", "A");
    let cy_k4 = judgment_item(&annotation, &root, "cy-k4", "A");
    let owned = owned_pins(&annotation, &root, &["D1", "D10"]);
    let pins = pin_slice(&owned);
    let current = current(&annotation, "cy-c1", "north_slope_mice", &[&cy_k4]);
    let cy_c2 = judgment_of(&annotation, "cy-c2");
    let reply = judgment_reply(
        "north_slope_mice",
        cy_c2["text"].as_str().expect("a statement"),
        "11 月 21 日",
        Some(current.id()),
        &["cy-m1"],
    );
    let batch = JudgmentBatch {
        settled_in_run: &[],
        admitted: std::slice::from_ref(&cy_m1),
        current: std::slice::from_ref(&current),
        pins: &pins,
    };
    let reject = match validate_judgment_output(&reply, &batch) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("an unapproved prior id is refused"),
    };
    assert!(
        reject
            .message
            .contains("not a batch item or a current judgment's citation"),
        "{}",
        reject.message
    );
}

#[test]
fn mixed_document_facts_carry_their_own_dates() {
    let (root, annotation) = fixture();
    let d3 = document_bytes(&root, &annotation, "D3");
    let d4 = document_bytes(&root, &annotation, "D4");
    let d3_digest = blake3::hash(d3.as_bytes()).to_hex().to_string();
    let d4_digest = blake3::hash(d4.as_bytes()).to_hex().to_string();
    let (d3_start, d3_end, d3_text) = span_of(&annotation, "D3", "D3.5");
    let (d4_start, d4_end, d4_text) = span_of(&annotation, "D4", "D4.2");
    let facts = [
        EvidenceRef {
            document_id: "spec.d3".to_owned(),
            version: 1,
            byte_start: d3_start,
            byte_end: d3_end,
            digest: d3_digest.clone(),
        },
        EvidenceRef {
            document_id: "spec.d4".to_owned(),
            version: 1,
            byte_start: d4_start,
            byte_end: d4_end,
            digest: d4_digest.clone(),
        },
    ];
    let d3_date = fixture_access(&annotation, &d3, "D3", "B")
        .date
        .expect("the D3 receipt date");
    let d4_date = fixture_access(&annotation, &d4, "D4", "B")
        .date
        .expect("the D4 receipt date");
    let dates = vec![
        JudgmentDate::new("spec.d3", 1, d3_date.clone()),
        JudgmentDate::new("spec.d4", 1, d4_date.clone()),
    ];
    let pins = [
        PinnedDocument {
            document_id: "spec.d3",
            version: 1,
            digest: &d3_digest,
            bytes: &d3,
        },
        PinnedDocument {
            document_id: "spec.d4",
            version: 1,
            digest: &d4_digest,
            bytes: &d4,
        },
    ];
    let admitted = match AdmittedItem::admit(
        "mixed",
        ItemFamily::Memory,
        "一条记录",
        "10 月 25 日",
        &facts,
        &pins,
    ) {
        SpokeResult::Ok(item) => item,
        SpokeResult::Reject(reject) => panic!("the mixed item admits: {reject:?}"),
    };
    let item = match JudgmentItem::new(admitted, dates, &pins) {
        SpokeResult::Ok(item) => item,
        SpokeResult::Reject(reject) => panic!("the mixed item builds: {reject:?}"),
    };
    let batch = JudgmentBatch {
        settled_in_run: std::slice::from_ref(&item),
        admitted: std::slice::from_ref(&item),
        current: &[],
        pins: &pins,
    };
    let payload: Value = serde_json::from_str(&payload_text(synthesis_payload(
        &perspective_of(&annotation, "B"),
        None,
        &batch,
    )))
    .expect("the payload is JSON");
    let facts = &payload["batch_items"][0]["facts"];
    assert_eq!(facts[0]["document_id"], "spec.d3");
    assert_eq!(facts[0]["version"], 1);
    assert_eq!(facts[0]["document_date"], json!(d3_date.text));
    assert_eq!(facts[0]["text"], json!(d3_text));
    assert_eq!(facts[1]["document_id"], "spec.d4");
    assert_eq!(facts[1]["version"], 1);
    assert_eq!(facts[1]["document_date"], json!(d4_date.text));
    assert_eq!(facts[1]["text"], json!(d4_text));
}

/// One carrier whose cognition records are exactly `records`, keeping the real entry fields.
fn carrier_with_records(mind: &Mind, records: Vec<Value>) -> KnowledgeEntry {
    let mut value = serde_json::to_value(carrier(mind)).expect("the carrier prints");
    value["modules"]["cognition"]["records"] = json!(records);
    serde_json::from_value(value).expect("the carrier parses")
}

/// A marked perspective judgment with missing projection data refuses instead of projecting the
/// malformed record.
fn assert_malformed_projection(carrier: &KnowledgeEntry, admitted: &[JudgmentItem], what: &str) {
    let reject = match current_judgments(carrier, admitted) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(_) => panic!("a marked judgment with {what} fails closed"),
    };
    assert_eq!(
        reject.code,
        SpokeRejectCode::InternalError,
        "{what}: {}",
        reject.message
    );
    assert!(
        reject.message.contains("perspective judgment"),
        "{what}: {}",
        reject.message
    );
}

#[tokio::test]
async fn a_marked_judgment_without_mindcore_metadata_fails_closed() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, _owned, _current_id) =
        b_view_current("run_anchor_metadata").await;
    let items = [xt_k3, xt_m4];
    let valid = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one settled record");
    let mut malformed = valid;
    malformed["extensions"] = json!({});
    let carrier = carrier_with_records(&mind, vec![malformed]);
    assert_malformed_projection(&carrier, &items, "no mindcore metadata");
}

#[tokio::test]
async fn a_marked_judgment_without_statement_or_as_of_fails_closed() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, _owned, _current_id) =
        b_view_current("run_anchor_statement").await;
    let items = [xt_k3, xt_m4];
    let valid = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one settled record");
    for field in ["statement", "as_of"] {
        let mut malformed = valid.clone();
        malformed["extensions"]["mindcore"]
            .as_object_mut()
            .expect("mindcore metadata")
            .remove(field);
        let carrier = carrier_with_records(&mind, vec![malformed]);
        assert_malformed_projection(&carrier, &items, field);
    }
}

#[tokio::test]
async fn a_marked_judgment_without_a_target_fails_closed() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, _owned, _current_id) =
        b_view_current("run_anchor_target").await;
    let items = [xt_k3, xt_m4];
    let valid = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one settled record");
    let mut malformed = valid;
    malformed["target"]
        .as_object_mut()
        .expect("a target")
        .remove("target_id");
    let carrier = carrier_with_records(&mind, vec![malformed]);
    assert_malformed_projection(&carrier, &items, "no target");
}

#[tokio::test]
async fn a_marked_judgment_without_a_record_id_fails_closed() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, _owned, _current_id) =
        b_view_current("run_anchor_id").await;
    let items = [xt_k3, xt_m4];
    let valid = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one settled record");
    let mut malformed = valid;
    malformed
        .as_object_mut()
        .expect("a record")
        .remove("record_id");
    let carrier = carrier_with_records(&mind, vec![malformed]);
    assert_malformed_projection(&carrier, &items, "no record id");
}

#[tokio::test]
async fn an_unmarked_belief_with_partial_mindcore_metadata_is_skipped() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, _owned, _current_id) =
        b_view_current("run_anchor_historical").await;
    let items = [xt_k3, xt_m4];
    let valid = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one settled record");
    let mut historical = valid.clone();
    historical["record_id"] = json!("hist_1");
    historical["q"]["method"] = json!("belief_attribution");
    historical["extensions"] = json!({ "mindcore": {
        "note": "older provenance",
        "supersedes": valid["record_id"],
    } });
    let carrier = carrier_with_records(&mind, vec![valid.clone(), historical]);
    let current = match current_judgments(&carrier, &items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => {
            panic!("an unmarked belief is skipped, not refused: {reject:?}")
        }
    };
    assert_eq!(current.len(), 1);
    assert_eq!(
        current[0].id(),
        valid["record_id"].as_str().expect("a record id")
    );
}

#[tokio::test]
async fn an_unmarked_belief_without_extensions_is_skipped() {
    let (_dir, _store, mind, _annotation, _root, xt_k3, xt_m4, _owned, _current_id) =
        b_view_current("run_anchor_plain").await;
    let items = [xt_k3, xt_m4];
    let valid = carrier_records(&carrier(&mind))
        .into_iter()
        .next()
        .expect("one settled record");
    let mut historical = valid.clone();
    historical["record_id"] = json!("hist_2");
    historical["q"]["method"] = json!("belief_attribution");
    historical["extensions"] = json!({});
    let carrier = carrier_with_records(&mind, vec![valid.clone(), historical]);
    let current = match current_judgments(&carrier, &items) {
        SpokeResult::Ok(current) => current,
        SpokeResult::Reject(reject) => panic!("an unmarked belief is skipped: {reject:?}"),
    };
    assert_eq!(current.len(), 1);
    assert_eq!(
        current[0].id(),
        valid["record_id"].as_str().expect("a record id")
    );
}
