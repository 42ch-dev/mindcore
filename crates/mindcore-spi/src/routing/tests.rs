//! The routing contract's tests: the frozen artefacts, the envelope bytes, the
//! codec refusals and every validator refusal.

use super::*;
use crate::CognitiveTaskKind;
use serde_json::{json, Value};
use spoke_operations::SpokeResult;

fn record(id: &str, summary: &str, subitems: Option<usize>) -> RecallRecord {
    RecallRecord {
        record_id: id.to_string(),
        revision: 7,
        anchor: json!({ "kind": "memory_record", "id": id }),
        summary: summary.to_string(),
        subitems,
    }
}

fn budget() -> RecallSelectionBudget {
    RecallSelectionBudget {
        max_total_items: 3,
        max_subitems_per_group: 2,
        max_directives: 2,
    }
}

fn request<'a>(groups: Vec<RecallGroup<'a>>) -> RecallEnvelopeRequest<'a> {
    RecallEnvelopeRequest {
        active_holder_label: "the holder",
        addressed_to_label: None,
        mind_vitals: vec![("mood", "steady")],
        already_injected: vec!["mem_2"],
        groups,
        ranked_prefix: "R",
        recent_turns: vec!["a turn"],
        current_input: "what did we agree?",
        budget: budget(),
    }
}

fn groups<'a>() -> Vec<RecallGroup<'a>> {
    vec![
        RecallGroup {
            prefix: "A",
            kind: RouteGroupKind::Text,
            records: vec![record("mem_1", "a promise", None)],
        },
        RecallGroup {
            prefix: "B",
            kind: RouteGroupKind::Structured,
            records: vec![
                record("mem_2", "the north gate", Some(2)),
                record("mem_3", "a route", Some(1)),
            ],
        },
    ]
}

fn encoded() -> (EphemeralShortIdCodec, RecallEnvelope) {
    let mut codec = EphemeralShortIdCodec::default();
    let envelope = codec
        .encode(request(groups()))
        .expect("the envelope encodes");
    (codec, envelope)
}

fn answer(epistemic: &str, directives: Value, selections: Value) -> String {
    json!({
        "intent": "answer from the north gate",
        "epistemic": epistemic,
        "directives": directives,
        "selections": selections,
    })
    .to_string()
}

fn validate(output: &str) -> Result<ActiveRecallDecision, DecisionRefusal> {
    let (codec, _) = encoded();
    validate_recall_decision(output, codec.table(), &budget(), CONTRACT_DIGEST)
}

#[test]
fn the_frozen_artefacts_recompute_the_sealed_contract_digest() {
    assert_eq!(PROMPT_SKELETON.len(), 2190);
    assert_eq!(DECISION_SCHEMA_TEMPLATE.len(), 875);
    assert_eq!(VALIDATOR_VERSION.len(), 28);
    let digest = match contract_digest() {
        SpokeResult::Ok(digest) => digest,
        SpokeResult::Reject(reject) => panic!("the digest computes: {}", reject.message),
    };
    assert_eq!(digest, CONTRACT_DIGEST);
}

#[test]
fn the_envelope_replaces_every_stable_id_with_a_handle() {
    let (codec, envelope) = encoded();
    assert_eq!(envelope.groups[0].items[0].handle, "A0");
    assert_eq!(envelope.groups[1].items[0].handle, "B0");
    assert_eq!(envelope.groups[1].items[1].handle, "B1");
    assert_eq!(envelope.already_injected, ["B0"]);
    assert_eq!(envelope.groups[1].items[0].summary, "the north gate");

    let entry = codec.table().get("B0").expect("B0 resolves");
    assert_eq!(entry.record_id, "mem_2");
    assert_eq!(entry.revision, 7);
    assert_eq!(
        entry.anchor,
        json!({ "kind": "memory_record", "id": "mem_2" })
    );

    let wire = serde_json::to_string(&envelope).expect("the envelope serializes");
    for (_, entry) in codec.table().entries() {
        assert!(
            !wire.contains(&entry.record_id),
            "{} leaked into the envelope",
            entry.record_id
        );
    }
}

#[test]
fn a_group_prefix_is_one_letter_and_unique() {
    let mut codec = EphemeralShortIdCodec::default();
    let long_prefix = vec![RecallGroup {
        prefix: "AB",
        kind: RouteGroupKind::Text,
        records: vec![record("mem_1", "a promise", None)],
    }];
    assert_eq!(
        codec.encode(request(long_prefix)).unwrap_err(),
        CodecRefusal::NotALetterPrefix
    );

    let repeated = vec![
        RecallGroup {
            prefix: "A",
            kind: RouteGroupKind::Text,
            records: vec![record("mem_1", "a promise", None)],
        },
        RecallGroup {
            prefix: "A",
            kind: RouteGroupKind::Structured,
            records: vec![record("mem_2", "the north gate", Some(1))],
        },
    ];
    assert_eq!(
        codec.encode(request(repeated)).unwrap_err(),
        CodecRefusal::DuplicatePrefix
    );
    assert!(
        codec.table().is_empty(),
        "a refused request admits no handle"
    );
}

