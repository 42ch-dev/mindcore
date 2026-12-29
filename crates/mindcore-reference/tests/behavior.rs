use mindcore_reference::{
    probe::{probe, CognitiveMod, HostConfig, ProbeFeatures, ProbeInput, ReadPath},
    render, render_pack,
};
use mindcore_spi::{
    Delivered, Epistemic, HostSelection, MindFrame, Route, RouteDegrade, RoutedPack, RouterIdentity,
};
use serde_json::{json, Value};
use std::process::Command;

fn frame() -> MindFrame {
    serde_json::from_value(json!({
        "m0": "identity",
        "m1": [{"collection":"rules", "entry_id":"r", "section_id":"s", "kind":"hard", "body":{"text":"whole hard rule"}}],
        "m1_proc": [],
        "m2": [
            {"source":"memory", "record_id":"m", "body":{"text":"evidence"}, "version":7, "anchor":{"source_id":"origin", "extensions":{"mindcore":{"quote_span":{"start":1,"end":5}}}}},
            {"source":"knowledge", "collection":"c", "entry_id":"e", "section_id":"s"}
        ],
        "m_delta": "", "mod_hints": [],
        "completeness_flags": {"rule_overflow":false,"overflow_halt":false,"overflowed_rule_ids":[],"overflow_needed_tokens":0,"overflow_budget":0,"conflict_pending":false,"conflict_ids":[],"suppressed":[],"unanchored":[],"truncated":[],"token_meter":{"total":0,"min_reserve":0,"m0":0,"m1_hard":0,"m1_proc":0,"m2":0,"m_delta":0,"m2_remain":0}},
        "watermark":{"memory_snapshot":[],"memory_vectors":[],"grant_snapshot":"g","knowledge_rev":0,"projection":[],"document_heads":[],"now":"2026-01-01T00:00:00Z"},
        "host_ext_keys":[]
    })).unwrap()
}

#[test]
fn evidence_keeps_whole_rules_and_only_real_anchors() {
    let output = render(&frame());
    let lines: Vec<_> = output.lines().collect();
    let rule: Value = serde_json::from_str(lines[1]).unwrap();
    let memory: Value = serde_json::from_str(lines[2]).unwrap();
    let knowledge: Value = serde_json::from_str(lines[3]).unwrap();
    assert_eq!(rule["body"]["text"], "whole hard rule");
    assert_eq!(memory["source_id"], "origin");
    assert_eq!(memory["quote_span"], json!({"start":1,"end":5}));
    assert_eq!(memory["version"], 7);
    assert_eq!(knowledge["anchor_status"], "unavailable");
    for key in ["source_id", "quote_span", "version"] {
        assert!(knowledge.get(key).is_none());
    }
}

#[test]
fn anchored_knowledge_renders_present_anchor_fields() {
    let mut frame = frame();
    frame.m2[1] = serde_json::from_value(json!({
        "source": "knowledge",
        "collection": "c",
        "entry_id": "e",
        "section_id": "s",
        "source_id": "docs/e.md",
        "quote_span": {"byte_start": 4, "byte_end": 18, "span_digest": "0123456789abcdef0123456789abcdef"},
        "version": 3
    }))
    .unwrap();
    let output = render(&frame);
    let lines: Vec<_> = output.lines().collect();
    let knowledge: Value = serde_json::from_str(lines[3]).unwrap();
    assert_eq!(knowledge["anchor_status"], "present");
    assert_eq!(knowledge["source_id"], "docs/e.md");
    assert_eq!(
        knowledge["quote_span"],
        json!({"byte_start": 4, "byte_end": 18, "span_digest": "0123456789abcdef0123456789abcdef"})
    );
    assert_eq!(knowledge["version"], 3);
}

