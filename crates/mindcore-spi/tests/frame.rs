#[test]
fn memory_item_preserves_provenance_in_wire_round_trip() {
    use mindcore_spi::frame_binding::FrameItem;
    use serde_json::json;

    let item = FrameItem::Memory {
        record_id: "record".into(),
        body: json!({"text": "remember"}),
        version: 7,
        anchor: json!({"source_id": "source"}),
    };
    let value = serde_json::to_value(&item).unwrap();
    assert_eq!(value["source"], "memory");
    assert_eq!(value["version"], 7);
    assert_eq!(value["anchor"]["source_id"], "source");
    assert_eq!(serde_json::from_value::<FrameItem>(value).unwrap(), item);
}

/// A frame serialized before the procedure slot still reads: the absent procedure part is empty
/// and the one Phase 1A `m1` meter figure is the hard part it metered (SPS).
#[test]
fn a_phase_1a_frame_deserializes_with_an_empty_procedure_part() {
    use mindcore_spi::MindFrame;
    use serde_json::json;

    let phase_1a = json!({
        "m0": "mind",
        "m1": [{"collection": "c", "entry_id": "e", "section_id": "s", "kind": "rule", "body": "keep"}],
        "m2": [],
        "m_delta": "",
        "mod_hints": [],
        "completeness_flags": {
            "rule_overflow": false, "overflow_halt": false, "overflowed_rule_ids": [],
            "overflow_needed_tokens": 0, "overflow_budget": 0, "conflict_pending": false,
            "conflict_ids": [], "suppressed": [], "unanchored": [], "truncated": [],
            "token_meter": {
                "total": 100, "min_reserve": 0, "m0": 4, "m1": 12,
                "m2": 0, "m_delta": 0, "m2_remain": 0
            }
        },
        "watermark": {
            "memory_snapshot": [], "memory_vectors": [], "grant_snapshot": "g",
            "knowledge_rev": 0, "projection": [], "document_heads": [],
            "now": "2026-01-01T00:00:00Z"
        },
        "host_ext_keys": []
    });
    let frame: MindFrame = serde_json::from_value(phase_1a).expect("a Phase 1A frame still reads");
    assert!(frame.m1_proc.is_empty());
    assert_eq!(frame.completeness_flags.token_meter.m1_hard, 12);
    assert_eq!(frame.completeness_flags.token_meter.m1_proc, 0);
    let round_trip: MindFrame =
        serde_json::from_value(serde_json::to_value(&frame).unwrap()).expect("the upgraded frame");
    assert_eq!(round_trip, frame);
    assert_eq!(round_trip.m1, frame.m1);
}
