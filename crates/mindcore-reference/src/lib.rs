//! Optional host-side conventions over the frame contract.

pub mod probe;

use mindcore_spi::{frame_binding::FrameItem, MindFrame};
use serde_json::json;
use std::fmt::Write;

/// Render the hard rules, soft procedures and admitted evidence without consulting external state.
pub fn render(frame: &MindFrame) -> String {
    let mut text = String::from("[Confirmed Evidence & Hard Boundaries]\n");
    for rule in &frame.m1 {
        writeln!(text, "{}", json!(rule)).unwrap();
    }
    for procedure in &frame.m1_proc {
        writeln!(text, "{}", json!(procedure)).unwrap();
    }
    if frame.completeness_flags.overflow_halt {
        return text;
    }
    for item in &frame.m2 {
        match item {
            FrameItem::Memory {
                record_id,
                body,
                version,
                anchor,
            } => {
                let anchor_status = if anchor
                    .get("source_id")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|source_id| !source_id.is_empty())
                    && anchor
                        .pointer("/extensions/mindcore/quote_span")
                        .is_some_and(serde_json::Value::is_object)
                {
                    "present"
                } else {
                    "unavailable"
                };
                writeln!(
                    text,
                    "{}",
                    json!({
                        "record_id": record_id,
                        "body": body,
                        "source_id": anchor.get("source_id"),
                        "quote_span": anchor.pointer("/extensions/mindcore/quote_span"),
                        "version": version,
                        "anchor_status": anchor_status,
                    })
                )
                .unwrap();
            }
            FrameItem::Knowledge {
                collection,
                entry_id,
                section_id,
            } => {
                writeln!(
                    text,
                    "{}",
                    json!({
                        "collection": collection,
                        "entry_id": entry_id,
                        "section_id": section_id,
                        "anchor_status": "unavailable",
                    })
                )
                .unwrap();
            }
        }
    }
    text
}
