use mindcore_reference::{
    probe::{probe, CognitiveMod, HostConfig, ProbeInput},
    render,
};
use mindcore_spi::MindFrame;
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
fn process_fixture() {
    if std::env::var_os("MINDCORE_RENDER_CHILD").is_some() {
        println!(
            "RENDER:{}",
            serde_json::to_string(&render(&frame())).unwrap()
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
        let stdout = String::from_utf8(output.stdout).unwrap();
        stdout
            .lines()
            .find(|line| line.starts_with("RENDER:"))
            .unwrap()
            .to_owned()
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