#[test]
fn the_instantiated_schema_enumerates_the_handles_and_the_budget() {
    let (codec, _) = encoded();
    let schema = decision_schema(codec.table(), &budget());
    let selections = &schema["properties"]["selections"];
    assert_eq!(selections["maxItems"].as_u64(), Some(3));
    assert_eq!(
        selections["items"]["properties"]["id"]["pattern"],
        json!("^(A0|B0|B1)$")
    );
    assert_eq!(
        selections["items"]["properties"]["items"]["maxItems"].as_u64(),
        Some(2)
    );
    assert_eq!(
        schema["properties"]["directives"]["maxItems"].as_u64(),
        Some(2)
    );
    assert_eq!(
        schema["required"],
        json!(["intent", "epistemic", "directives", "selections"])
    );

    let generous = RecallSelectionBudget {
        max_total_items: 9,
        ..budget()
    };
    assert_eq!(
        decision_schema(codec.table(), &generous)["properties"]["selections"]["maxItems"].as_u64(),
        Some(3),
        "the item bound never exceeds the handles sent"
    );
}

#[test]
fn a_valid_decision_is_accepted() {
    let decision = validate(&answer(
        "grounded",
        json!(["USE: the north gate"]),
        json!([{ "id": "B0", "items": [0, 1] }, { "id": "A0" }]),
    ))
    .expect("the decision validates");
    assert_eq!(decision.epistemic, Epistemic::Grounded);
    assert_eq!(decision.selections.len(), 2);
    assert_eq!(decision.selections[0].items, Some(vec![0, 1]));
    assert_eq!(
        decision.selections[1].items, None,
        "an absent items property stays absent"
    );
}

#[test]
fn an_abstention_is_an_empty_selection() {
    let decision =
        validate(&answer("abstain", json!([]), json!([]))).expect("an abstention validates");
    assert_eq!(decision.epistemic, Epistemic::Abstain);
}

#[test]
fn output_outside_the_schema_is_refused() {
    let long_intent = "x".repeat(INTENT_MAX_CHARS + 1);
    for output in [
        "not json".to_string(),
        json!({ "intent": "an answer" }).to_string(),
        json!({
            "intent": "an answer",
            "epistemic": "grounded",
            "directives": [],
            "selections": [{ "id": "A0" }],
            "extra": 1,
        })
        .to_string(),
        json!({
            "intent": "an answer",
            "epistemic": "certain",
            "directives": [],
            "selections": [{ "id": "A0" }],
        })
        .to_string(),
        json!({
            "intent": "an answer",
            "epistemic": "grounded",
            "directives": [],
            "selections": [{ "id": "A0", "items": [-1] }],
        })
        .to_string(),
        json!({
            "intent": "an answer",
            "epistemic": "grounded",
            "directives": [],
            "selections": [{ "id": "A0", "items": null }],
        })
        .to_string(),
        json!({
            "intent": long_intent,
            "epistemic": "grounded",
            "directives": [],
            "selections": [{ "id": "A0" }],
        })
        .to_string(),
    ] {
        assert_eq!(
            validate(&output).unwrap_err(),
            DecisionRefusal::InvalidOutput,
            "{output}"
        );
    }
}

#[test]
fn a_handle_outside_the_table_is_refused() {
    assert_eq!(
        validate(&answer("grounded", json!([]), json!([{ "id": "Z0" }]))).unwrap_err(),
        DecisionRefusal::UnknownHandle
    );
}

#[test]
fn a_sub_item_outside_the_record_is_refused() {
    assert_eq!(
        validate(&answer(
            "grounded",
            json!([]),
            json!([{ "id": "B0", "items": [2] }])
        ))
        .unwrap_err(),
        DecisionRefusal::SubItemOutOfRange
    );
}

#[test]
fn items_on_a_text_record_is_refused_even_when_empty() {
    for items in [json!([0]), json!([])] {
        assert_eq!(
            validate(&answer(
                "grounded",
                json!([]),
                json!([{ "id": "A0", "items": items }])
            ))
            .unwrap_err(),
            DecisionRefusal::ItemsOnTextGroup,
            "{items}"
        );
    }
}

#[test]
fn the_per_call_budget_is_enforced() {
    let over_items = json!([
        { "id": "A0" },
        { "id": "B0" },
        { "id": "B1" },
        { "id": "A0" }
    ]);
    assert_eq!(
        validate(&answer("grounded", json!([]), over_items)).unwrap_err(),
        DecisionRefusal::OverTotalItems
    );

    // Each selection's own sub-item list fits `max_subitems_per_group`; the
    // sum across one group's selections does not.
    let spread = json!([
        { "id": "B0", "items": [0, 1] },
        { "id": "B1", "items": [0] }
    ]);
    assert_eq!(
        validate(&answer("grounded", json!([]), spread)).unwrap_err(),
        DecisionRefusal::OverGroupSubitems
    );

    let directives = json!([
        "USE: the north gate",
        "AVOID: the south road",
        "CHECK: which gate"
    ]);
    assert_eq!(
        validate(&answer("grounded", directives, json!([{ "id": "A0" }]))).unwrap_err(),
        DecisionRefusal::OverDirectives
    );
}

