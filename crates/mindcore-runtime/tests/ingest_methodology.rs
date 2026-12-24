//! The built-in `mindcore-source-memory-v1` methodology: its recorded versions, its closed output
//! schemas and the anchor validation both production roles answer to.
//!
//! A role reply is validated against the exact admitted chunk it was prompted with: another chunk
//! id, a span outside the chunk, a span the pinned bytes do not carry, a member the schema does not
//! declare, a missing or repeated decision and a replacement anchor all refuse here, before any
//! proposal exists.

use std::collections::BTreeSet;

use mindcore_runtime::ingest::methodology::{
    extract_request, extractor_schema, is_supported, methodology, review_request, reviewer_schema,
    validate_extractor_output, validate_reviewer_output, ReviewAction, EXTRACTOR_PROMPT,
    MAX_CLAIMS_PER_CHUNK, REVIEWER_PROMPT,
};
use mindcore_runtime::ingest::IngestChunk;
use mindcore_spi::CognitiveTaskKind;
use serde_json::{json, Value};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};

const DOCUMENT: &str = "first line\nsecond line\nthird line\n";
const CHUNK_ID: &str = "chunk_test";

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

/// The one admitted chunk of `DOCUMENT` under its exact span and digest.
fn chunk() -> IngestChunk {
    IngestChunk {
        chunk_id: CHUNK_ID.to_owned(),
        document_id: "spec.alpha".to_owned(),
        version: 1,
        ordinal: 0,
        start: 0,
        end: DOCUMENT.len() as u64,
        digest: blake3::hash(DOCUMENT.as_bytes()).to_hex().to_string(),
        state: "declared".to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    }
}

/// One extractor claim for the second line, `11..22` of the document.
fn claim(kind: &str, text: &str, chunk_id: &str, start: u64, end: u64) -> Value {
    json!({
        "kind": kind,
        "content": { "text": text },
        "anchor": { "chunk_id": chunk_id, "byte_start": start, "byte_end": end },
    })
}

fn extractor_reply(claims: Vec<Value>) -> Value {
    json!({ "claims": claims })
}

fn reviewer_reply(decisions: Vec<Value>) -> Value {
    json!({ "decisions": decisions })
}

fn decide(index: u32, action: &str, reason: &str) -> Value {
    json!({ "index": index, "action": action, "reason": reason })
}

#[test]
fn the_builtin_methodology_records_its_three_versions() {
    let built_in = methodology();
    assert_eq!(built_in.methodology_version, "mindcore-source-memory-v1");
    assert_eq!(built_in.prompt_version, 1);
    assert_eq!(built_in.chunk_version, "utf8-lines-v1");
    assert!(is_supported("mindcore-source-memory-v1"));
    // A version is admitted only by its exact name: no prefix, case or suffix variant passes, so a
    // run can never record a methodology whose prompts it does not carry.
    for other in [
        "",
        "mindcore-source-memory",
        "mindcore-source-memory-v2",
        "Mindcore-Source-Memory-V1",
    ] {
        assert!(
            !is_supported(other),
            "{other:?} is not the built-in version"
        );
    }
}

#[test]
fn each_role_names_its_own_task_kind_prompt_and_schema() {
    let extract = extract_request("{}");
    assert_eq!(extract.task_kind, CognitiveTaskKind::IngestExtract);
    assert_eq!(extract.system_prompt, EXTRACTOR_PROMPT);
    assert_eq!(extract.output_schema, extractor_schema());
    assert_eq!(
        serde_json::to_value(CognitiveTaskKind::IngestExtract).expect("the kind serializes"),
        json!("ingest_extract")
    );

    let review = review_request("{}");
    assert_eq!(review.task_kind, CognitiveTaskKind::IngestReview);
    assert_eq!(review.system_prompt, REVIEWER_PROMPT);
    assert_eq!(review.output_schema, reviewer_schema());
    assert_eq!(
        serde_json::to_value(CognitiveTaskKind::IngestReview).expect("the kind serializes"),
        json!("ingest_review")
    );
    assert_ne!(extract.task_kind, review.task_kind);
    assert_ne!(extract.system_prompt, review.system_prompt);
}