#[test]
fn partial_or_malformed_knowledge_anchors_render_unavailable() {
    let cases = [
        // Empty source_id
        json!({
            "source": "knowledge",
            "collection": "c",
            "entry_id": "e",
            "section_id": "s",
            "source_id": "",
            "quote_span": {"byte_start": 0, "byte_end": 4, "span_digest": "abcd"},
            "version": 1
        }),
        // Non-object quote_span
        json!({
            "source": "knowledge",
            "collection": "c",
            "entry_id": "e",
            "section_id": "s",
            "source_id": "docs/e.md",
            "quote_span": "not-an-object",
            "version": 1
        }),
        // Missing version
        json!({
            "source": "knowledge",
            "collection": "c",
            "entry_id": "e",
            "section_id": "s",
            "source_id": "docs/e.md",
            "quote_span": {"byte_start": 0, "byte_end": 4, "span_digest": "abcd"}
        }),
    ];
    for case in cases {
        let mut frame = frame();
        frame.m2[1] = serde_json::from_value(case.clone()).unwrap();
        let output = render(&frame);
        let lines: Vec<_> = output.lines().collect();
        let knowledge: Value = serde_json::from_str(lines[3]).unwrap();
        assert_eq!(knowledge["anchor_status"], "unavailable", "case: {case}");
        if case["quote_span"].is_string() {
            assert!(
                knowledge.get("quote_span").is_none(),
                "non-object quote_span must be omitted: {knowledge}"
            );
        }
        if case["source_id"] == "" {
            assert!(
                knowledge.get("source_id").is_none(),
                "empty source_id must be omitted: {knowledge}"
            );
        }
    }
}

/// I-000511: a typed `conversation_ref`/`manual_note` memory anchor is anchored under the shared
/// provenance classification even though it carries no file `quote_span`; a malformed document
/// anchor still renders unavailable.
#[test]
fn attribution_memory_anchors_render_present_and_invalid_documents_unavailable() {
    for (source_id, namespace) in [
        (
            "conversation:conv_42",
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_42",
                "turn_id": "turn_7",
                "message_id": "msg_3",
            }),
        ),
        (
            "manual:operator_7",
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "kept",
            }),
        ),
    ] {
        let mut frame = frame();
        frame.m2[0] = serde_json::from_value(json!({
            "source": "memory",
            "record_id": "m_attribution",
            "body": {"text": "evidence"},
            "version": 3,
            "anchor": {
                "schema_version": 1,
                "source_id": source_id,
                "extensions": {"mindcore": namespace},
            }
        }))
        .unwrap();
        let output = render(&frame);
        let memory: Value = serde_json::from_str(output.lines().nth(2).unwrap()).unwrap();
        assert_eq!(memory["anchor_status"], "present", "kind: {namespace}");
        assert_eq!(memory["source_id"], source_id);
    }

    let mut frame = frame();
    frame.m2[0] = serde_json::from_value(json!({
        "source": "memory",
        "record_id": "m_invalid",
        "body": {"text": "evidence"},
        "version": 3,
        "anchor": {
            "schema_version": 1,
            "source_id": "docs/invalid",
            "extensions": {"mindcore": {"provenance_kind": "document_span", "quote_span": {}}},
        }
    }))
    .unwrap();
    let output = render(&frame);
    let memory: Value = serde_json::from_str(output.lines().nth(2).unwrap()).unwrap();
    assert_eq!(memory["anchor_status"], "unavailable");
}

#[test]
fn procedures_render_after_the_hard_part_and_before_evidence() {
    let mut frame = frame();
    frame.m1_proc.push(
        serde_json::from_value(json!({
            "collection": "rules",
            "entry_id": "r",
            "section_id": "p",
            "kind": "procedure",
            "position": 10,
            "byte_size": 14,
            "oversized": false,
            "body": {"text": "do it this way"},
            "handle": {
                "collection": "rules", "entry_id": "r", "version": 1,
                "section_id": "p", "byte_start": 10, "byte_end": 24,
                "span_digest": "0123456789abcdef0123456789abcdef"
            }
        }))
        .unwrap(),
    );
    let output = render(&frame);
    let lines: Vec<_> = output.lines().collect();
    let rule = lines
        .iter()
        .position(|line| line.contains("whole hard rule"))
        .unwrap();
    let procedure = lines
        .iter()
        .position(|line| line.contains("do it this way"))
        .unwrap();
    let evidence = lines
        .iter()
        .position(|line| line.contains("evidence"))
        .unwrap();
    assert!(rule < procedure && procedure < evidence);
}

#[test]
fn halt_renders_only_hard_part_even_with_evidence_present() {
    let mut frame = frame();
    frame.completeness_flags.overflow_halt = true;
    let output = render(&frame);
    assert!(output.contains("whole hard rule"));
    assert!(!output.contains("evidence"));
    assert!(!output.contains("anchor_status"));
}