#[test]
fn the_schema_item_limit_never_exceeds_the_handles_sent() {
    let mut codec = EphemeralShortIdCodec::default();
    codec
        .encode(request(vec![RecallGroup {
            prefix: "A",
            kind: RouteGroupKind::Text,
            records: vec![record("mem_1", "a promise", None)],
        }]))
        .expect("the envelope encodes");
    let budget = RecallSelectionBudget {
        max_total_items: 2,
        ..budget()
    };
    let repeated = answer(
        "grounded",
        json!([]),
        json!([{ "id": "A0" }, { "id": "A0" }]),
    );
    assert_eq!(
        validate_recall_decision(&repeated, codec.table(), &budget, CONTRACT_DIGEST).unwrap_err(),
        DecisionRefusal::OverTotalItems,
        "one handle admits one selection even under a budget of two"
    );
}

#[test]
fn a_directive_outside_the_grammar_is_refused() {
    for directive in [
        "DO: something",
        "USE: a",
        "USE the gate",
        "CHECK: two\nlines",
        "CHECK: two\rlines",
        "CHECK: two\u{2028}lines",
        "CHECK: two\u{2029}lines",
    ] {
        assert_eq!(
            validate(&answer(
                "grounded",
                json!([directive]),
                json!([{ "id": "A0" }])
            ))
            .unwrap_err(),
            DecisionRefusal::MalformedDirective,
            "{directive}"
        );
    }

    let longest = format!("USE: {}", "x".repeat(80));
    assert!(validate(&answer(
        "grounded",
        json!([longest]),
        json!([{ "id": "A0" }])
    ))
    .is_ok());
    let too_long = format!("USE: {}", "x".repeat(81));
    assert_eq!(
        validate(&answer(
            "grounded",
            json!([too_long]),
            json!([{ "id": "A0" }])
        ))
        .unwrap_err(),
        DecisionRefusal::MalformedDirective
    );
}

#[test]
fn the_grammar_counts_utf16_code_units() {
    // ECMA-262's `.` without the `u` flag counts UTF-16 code units, so one
    // non-BMP character is two of them.
    for accepted in [
        format!("USE: {}", "\u{1f600}"),
        format!("USE: {}\u{1f600}", "x".repeat(78)),
    ] {
        assert!(
            validate(&answer(
                "grounded",
                json!([accepted]),
                json!([{ "id": "A0" }])
            ))
            .is_ok(),
            "{accepted}"
        );
    }

    // 79 + 2 = 81 code units, one over the bound though only 80 scalars.
    let over = format!("USE: {}\u{1f600}", "x".repeat(79));
    assert_eq!(
        validate(&answer("grounded", json!([over]), json!([{ "id": "A0" }]))).unwrap_err(),
        DecisionRefusal::MalformedDirective
    );
}

#[test]
fn the_abstention_and_selection_pair_must_agree() {
    assert_eq!(
        validate(&answer("abstain", json!([]), json!([{ "id": "A0" }]))).unwrap_err(),
        DecisionRefusal::AbstainWithSelection
    );
    for epistemic in ["grounded", "tentative"] {
        assert_eq!(
            validate(&answer(epistemic, json!([]), json!([]))).unwrap_err(),
            DecisionRefusal::ClaimWithoutSelection
        );
    }
}

#[test]
fn a_decision_under_another_contract_is_refused() {
    let (codec, _) = encoded();
    let output = answer("grounded", json!([]), json!([{ "id": "A0" }]));
    assert_eq!(
        validate_recall_decision(&output, codec.table(), &budget(), &"0".repeat(64)).unwrap_err(),
        DecisionRefusal::ContractDigestMismatch
    );
}

#[test]
fn route_is_a_wire_task_kind() {
    assert_eq!(
        serde_json::to_value(CognitiveTaskKind::Route).expect("the kind serializes"),
        json!("route")
    );
}

#[test]
fn the_frozen_contract_names_no_consumer_key() {
    let template: Value =
        serde_json::from_str(DECISION_SCHEMA_TEMPLATE.trim_end()).expect("the template is JSON");
    let mut keys = Vec::new();
    collect_keys(&template, &mut keys);
    for key in keys {
        assert!(
            !["domain_id", "routing_hints", "profile_id", "host_profile"].contains(&key.as_str()),
            "{key}"
        );
    }
}

fn collect_keys(value: &Value, keys: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                keys.push(key.clone());
                collect_keys(value, keys);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_keys(item, keys);
            }
        }
        _ => {}
    }
}