#[test]
fn both_schemas_are_closed_and_the_reviewer_cannot_supply_an_anchor() {
    for schema in [extractor_schema(), reviewer_schema()] {
        assert_eq!(schema["additionalProperties"], json!(false));
    }
    assert_eq!(
        extractor_schema()["properties"]["claims"]["maxItems"],
        json!(32)
    );
    assert_eq!(
        extractor_schema()["properties"]["claims"]["items"]["additionalProperties"],
        json!(false)
    );

    let mut members = BTreeSet::new();
    collect_members(reviewer_schema(), &mut members);
    assert!(
        !members.contains("anchor"),
        "the reviewer schema declares no anchor member: {members:?}"
    );
    assert!(!members.contains("chunk_id") && !members.contains("byte_start"));
    for declared in ["index", "action", "reason", "kind", "content"] {
        assert!(members.contains(declared), "{declared} is declared");
    }

    // One closed decision object: enum action and nullable replacement members, with no
    // oneOf/const construct that strict structured-output providers refuse.
    let decision = &reviewer_schema()["properties"]["decisions"]["items"];
    assert_eq!(decision["type"], json!("object"));
    assert_eq!(decision["additionalProperties"], json!(false));
    assert_eq!(
        decision["required"],
        json!(["index", "action", "reason", "kind", "content"])
    );
    assert_eq!(
        decision["properties"]["action"],
        json!({ "type": "string", "enum": ["accept", "reject", "revise"] })
    );
    assert_eq!(
        decision["properties"]["kind"],
        json!({ "type": ["string", "null"], "minLength": 1 })
    );
    assert_eq!(
        decision["properties"]["content"],
        json!({
            "type": ["object", "null"],
            "properties": { "text": { "type": "string", "minLength": 1 } },
            "required": ["text"],
            "additionalProperties": false,
        })
    );
    assert!(!contains_key(reviewer_schema(), "oneOf"));
    assert!(!contains_key(reviewer_schema(), "const"));
}

/// Whether a schema contains `key` at any depth.
fn contains_key(schema: &Value, key: &str) -> bool {
    match schema {
        Value::Object(members) => {
            members.contains_key(key) || members.values().any(|child| contains_key(child, key))
        }
        Value::Array(items) => items.iter().any(|item| contains_key(item, key)),
        _ => false,
    }
}

