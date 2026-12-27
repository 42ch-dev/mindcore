//! The `mindcore` carrier's wire guarantees: the frame keeps its hard part and its procedure part
//! apart across the carrier, and the feature list names only what the extension phase serves.

use chrono::{DateTime, Utc};
use serde_json::json;

use mindcore_spi::frame::{
    CompletenessFlags, FrameProcedure, MindFrame, ProcedureHandle, TokenMeter, Watermark,
};
use mindcore_spi::frame_binding::FrameRule;

/// AC: the frame carrier preserves the hard/procedure split — `m1` and `m1_proc` stay two arrays,
/// the meter reports each part separately, and a Phase 1A frame (no procedure part) still decodes.
#[test]
fn the_frame_carrier_keeps_the_hard_and_procedure_parts_apart() {
    let now: DateTime<Utc> = DateTime::parse_from_rfc3339("2026-12-04T00:00:00Z")
        .expect("a frozen instant")
        .with_timezone(&Utc);
    let frame = MindFrame {
        m0: "scene".to_owned(),
        m1: vec![FrameRule {
            collection: "mind:spc_wren".to_owned(),
            entry_id: "spec.rules".to_owned(),
            section_id: Some("rule".to_owned()),
            kind: "policy".to_owned(),
            body: json!({ "text": "keep 30 days" }),
        }],
        m1_proc: vec![FrameProcedure {
            collection: "mind:spc_wren".to_owned(),
            entry_id: "spec.runbook".to_owned(),
            section_id: "step".to_owned(),
            kind: "procedure".to_owned(),
            position: 0,
            byte_size: 21,
            oversized: false,
            body: json!({ "text": "rotate the key" }).into(),
            handle: ProcedureHandle {
                collection: "mind:spc_wren".to_owned(),
                entry_id: "spec.runbook".to_owned(),
                version: 3,
                section_id: "step".to_owned(),
                byte_start: 40,
                byte_end: 61,
                span_digest: "0".repeat(32),
            },
        }],
        m2: Vec::new(),
        m_delta: String::new(),
        mod_hints: Vec::new(),
        completeness_flags: CompletenessFlags {
            token_meter: TokenMeter {
                total: 9,
                min_reserve: 1,
                m0: 1,
                m1_hard: 3,
                m1_proc: 2,
                m2: 0,
                m_delta: 0,
                m2_remain: 3,
            },
            ..CompletenessFlags::default()
        },
        watermark: Watermark {
            memory_snapshot: Vec::new(),
            memory_vectors: Vec::new(),
            grant_snapshot: "1".to_owned(),
            knowledge_rev: 1,
            projection: Vec::new(),
            document_heads: Vec::new(),
            now,
        },
        host_ext_keys: Vec::new(),
        cognition: None,
        fact_knowledge: Vec::new(),
    };

    let carried = serde_json::to_value(&frame).expect("the frame serializes onto the carrier");
    assert_eq!(
        carried["m1"].as_array().map(Vec::len),
        Some(1),
        "the hard part travels in m1"
    );
    assert_eq!(
        carried["m1_proc"].as_array().map(Vec::len),
        Some(1),
        "the procedure part travels in m1_proc"
    );
    let meter = &carried["completeness_flags"]["token_meter"];
    assert_eq!(meter["m1_hard"], json!(3));
    assert_eq!(meter["m1_proc"], json!(2));
    assert_eq!(
        serde_json::from_value::<MindFrame>(carried).expect("the carrier decodes"),
        frame,
        "a frame round-trips through the carrier unchanged"
    );

    let mut phase1a = serde_json::to_value(&frame).expect("the frame serializes");
    phase1a
        .as_object_mut()
        .expect("a frame object")
        .remove("m1_proc");
    let decoded: MindFrame = serde_json::from_value(phase1a).expect("a Phase 1A frame decodes");
    assert!(
        decoded.m1_proc.is_empty(),
        "an absent procedure part is an empty one, never a hard part"
    );
}

/// AC: the host declares only the carriers it serves, under `extensions.mindcore.features`, and
/// every declared name is one this extension phase actually receives.
#[test]
fn the_feature_list_names_only_the_served_carriers() {
    let features = mindcore_runtime::spoke::carrier::features();
    let declared = features.as_array().expect("features is an array");
    let names: Vec<&str> = declared
        .iter()
        .map(|feature| feature.as_str().expect("a feature name"))
        .collect();
    assert_eq!(names, mindcore_runtime::spoke::carrier::FEATURES);
    for served in [
        "batch",
        "knowledge.assemble_mind_frame",
        "knowledge.document_ref",
        "knowledge.history",
        "knowledge.read_container_view",
        "knowledge.source_anchor",
        "knowledge.spec_delete",
        "knowledge.span_handles",
        "knowledge.view_levels",
        "knowledge.write_receipt",
    ] {
        assert!(names.contains(&served), "{served} is declared");
    }
    assert_eq!(
        names.len(),
        mindcore_runtime::spoke::carrier::FEATURES.len(),
        "the declared list is exactly the served carriers"
    );
}

/// AC: the Memory carrier parses the full document quote span into a pinned handle and rejects an
/// incomplete (legacy `{start, end}`) shape as unverifiable rather than guessing coordinates.
#[test]
fn the_memory_carrier_parses_a_full_quote_span_and_rejects_a_legacy_one() {
    use mindcore_runtime::spoke::carrier::MemoryAnchorCarrier;

    let full = json!({
        "document_ref": { "collection": "mind:spc_wren", "entry_id": "spec.rules" },
        "version": 3,
        "section_id": "note",
        "byte_start": 10,
        "byte_end": 40,
        "span_digest": "0123456789abcdef0123456789abcdef",
    });
    let carrier = MemoryAnchorCarrier::from_quote_span(&full).expect("the full shape parses");
    let handle = carrier.handle();
    assert_eq!(handle.document.collection, "mind:spc_wren");
    assert_eq!(handle.document.entry_id, "spec.rules");
    assert_eq!(handle.version, 3);
    assert_eq!(handle.section, "note");
    assert_eq!(handle.span, 10..40);
    assert_eq!(handle.span_digest, "0123456789abcdef0123456789abcdef");

    let legacy = json!({ "start": 0, "end": 1 });
    assert!(
        MemoryAnchorCarrier::from_quote_span(&legacy).is_none(),
        "a legacy minimal span names no document and stays unverifiable"
    );

    let mut partial = full.clone();
    partial
        .as_object_mut()
        .expect("an object")
        .remove("span_digest");
    assert!(
        MemoryAnchorCarrier::from_quote_span(&partial).is_none(),
        "an incomplete full shape is not a trusted anchor"
    );
}
