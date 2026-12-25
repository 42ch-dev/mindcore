//! The metadata block parser.
//!
//! Content-line ranges come from the source bytes inside the block's own byte
//! range, never from event text: the parser may split one block's text into
//! several events, and its block range also swallows a blank line that follows
//! the closing marker.

use std::collections::BTreeSet;
use std::ops::Range;

use mindcore_spi::knowledge::{MetadataCard, Violation};

use crate::knowledge::digest::line_ranges;
use crate::knowledge::grammar::{self, violation};

/// The closed key list; `canonical_path` and `summary` are required.
const KEYS: [&str; 4] = ["canonical_path", "summary", "kind", "tags"];
const REQUIRED: [&str; 2] = ["canonical_path", "summary"];

/// One well-formed content line.
struct Field<'a> {
    key: &'a str,
    key_range: Range<usize>,
    value: Option<&'a str>,
    value_range: Range<usize>,
    line: Range<usize>,
}

pub(crate) fn parse(text: &str, block: Range<usize>) -> (Option<MetadataCard>, Vec<Violation>) {
    let mut violations = Vec::new();
    let mut fields: Vec<Field<'_>> = Vec::new();
    for line in content_lines(text, &block) {
        if let Some(field) = field(text, line, &mut violations) {
            fields.push(field);
        }
    }

    // Membership tracking keeps this linear in the block's line count; the
    // grammar bounds neither the key count nor the line count.
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for field in &fields {
        if !KEYS.contains(&field.key) {
            violations.push(violation(
                grammar::METADATA_UNKNOWN_KEY,
                field.key_range.clone(),
            ));
        }
        if !seen.insert(field.key) {
            violations.push(violation(
                grammar::METADATA_DUPLICATE_KEY,
                field.key_range.clone(),
            ));
        }
    }
    for required in REQUIRED {
        if !fields.iter().any(|field| field.key == required) {
            violations.push(violation(grammar::METADATA_KEY_MISSING, block.clone()));
        }
    }
    for field in &fields {
        check_value(field, &mut violations);
    }

    if !violations.is_empty() {
        return (None, violations);
    }
    let value = |key: &str| {
        fields
            .iter()
            .find(|field| field.key == key)
            .and_then(|field| field.value)
            .unwrap_or_default()
    };
    // The value range is already the run past the colon and the single space; on
    // any violation path above the card is `None`, so a span only exists for an
    // accepted block.
    let canonical_path_span = fields
        .iter()
        .find(|field| field.key == "canonical_path")
        .map_or(0..0, |field| field.value_range.clone());
    let card = MetadataCard {
        canonical_path: value("canonical_path").to_string(),
        canonical_path_span,
        summary: value("summary").to_string(),
        kind: fields
            .iter()
            .find(|field| field.key == "kind")
            .and_then(|field| field.value)
            .map(str::to_string),
        tags: tags(value("tags")),
    };
    (Some(card), violations)
}

/// The lines strictly between the opening delimiter and the closing one.
fn content_lines(text: &str, block: &Range<usize>) -> Vec<Range<usize>> {
    let Some(source) = text.get(block.clone()) else {
        return Vec::new();
    };
    let source = source.as_bytes();
    let mut out = Vec::new();
    for (index, range) in line_ranges(source).into_iter().enumerate() {
        if index == 0 {
            continue;
        }
        if is_closing(&source[range.clone()]) {
            break;
        }
        out.push(block.start + range.start..block.start + range.end);
    }
    out
}

fn is_closing(line: &[u8]) -> bool {
    let Some(marker) = line.first().copied().filter(|b| *b == b'-' || *b == b'.') else {
        return false;
    };
    let run = line.iter().take_while(|b| **b == marker).count();
    run == 3 && line[run..].iter().all(|b| *b == b' ')
}