/// Every property name a schema declares, at any depth.
fn collect_members(schema: &Value, members: &mut BTreeSet<String>) {
    match schema {
        Value::Object(object) => {
            for (key, child) in object {
                if key == "properties" {
                    if let Value::Object(properties) = child {
                        members.extend(properties.keys().cloned());
                    }
                }
                collect_members(child, members);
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
fn an_anchored_claim_resolves_to_its_exact_subrange() {
    // The second line of the document: `first line\n` ends at 11 and `second line\n` at 23.
    let claims = ok(validate_extractor_output(
        &extractor_reply(vec![claim("requirement", "second line", CHUNK_ID, 11, 22)]),
        &chunk(),
        DOCUMENT,
    ));
    assert_eq!(claims.len(), 1);
    let claim = &claims[0];
    assert_eq!(claim.index, 0);
    assert_eq!(claim.kind, "requirement");
    assert_eq!(claim.text, "second line");
    assert_eq!(claim.anchor.document_id, "spec.alpha");
    assert_eq!(claim.anchor.version, 1);
    assert_eq!(claim.anchor.chunk_id, CHUNK_ID);
    assert_eq!((claim.anchor.byte_start, claim.anchor.byte_end), (11, 22));
    assert_eq!(
        claim.anchor.digest,
        blake3::hash(&DOCUMENT.as_bytes()[11..22])
            .to_hex()
            .to_string(),
        "the anchor digest is the subrange's own digest, not the chunk's"
    );
    assert_ne!(claim.anchor.digest, chunk().digest);
}

#[test]
fn an_empty_extraction_is_a_valid_extractor_reply() {
    let claims = ok(validate_extractor_output(
        &extractor_reply(Vec::new()),
        &chunk(),
        DOCUMENT,
    ));
    assert!(claims.is_empty());
}

#[test]
fn an_unknown_extractor_member_refuses_the_whole_reply() {
    for (reply, member) in [
        (json!({ "claims": [], "rationale": "because" }), "rationale"),
        (
            extractor_reply(vec![json!({
                "kind": "requirement",
                "content": { "text": "second line" },
                "anchor": { "chunk_id": CHUNK_ID, "byte_start": 11, "byte_end": 22 },
                "confidence": 0.9,
            })]),
            "confidence",
        ),
        (
            extractor_reply(vec![json!({
                "kind": "requirement",
                "content": { "text": "second line", "language": "en" },
                "anchor": { "chunk_id": CHUNK_ID, "byte_start": 11, "byte_end": 22 },
            })]),
            "language",
        ),
        (
            extractor_reply(vec![json!({
                "kind": "requirement",
                "content": { "text": "second line" },
                "anchor": { "chunk_id": CHUNK_ID, "byte_start": 11, "byte_end": 22, "line": 2 },
            })]),
            "line",
        ),
    ] {
        let reject = refused(validate_extractor_output(&reply, &chunk(), DOCUMENT));
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert!(
            reject.message.contains(member),
            "{} does not name {member}",
            reject.message
        );
    }
}

#[test]
fn a_claim_anchoring_to_another_chunk_refuses() {
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim(
                "requirement",
                "second line",
                "chunk_other",
                0,
                5,
            )]),
            &chunk(),
            DOCUMENT,
        ),
        "chunk_other",
    );
}

#[test]
fn a_claim_anchor_cannot_stretch_outside_its_chunk() {
    // The same document cut to its second line: a claim spanning the first line is outside it.
    let mut narrower = chunk();
    narrower.start = 11;
    narrower.end = 23;
    narrower.digest = blake3::hash(&DOCUMENT.as_bytes()[11..23])
        .to_hex()
        .to_string();
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "both lines", CHUNK_ID, 0, 22)]),
            &narrower,
            DOCUMENT,
        ),
        "falls outside the chunk",
    );
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "past the end", CHUNK_ID, 11, 24)]),
            &narrower,
            DOCUMENT,
        ),
        "falls outside the chunk",
    );
    // A span the narrower chunk does carry is admitted.
    assert_eq!(
        ok(validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "second line", CHUNK_ID, 11, 22)]),
            &narrower,
            DOCUMENT,
        ))
        .len(),
        1
    );
}

#[test]
fn an_empty_or_split_span_refuses() {
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "nothing", CHUNK_ID, 11, 11)]),
            &chunk(),
            DOCUMENT,
        ),
        "empty",
    );
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "inverted", CHUNK_ID, 22, 11)]),
            &chunk(),
            DOCUMENT,
        ),
        "runs backwards",
    );
    // Byte 11 of `first line\n` is an ASCII boundary; 24 would be past the document's own bytes.
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "past the end", CHUNK_ID, 30, 40)]),
            &chunk(),
            DOCUMENT,
        ),
        "falls outside the chunk",
    );
}

#[test]
fn a_claim_on_a_later_chunk_anchors_in_document_absolute_bytes() {
    // `abcdefghij` sits at 5..15. Offsets counted from the chunk's first byte would also land
    // inside the chunk's span here, so only the absolute reading of `5..10` yields `abcde`.
    let document = "00000abcdefghij00000";
    let later = IngestChunk {
        chunk_id: CHUNK_ID.to_owned(),
        document_id: "spec.alpha".to_owned(),
        version: 1,
        ordinal: 1,
        start: 5,
        end: 15,
        digest: blake3::hash(&document.as_bytes()[5..15])
            .to_hex()
            .to_string(),
        state: "declared".to_owned(),
        extractor_digest: None,
        reviewer_digest: None,
        reason: None,
    };
    let claims = ok(validate_extractor_output(
        &extractor_reply(vec![claim("requirement", "abcde", CHUNK_ID, 5, 10)]),
        &later,
        document,
    ));
    assert_eq!(
        (claims[0].anchor.byte_start, claims[0].anchor.byte_end),
        (5, 10)
    );
    assert_eq!(
        claims[0].anchor.digest,
        blake3::hash(b"abcde").to_hex().to_string(),
        "the anchor resolves document bytes, not the chunk's first five"
    );
    assert_ne!(
        claims[0].anchor.digest,
        blake3::hash(b"fghij").to_hex().to_string()
    );

    // Chunk-relative coordinates refuse: 0..5 starts before the chunk's own span.
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(vec![claim("requirement", "abcde", CHUNK_ID, 0, 5)]),
            &later,
            document,
        ),
        "falls outside the chunk",
    );
}

