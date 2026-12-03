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