fn field<'a>(
    text: &'a str,
    line: Range<usize>,
    violations: &mut Vec<Violation>,
) -> Option<Field<'a>> {
    let source = text.get(line.clone())?;
    let bytes = source.as_bytes();
    // Leading whitespace and control bytes both mean the line is not one of the
    // two accepted forms.
    if bytes.first().is_some_and(|b| b.is_ascii_whitespace())
        || bytes.iter().any(|b| *b < 0x20 || *b == 0x7f)
    {
        violations.push(violation(grammar::METADATA_LINE_INVALID, line));
        return None;
    }
    let Some(colon) = bytes.iter().position(|b| *b == b':') else {
        violations.push(violation(grammar::METADATA_LINE_INVALID, line));
        return None;
    };
    let key = &source[..colon];
    if key.is_empty() {
        violations.push(violation(grammar::METADATA_LINE_INVALID, line));
        return None;
    }
    let rest = &bytes[colon + 1..];
    let value = match rest {
        [] => None,
        [b' ', value @ ..] => Some(std::str::from_utf8(value).ok()?),
        _ => {
            violations.push(violation(grammar::METADATA_LINE_INVALID, line));
            return None;
        }
    };
    Some(Field {
        key,
        key_range: line.start..line.start + colon,
        value,
        value_range: line.start + colon + 1 + usize::from(rest.first() == Some(&b' '))..line.end,
        line,
    })
}

fn check_value(field: &Field<'_>, violations: &mut Vec<Violation>) {
    // `tags:` with an empty value means no tags; every other empty value breaks
    // its key's rule and reports at the line rather than at a zero-length run.
    let (invalid, at_line) = match field.value {
        None => (field.key != "tags", true),
        Some(value) => (
            match field.key {
                "canonical_path" => !is_canonical_path(value),
                "summary" => !is_summary(value),
                "kind" => !is_kind(value),
                "tags" => !is_tags(value),
                // An unknown key is already reported; it has no value rule.
                _ => false,
            },
            false,
        ),
    };
    if invalid {
        let span = if at_line {
            field.line.clone()
        } else {
            field.value_range.clone()
        };
        violations.push(violation(grammar::METADATA_VALUE_INVALID, span));
    }
}

/// `[A-Za-z0-9][A-Za-z0-9._-]*` segments, 1 to 16 of them, 1 to 512 bytes total.
fn is_canonical_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.is_empty() || bytes.len() > 512 {
        return false;
    }
    let segments: Vec<&[u8]> = bytes.split(|b| *b == b'/').collect();
    segments.len() <= 16
        && segments.iter().all(|segment| {
            segment.len() <= 64
                && segment.first().is_some_and(u8::is_ascii_alphanumeric)
                && segment[1..]
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
}

/// 1 to 500 bytes, no leading or trailing whitespace, no control bytes; the
/// line rule already makes it single-line.
fn is_summary(value: &str) -> bool {
    let bytes = value.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 500
        && !bytes[0].is_ascii_whitespace()
        && !bytes[bytes.len() - 1].is_ascii_whitespace()
        && !bytes.iter().any(|b| *b < 0x20 || *b == 0x7f)
}

/// `[a-z][a-z0-9._-]*`, at most 32 bytes.
pub(crate) fn is_kind(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() <= 32
        && bytes.first().is_some_and(u8::is_ascii_lowercase)
        && token_tail(&bytes[1..])
}

/// Up to 32 tags separated by `, `, each `[a-z0-9][a-z0-9._-]*`, no duplicates.
fn is_tags(value: &str) -> bool {
    if value.is_empty() {
        return true;
    }
    // Stop at the grammar's bound instead of collecting: a rejected value with a
    // million separators must not allocate a token per separator first.
    let mut tags: Vec<&str> = Vec::with_capacity(32);
    for tag in value.split(", ") {
        if tags.len() == 32 {
            return false;
        }
        let bytes = tag.as_bytes();
        if !(bytes.len() <= 32
            && bytes
                .first()
                .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
            && token_tail(&bytes[1..]))
        {
            return false;
        }
        if tags.contains(&tag) {
            return false;
        }
        tags.push(tag);
    }
    true
}

fn token_tail(bytes: &[u8]) -> bool {
    bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
}

fn tags(value: &str) -> Vec<String> {
    if value.is_empty() {
        Vec::new()
    } else {
        value.split(", ").map(str::to_string).collect()
    }
}