#[test]
fn a_span_must_fall_on_the_utf8_boundaries_of_a_multibyte_document() {
    // `日` is 0..3, `本` 3..6, `語` 6..9, the newline 9..10 and `テ` 10..13.
    let document = "日本語\nテキスト\n";
    let whole = IngestChunk {
        chunk_id: CHUNK_ID.to_owned(),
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
    };
    for (start, end) in [(0, 4), (1, 3), (2, 5), (10, 12)] {
        assert_invalid(
            validate_extractor_output(
                &extractor_reply(vec![claim("requirement", "split", CHUNK_ID, start, end)]),
                &whole,
                document,
            ),
            "UTF-8 boundaries",
        );
    }
    // Adjacent code-point boundaries resolve to exactly those bytes.
    for (start, end, bytes) in [(0, 3, "日"), (3, 6, "本"), (6, 9, "語"), (10, 13, "テ")] {
        let claims = ok(validate_extractor_output(
            &extractor_reply(vec![claim("requirement", bytes, CHUNK_ID, start, end)]),
            &whole,
            document,
        ));
        assert_eq!(
            claims[0].anchor.digest,
            blake3::hash(bytes.as_bytes()).to_hex().to_string(),
            "the span {start}..{end} resolves {bytes:?}"
        );
    }
}

#[test]
fn bytes_that_are_not_the_admitted_chunk_refuse() {
    // The chunk digest no longer matches the bytes handed in: a reply is never validated against
    // material the journal does not carry.
    assert_invalid(
        validate_extractor_output(
            &extractor_reply(Vec::new()),
            &chunk(),
            "another document entirely\n",
        ),
        "does not carry the chunk's byte span",
    );
    let mut tampered = chunk();
    tampered.digest = blake3::hash(b"not this").to_hex().to_string();
    assert_invalid(
        validate_extractor_output(&extractor_reply(Vec::new()), &tampered, DOCUMENT),
        "digest does not match",
    );
}

#[test]
fn more_than_thirty_two_claims_for_one_chunk_refuse() {
    let claims = (0..=MAX_CLAIMS_PER_CHUNK)
        .map(|_| claim("requirement", "second line", CHUNK_ID, 11, 22))
        .collect();
    assert_invalid(
        validate_extractor_output(&extractor_reply(claims), &chunk(), DOCUMENT),
        "more than the 32",
    );
    let admitted = (0..MAX_CLAIMS_PER_CHUNK)
        .map(|_| claim("requirement", "second line", CHUNK_ID, 11, 22))
        .collect();
    assert_eq!(
        ok(validate_extractor_output(
            &extractor_reply(admitted),
            &chunk(),
            DOCUMENT
        ))
        .len(),
        MAX_CLAIMS_PER_CHUNK
    );
}

