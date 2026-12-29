//! Optional host-side conventions over the frame and pack contracts.
//!
//! Rendering is deterministic for a given frame and pack, with no hidden state.
//!
//! Rendering belongs to the host: [`render`] and [`render_pack`] are a pure
//! reference a host may call or replace. They read only the structures they are
//! handed, so the same input yields byte-identical text in every run.

pub mod probe;

use mindcore_spi::{
    frame_binding::FrameItem, Delivered, Epistemic, HostSelection, MindFrame, RoutedPack,
};
use serde_json::json;
use std::borrow::Cow;
use std::fmt::Write;

/// Part 1: the frame's fixed, non-selectable part.
const EVIDENCE_HEADING: &str = "[Confirmed Evidence & Hard Boundaries]";
/// Part 2: the route's hints.
const DIRECTIVES_HEADING: &str = "[Active Action Directives]";
/// Part 3: the route's reading of the turn and the check that qualifies it.
const INTENT_HEADING: &str = "[Tentative Intent / Thinking Brief]";
/// The registered carrier's derived cognition, rendered only when present.
const COGNITION_HEADING: &str = "[Cognition]";
/// Admitted fact Knowledge entries, rendered only when present.
const FACT_KNOWLEDGE_HEADING: &str = "[Admitted Fact Knowledge]";
/// The one line stating that a directive never overrides part 1.
const PRECEDENCE: &str = "The hard boundaries above take precedence over every directive and over the tentative reading below.";
/// The reverse grounding check: prompt text, enforceable only at generation.
const GROUNDING_CHECK: &str = "Before acting on the tentative reading, check it against the confirmed evidence above and the current explicit request; where they disagree, the evidence and the request win.";

/// Render hard rules, procedures and admitted evidence without consulting external state.
pub fn render(frame: &MindFrame) -> String {
    let mut text = hard_part(frame);
    if frame.completeness_flags.overflow_halt {
        return text;
    }
    write_soft_layers(&mut text, frame);
    for item in &frame.m2 {
        write_item(&mut text, item);
    }
    text
}

/// Render a routed pack: the frame's hard part, then its evidence and host
/// selections in the decision's order, then the route's directives and reading.
///
/// A halted pack renders part 1 alone. A dropped pack (`route_degrade` set) has
/// no route, so parts 2 and 3 stay empty, and its un-routed candidates keep the
/// frame's order. An `abstain` route empties both parts as well.
pub fn render_pack(pack: &RoutedPack) -> String {
    let mut text = hard_part(&pack.frame);
    if pack.frame.completeness_flags.overflow_halt {
        return text;
    }
    write_soft_layers(&mut text, &pack.frame);
    if pack.delivery.is_empty() {
        for item in &pack.frame.m2 {
            write_item(&mut text, item);
        }
    } else {
        for delivered in &pack.delivery {
            match delivered {
                Delivered::Ranked(index) => {
                    if let Some(item) = pack.frame.m2.get(*index) {
                        write_item(&mut text, item);
                    }
                }
                Delivered::Host(index) => {
                    if let Some(selection) = pack.host_selections.get(*index) {
                        write_host(&mut text, selection);
                    }
                }
            }
        }
    }
    let Some(route) = &pack.route else {
        return text;
    };
    if route.epistemic == Epistemic::Abstain {
        return text;
    }
    writeln!(text, "{DIRECTIVES_HEADING}").unwrap();
    for directive in &route.directives {
        writeln!(text, "{}: {}", label(route.epistemic), one_line(directive)).unwrap();
    }
    writeln!(text, "{PRECEDENCE}").unwrap();
    writeln!(text, "{INTENT_HEADING}").unwrap();
    if route.epistemic == Epistemic::Tentative {
        writeln!(text, "Intent: {}", one_line(&route.intent)).unwrap();
    }
    writeln!(text, "{GROUNDING_CHECK}").unwrap();
    text
}

/// Route text on one line: a line terminator or other control character would
/// otherwise start a line of its own and pass for a directive or a heading.
fn one_line(text: &str) -> Cow<'_, str> {
    if text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
    {
        Cow::Owned(
            text.chars()
                .map(|c| {
                    if c.is_control() || matches!(c, '\u{2028}' | '\u{2029}') {
                        ' '
                    } else {
                        c
                    }
                })
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    }
}

/// Render the optional cognition and admitted fact Knowledge layers; empty layers emit nothing,
/// so a frame with neither renders exactly as before.
fn write_soft_layers(text: &mut String, frame: &MindFrame) {
    if let Some(cognition) = &frame.cognition {
        writeln!(text, "{COGNITION_HEADING}").unwrap();
        writeln!(text, "{cognition}").unwrap();
    }
    if !frame.fact_knowledge.is_empty() {
        writeln!(text, "{FACT_KNOWLEDGE_HEADING}").unwrap();
        for item in &frame.fact_knowledge {
            write_item(text, item);
        }
    }
}

fn hard_part(frame: &MindFrame) -> String {
    let mut text = String::from(EVIDENCE_HEADING);
    text.push('\n');
    for rule in &frame.m1 {
        writeln!(text, "{}", json!(rule)).unwrap();
    }
    for procedure in &frame.m1_proc {
        writeln!(text, "{}", json!(procedure)).unwrap();
    }
    text
}

fn write_item(text: &mut String, item: &FrameItem) {
    match item {
        FrameItem::Memory {
            record_id,
            body,
            version,
            anchor,
        } => {
            let quote_span = anchor
                .pointer("/extensions/mindcore/quote_span")
                .filter(|span| span.is_object());
            // One classification for frame packing and reference rendering: a typed
            // `conversation_ref`/`manual_note` attribution anchor is anchored without a file
            // byte span, and a document anchor needs both `source_id` and a valid `quote_span`.
            let anchor_status = if anchor
                .get("source_id")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|source_id| !source_id.is_empty())
                && mindcore_spi::frame::memory_anchor_provenance_kind(anchor).is_some()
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
                    "quote_span": quote_span,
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
            source_id,
            quote_span,
            version,
        } => {
            let anchor_status = if source_id.as_deref().is_some_and(|id| !id.is_empty())
                && quote_span
                    .as_ref()
                    .is_some_and(serde_json::Value::is_object)
                && version.is_some()
            {
                "present"
            } else {
                "unavailable"
            };
            let mut value = json!({
                "collection": collection,
                "entry_id": entry_id,
                "section_id": section_id,
                "anchor_status": anchor_status,
            });
            let object = value.as_object_mut().expect("object");
            if let Some(source_id) = source_id.as_deref().filter(|id| !id.is_empty()) {
                object.insert("source_id".to_owned(), json!(source_id));
            }
            if let Some(quote_span) = quote_span.as_ref().filter(|span| span.is_object()) {
                object.insert("quote_span".to_owned(), quote_span.clone());
            }
            if let Some(version) = version {
                object.insert("version".to_owned(), json!(version));
            }
            writeln!(text, "{value}").unwrap();
        }
    }
}

/// A host-named record, shown by the anchor and revision the caller admitted.
fn write_host(text: &mut String, selection: &HostSelection) {
    writeln!(
        text,
        "{}",
        json!({
            "prefix": selection.prefix,
            "record_id": selection.record_id,
            "summary": selection.summary,
            "anchor": selection.anchor,
            "revision": selection.revision,
            "subitems": selection.subitems,
        })
    )
    .unwrap();
}

fn label(epistemic: Epistemic) -> &'static str {
    match epistemic {
        Epistemic::Grounded => "grounded",
        Epistemic::Tentative => "tentative",
        Epistemic::Abstain => "abstain",
    }
}