#[test]
fn empty_unified_fields_keep_the_existing_golden_output() {
    let legacy = serde_json::to_value(frame()).unwrap();
    assert!(legacy.get("cognition").is_none());
    assert!(legacy.get("fact_knowledge").is_none());
    assert!(legacy["completeness_flags"]
        .get("retrieval_readiness")
        .is_none());
    assert_eq!(
        render(&frame()),
        concat!(
            "[Confirmed Evidence & Hard Boundaries]\n",
            "{\"body\":{\"text\":\"whole hard rule\"},\"collection\":\"rules\",\"entry_id\":\"r\",\"kind\":\"hard\",\"section_id\":\"s\"}\n",
            "{\"anchor_status\":\"present\",\"body\":{\"text\":\"evidence\"},\"quote_span\":{\"end\":5,\"start\":1},\"record_id\":\"m\",\"source_id\":\"origin\",\"version\":7}\n",
            "{\"anchor_status\":\"unavailable\",\"collection\":\"c\",\"entry_id\":\"e\",\"section_id\":\"s\"}\n",
        )
    );
}

#[test]
fn cognition_and_fact_knowledge_render_deterministically_when_present() {
    let mut frame = frame();
    frame.cognition = Some(json!({
        "mind_state_id": "identity",
        "holder_entry_id": "carrier"
    }));
    frame.fact_knowledge = vec![serde_json::from_value(json!({
        "source": "knowledge",
        "collection": "c",
        "entry_id": "fact.a",
        "section_id": "",
        "source_id": "docs/fact.md",
        "quote_span": {"byte_start": 0, "byte_end": 4, "span_digest": "0"},
        "version": 2
    }))
    .unwrap()];

    let output = render(&frame);
    assert_eq!(render(&frame), output, "rendering is deterministic");
    let lines: Vec<_> = output.lines().collect();
    let cognition = lines
        .iter()
        .position(|line| *line == "[Cognition]")
        .unwrap();
    assert_eq!(
        lines[cognition + 1],
        "{\"holder_entry_id\":\"carrier\",\"mind_state_id\":\"identity\"}"
    );
    let facts = lines
        .iter()
        .position(|line| *line == "[Admitted Fact Knowledge]")
        .unwrap();
    let fact: Value = serde_json::from_str(lines[facts + 1]).unwrap();
    assert_eq!(fact["entry_id"], "fact.a");
    assert_eq!(fact["anchor_status"], "present");
    let evidence = lines
        .iter()
        .position(|line| line.contains("evidence"))
        .unwrap();
    assert!(cognition < facts && facts + 1 < evidence);

    let pack = RoutedPack {
        frame: frame.clone(),
        route: Some(route(Epistemic::Tentative)),
        host_selections: vec![host_selection()],
        delivery: vec![
            Delivered::Host(0),
            Delivered::Ranked(1),
            Delivered::Ranked(0),
        ],
        route_degrade: None,
    };
    let packed = render_pack(&pack);
    assert_eq!(render_pack(&pack), packed);
    assert!(packed.contains("[Cognition]"));
    assert!(packed.contains("[Admitted Fact Knowledge]"));

    frame.completeness_flags.overflow_halt = true;
    let halted = render(&frame);
    assert_eq!(
        halted,
        concat!(
            "[Confirmed Evidence & Hard Boundaries]\n",
            "{\"body\":{\"text\":\"whole hard rule\"},\"collection\":\"rules\",\"entry_id\":\"r\",\"kind\":\"hard\",\"section_id\":\"s\"}\n",
        )
    );
    assert!(!halted.contains("[Cognition]"));
    assert!(!halted.contains("[Admitted Fact Knowledge]"));
    assert!(!halted.contains("fact.a"));
}

#[test]
fn process_fixture() {
    if std::env::var_os("MINDCORE_RENDER_CHILD").is_some() {
        println!(
            "RENDER:{}",
            serde_json::to_string(&render(&frame())).unwrap()
        );
        println!(
            "RENDER_PACK:{}",
            serde_json::to_string(&render_pack(&pack(Epistemic::Tentative))).unwrap()
        );
    }
}

#[test]
fn independent_processes_render_identical_bytes() {
    let run = || {
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "process_fixture", "--nocapture"])
            .env("MINDCORE_RENDER_CHILD", "1")
            .output()
            .unwrap();
        assert!(output.status.success());
        let output = String::from_utf8(output.stdout).unwrap();
        let line = |prefix: &str| {
            output
                .lines()
                .find(|line| line.starts_with(prefix))
                .unwrap()
                .to_owned()
        };
        (line("RENDER:"), line("RENDER_PACK:"))
    };
    assert_eq!(run(), run());
}

struct Vitals;
impl CognitiveMod for Vitals {
    fn project_vitals(&self) -> Vec<f64> {
        vec![0.5]
    }
}