#[test]
fn the_reviewer_decides_every_claim_exactly_once() {
    let claims = two_claims();
    let reviewed = ok(validate_reviewer_output(
        &reviewer_reply(vec![
            decide(1, "reject", "the chunk states a preference"),
            decide(0, "accept", "the chunk states it"),
        ]),
        &claims,
    ));
    assert_eq!(reviewed.len(), 2);
    assert_eq!(reviewed[0].claim.index, 0);
    assert_eq!(reviewed[0].action, ReviewAction::Accept);
    assert_eq!(reviewed[0].kind, "requirement");
    assert_eq!(reviewed[0].text, "second line");
    assert_eq!(reviewed[0].reason, "the chunk states it");
    assert_eq!(reviewed[1].action, ReviewAction::Reject);

    // A missing decision, a repeated index, an index the chunk never yielded and a short list all
    // refuse: exactly one decision per claim, no more and no less.
    assert_invalid(
        validate_reviewer_output(&reviewer_reply(vec![decide(0, "accept", "a")]), &claims),
        "1 decisions for 2 claims",
    );
    assert_invalid(
        validate_reviewer_output(
            &reviewer_reply(vec![decide(0, "accept", "a"), decide(0, "accept", "b")]),
            &claims,
        ),
        "more than once",
    );
    assert_invalid(
        validate_reviewer_output(
            &reviewer_reply(vec![decide(0, "accept", "a"), decide(2, "accept", "b")]),
            &claims,
        ),
        "did not yield",
    );
}

#[test]
fn a_review_decision_the_schema_does_not_declare_refuses() {
    let claims = two_claims();
    // A reviewer that supplies or moves an anchor is refused, even inside the same chunk: the
    // anchor belongs to the extractor, so a changed anchor never survives review.
    for anchor in [
        json!({ "chunk_id": CHUNK_ID, "byte_start": 0, "byte_end": 10 }),
        json!({ "chunk_id": "chunk_other", "byte_start": 11, "byte_end": 22 }),
        json!({ "chunk_id": CHUNK_ID, "byte_start": 11, "byte_end": 22 }),
    ] {
        let reply = reviewer_reply(vec![
            json!({ "index": 0, "action": "revise", "reason": "truer", "content": { "text": "second line" }, "anchor": anchor }),
            decide(1, "accept", "fine"),
        ]);
        assert_invalid(validate_reviewer_output(&reply, &claims), "anchor");
    }
    // Unknown members refuse at the reply and at a claim's own content too.
    assert_invalid(
        validate_reviewer_output(
            &json!({
                "decisions": [decide(0, "accept", "a"), decide(1, "accept", "b")],
                "summary": "done",
            }),
            &claims,
        ),
        "summary",
    );
    assert_invalid(
        validate_reviewer_output(
            &reviewer_reply(vec![
                json!({ "index": 0, "action": "revise", "reason": "truer", "content": { "text": "second line", "confidence": 1 } }),
                decide(1, "accept", "fine"),
            ]),
            &claims,
        ),
        "confidence",
    );
}

#[test]
fn a_revise_replaces_only_the_kind_and_the_text() {
    let claims = two_claims();
    let reviewed = ok(validate_reviewer_output(
        &reviewer_reply(vec![
            json!({ "index": 0, "action": "revise", "reason": "the chunk states it as a fact", "kind": "fact", "content": { "text": "The second line exists." } }),
            decide(1, "accept", "fine"),
        ]),
        &claims,
    ));
    assert_eq!(reviewed[0].action, ReviewAction::Revise);
    assert_eq!(reviewed[0].kind, "fact");
    assert_eq!(reviewed[0].text, "The second line exists.");
    assert_eq!(reviewed[0].reason, "the chunk states it as a fact");
    assert_eq!(
        reviewed[0].claim.anchor, claims[0].anchor,
        "a revise keeps the extractor's anchor"
    );

    // A revise that replaces only the text keeps the extracted kind.
    let text_only = ok(validate_reviewer_output(
        &reviewer_reply(vec![
            json!({ "index": 0, "action": "revise", "reason": "truer", "content": { "text": "Second line." } }),
            decide(1, "accept", "fine"),
        ]),
        &claims,
    ));
    assert_eq!(text_only[0].kind, "requirement");
    assert_eq!(text_only[0].text, "Second line.");
}

#[test]
fn a_revise_needs_a_replacement_and_accept_reject_forbid_one() {
    let claims = two_claims();
    for (decision, expected) in [
        (
            json!({ "index": 0, "action": "revise", "reason": "truer" }),
            "no replacement text",
        ),
        (
            json!({ "index": 0, "action": "revise", "reason": "truer", "content": { "text": "  " } }),
            "empty replacement text",
        ),
        (
            json!({ "index": 0, "action": "revise", "reason": "truer", "kind": " ", "content": { "text": "fine" } }),
            "no kind",
        ),
        (
            json!({ "index": 0, "action": "accept", "content": { "text": "rewritten" }, "reason": "a" }),
            "does not revise",
        ),
        (
            json!({ "index": 0, "action": "reject", "kind": "fact", "reason": "a" }),
            "does not revise",
        ),
        (
            json!({ "index": 0, "action": "accept", "reason": "  " }),
            "no reason",
        ),
        (
            json!({ "index": 0, "action": "promote", "reason": "a" }),
            "does not match the closed schema",
        ),
    ] {
        assert_invalid(
            validate_reviewer_output(
                &reviewer_reply(vec![decision, decide(1, "accept", "fine")]),
                &claims,
            ),
            expected,
        );
    }
}

#[test]
fn a_review_decision_accepts_omitted_or_null_replacements() {
    let claims = two_claims();
    // The closed schema declares nullable replacement members: an explicit null carries no
    // replacement, exactly like an omitted member, so old and new replies decode alike.
    let accepted = ok(validate_reviewer_output(
        &reviewer_reply(vec![
            json!({ "index": 0, "action": "accept", "reason": "ok", "kind": null, "content": null }),
            json!({ "index": 1, "action": "reject", "reason": "no", "kind": null, "content": null }),
        ]),
        &claims,
    ));
    assert_eq!(accepted[0].kind, "requirement");
    assert_eq!(accepted[0].text, "second line");
    assert_eq!(accepted[0].action, ReviewAction::Accept);
    assert_eq!(accepted[1].action, ReviewAction::Reject);

    // A revise with `kind: null` keeps the extracted kind; its replacement text stays required.
    let revised = ok(validate_reviewer_output(
        &reviewer_reply(vec![
            json!({ "index": 0, "action": "revise", "reason": "truer", "kind": null, "content": { "text": "Second line." } }),
            decide(1, "accept", "fine"),
        ]),
        &claims,
    ));
    assert_eq!(revised[0].kind, "requirement");
    assert_eq!(revised[0].text, "Second line.");

    // An accept that omits both replacement members is still admitted: replay compatibility.
    let omitted = ok(validate_reviewer_output(
        &reviewer_reply(vec![decide(0, "accept", "ok"), decide(1, "accept", "fine")]),
        &claims,
    ));
    assert_eq!(omitted[0].kind, "requirement");
    assert_eq!(omitted[0].text, "second line");

    // Cross-field guards stay intact: accept/reject refuse a non-null replacement, revise needs
    // non-null replacement text, and a required member still refuses null.
    for (decision, expected) in [
        (
            json!({ "index": 0, "action": "accept", "reason": "ok", "content": { "text": "rewritten" } }),
            "does not revise",
        ),
        (
            json!({ "index": 0, "action": "reject", "reason": "no", "kind": "fact" }),
            "does not revise",
        ),
        (
            json!({ "index": 0, "action": "revise", "reason": "truer", "content": null }),
            "no replacement text",
        ),
        (
            json!({ "index": 0, "action": "accept", "reason": null }),
            "does not match the closed schema",
        ),
    ] {
        assert_invalid(
            validate_reviewer_output(
                &reviewer_reply(vec![decision, decide(1, "accept", "fine")]),
                &claims,
            ),
            expected,
        );
    }
}

/// Two anchored claims of the same chunk, as the extractor already validated them.
fn two_claims() -> Vec<mindcore_runtime::ingest::methodology::ValidatedClaim> {
    ok(validate_extractor_output(
        &extractor_reply(vec![
            claim("requirement", "second line", CHUNK_ID, 11, 22),
            claim("note", "third line", CHUNK_ID, 23, 33),
        ]),
        &chunk(),
        DOCUMENT,
    ))
}