#[test]
fn probe_uses_only_host_inputs_and_projected_vitals() {
    let input = ProbeInput {
        query: "red blue",
        candidates: &["red green red"],
        recent_turns: &["blue white"],
        host_flag: true,
        cognitive_mod: None,
    };
    let config = HostConfig::default();
    let features = probe(&input, &config);
    assert_eq!(
        (features.candidate_overlap, features.recent_overlap),
        (1, 1)
    );
    assert!(features.host_flag);
    assert!(!features.always_active);
    assert_eq!(features.vitals, None);
    let projected = ProbeInput {
        cognitive_mod: Some(&Vitals),
        ..input
    };
    let features = probe(
        &projected,
        &HostConfig {
            always_active: true,
        },
    );
    assert_eq!(features.vitals, Some(vec![0.5]));
    assert!(features.always_active);
}

fn host_selection() -> HostSelection {
    HostSelection {
        prefix: "named".to_owned(),
        record_id: "h".to_owned(),
        revision: 3,
        anchor: json!({
            "source_id": "host-origin",
            "extensions": {"mindcore": {"quote_span": {"start": 2, "end": 4}}},
        }),
        summary: "a caller-admitted record".to_owned(),
        subitems: vec![1],
    }
}

fn route(epistemic: Epistemic) -> Route {
    Route {
        router: RouterIdentity {
            provider_id: "local".to_owned(),
            model_id: "router".to_owned(),
            model_version: "1".to_owned(),
            contract_digest: "digest".to_owned(),
        },
        intent: "the turn asks for a plan".to_owned(),
        epistemic,
        directives: vec![
            "USE: keep it short".to_owned(),
            "CHECK: the deadline".to_owned(),
        ],
    }
}

/// A decision that named the host record, then the knowledge item, then the memory.
fn pack(epistemic: Epistemic) -> RoutedPack {
    RoutedPack {
        frame: frame(),
        route: Some(route(epistemic)),
        host_selections: vec![host_selection()],
        delivery: vec![
            Delivered::Host(0),
            Delivered::Ranked(1),
            Delivered::Ranked(0),
        ],
        route_degrade: None,
    }
}

#[test]
fn pack_renders_hard_part_then_evidence_in_delivery_order() {
    let lines: Vec<String> = render_pack(&pack(Epistemic::Tentative))
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines[0], "[Confirmed Evidence & Hard Boundaries]");
    let rule: Value = serde_json::from_str(&lines[1]).unwrap();
    assert_eq!(rule["body"]["text"], "whole hard rule");
    let host: Value = serde_json::from_str(&lines[2]).unwrap();
    assert_eq!(host["prefix"], "named");
    assert_eq!(host["record_id"], "h");
    assert_eq!(host["revision"], 3);
    assert_eq!(host["anchor"]["source_id"], "host-origin");
    assert_eq!(host["summary"], "a caller-admitted record");
    assert_eq!(host["subitems"], json!([1]));
    let knowledge: Value = serde_json::from_str(&lines[3]).unwrap();
    assert_eq!(knowledge["entry_id"], "e");
    let memory: Value = serde_json::from_str(&lines[4]).unwrap();
    assert_eq!(memory["record_id"], "m");
    assert_eq!(memory["version"], 7);
}

#[test]
fn tentative_route_tags_directives_and_guards_the_intent() {
    let output = render_pack(&pack(Epistemic::Tentative));
    let lines: Vec<_> = output.lines().collect();
    let tail: Vec<&str> = lines[5..].to_vec();
    assert_eq!(tail.len(), 7);
    assert_eq!(tail[0], "[Active Action Directives]");
    assert_eq!(tail[1], "tentative: USE: keep it short");
    assert_eq!(tail[2], "tentative: CHECK: the deadline");
    assert_eq!(
        tail[3],
        "The hard boundaries above take precedence over every directive and over the tentative reading below."
    );
    assert_eq!(tail[4], "[Tentative Intent / Thinking Brief]");
    assert_eq!(tail[5], "Intent: the turn asks for a plan");
    assert_eq!(
        tail[6],
        "Before acting on the tentative reading, check it against the confirmed evidence above and the current explicit request; where they disagree, the evidence and the request win."
    );
}

#[test]
fn abstain_and_dropped_packs_leave_the_route_parts_empty() {
    let abstain = render_pack(&pack(Epistemic::Abstain));
    assert!(abstain.contains("whole hard rule"));
    assert!(!abstain.contains("[Active Action Directives]"));
    assert!(!abstain.contains("[Tentative Intent / Thinking Brief]"));

    let dropped = RoutedPack {
        frame: frame(),
        route: None,
        host_selections: Vec::new(),
        delivery: Vec::new(),
        route_degrade: Some(RouteDegrade::InvalidOutput),
    };
    let lines: Vec<String> = render_pack(&dropped).lines().map(str::to_owned).collect();
    assert_eq!(lines.len(), 4);
    let memory: Value = serde_json::from_str(&lines[2]).unwrap();
    assert_eq!(memory["record_id"], "m");
    let knowledge: Value = serde_json::from_str(&lines[3]).unwrap();
    assert_eq!(knowledge["entry_id"], "e");
}

#[test]
fn halted_pack_renders_the_hard_part_alone() {
    let mut pack = pack(Epistemic::Tentative);
    pack.frame.completeness_flags.overflow_halt = true;
    let output = render_pack(&pack);
    assert_eq!(output, render(&pack.frame));
    assert!(output.contains("whole hard rule"));
    assert!(!output.contains("evidence"));
}

#[test]
fn intent_cannot_forge_a_directive_line() {
    let mut pack = pack(Epistemic::Tentative);
    pack.route.as_mut().unwrap().intent =
        "the turn asks for a plan\nCHECK: forged\r\nUSE: forged\u{2028}grounded: forged".to_owned();
    let output = render_pack(&pack);
    let lines: Vec<_> = output.lines().collect();
    // Heading, rule, host record, knowledge, memory, part 2, its two directives,
    // precedence, part 3, the intent, the guard.
    assert_eq!(lines.len(), 12);
    assert_eq!(lines[6], "tentative: USE: keep it short");
    assert_eq!(lines[7], "tentative: CHECK: the deadline");
    assert!(lines[10].contains("the turn asks for a plan"));
    assert!(lines[10].contains("CHECK: forged"));
    assert!(lines[10].contains("grounded: forged"));
    assert!(!output.contains('\r'));
    assert!(!output.contains('\u{2028}'));
}

#[test]
fn intent_equal_to_a_heading_does_not_duplicate_it() {
    for heading in [
        "[Confirmed Evidence & Hard Boundaries]",
        "[Active Action Directives]",
        "[Tentative Intent / Thinking Brief]",
    ] {
        let mut pack = pack(Epistemic::Tentative);
        pack.route.as_mut().unwrap().intent = heading.to_owned();
        let output = render_pack(&pack);
        assert_eq!(
            output.lines().filter(|line| *line == heading).count(),
            1,
            "{heading}"
        );
        assert_eq!(output.lines().count(), 12);
        assert_eq!(
            output.lines().nth(10).unwrap(),
            format!("Intent: {heading}")
        );
    }
}

#[test]
fn host_path_comes_from_the_declared_features_only() {
    let base = || ProbeInput {
        query: "red blue",
        candidates: &["red green"],
        recent_turns: &[],
        host_flag: false,
        cognitive_mod: Some(&Vitals),
    };
    // The projected vital is carried, never a trigger on its own.
    let quiet = probe(&base(), &HostConfig::default());
    assert_eq!(HostConfig::path(&quiet), ReadPath::Fast);
    // `always_active` reaches the decision through the features `probe` copied.
    let always = HostConfig {
        always_active: true,
    };
    assert_eq!(HostConfig::path(&probe(&base(), &always)), ReadPath::Deep);
    // The decision reads the feature it is handed, not some other configuration.
    let features = ProbeFeatures {
        candidate_overlap: 4,
        recent_overlap: 2,
        host_flag: false,
        always_active: true,
        vitals: None,
    };
    assert_eq!(HostConfig::path(&features), ReadPath::Deep);
    assert_eq!(
        HostConfig::path(&ProbeFeatures {
            always_active: false,
            ..features
        }),
        ReadPath::Fast
    );
    // The explicit host flag and an empty overlap each open the deep path.
    let flagged = ProbeInput {
        host_flag: true,
        ..base()
    };
    assert_eq!(
        HostConfig::path(&probe(&flagged, &HostConfig::default())),
        ReadPath::Deep
    );
    let unmatched = ProbeInput {
        query: "nothing",
        ..base()
    };
    assert_eq!(
        HostConfig::path(&probe(&unmatched, &HostConfig::default())),
        ReadPath::Deep
    );
}
