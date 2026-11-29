//! The three digests and the drift normaliser.
//!
//! A digest is BLAKE3-128: the first 16 bytes of the BLAKE3 output, rendered as
//! 32 lowercase hex characters. [`normalise`] is the only place blank lines are
//! allowed not to matter.
//!
//! Fence state comes from the pinned parser's own `CodeBlock(Fenced)` ranges, not
//! from a parallel line scanner. A hand-written scanner cannot agree with the
//! parser on container prefixes (`> ~~~`), on indentation, or on info-string
//! rules, and a disagreement would either normalise bytes contrary to the parsed
//! structure or refuse trailing whitespace the parser treats as fence content.
//! The ranges are a property of the bytes, so this stays a pure function; it does
//! not depend on how the parser fragments text.

use std::fmt::Write as _;
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};

/// Every source line, its terminator excluded. An input ending in `\n` yields no
/// final zero-length line: that terminator is the last line's separator, not a
/// line of its own. Treating it as one would hash a synthetic blank line.
pub(crate) fn lines(bytes: &[u8]) -> Vec<(Range<usize>, &[u8])> {
    let mut out = Vec::new();
    let mut start = 0;
    for (offset, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            out.push((start..offset, &bytes[start..offset]));
            start = offset + 1;
        }
    }
    if start < bytes.len() {
        out.push((start..bytes.len(), &bytes[start..]));
    }
    out
}

/// The byte ranges of every fenced code block, including its own delimiter
/// lines, as the pinned parser sees them.
///
/// Bytes that are not UTF-8 are not a document, so they have no fences: the
/// normaliser then only collapses blank lines.
fn fence_ranges(bytes: &[u8]) -> Vec<Range<usize>> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let options = Options::ENABLE_YAML_STYLE_METADATA_BLOCKS | Options::ENABLE_HEADING_ATTRIBUTES;
    let mut out = Vec::new();
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) = event {
            out.push(range);
        }
    }
    out
}

/// Every line paired with whether the parser put it inside a fenced code block.
pub(crate) fn lines_and_fences(bytes: &[u8]) -> Vec<(Range<usize>, &[u8], bool)> {
    let fences = fence_ranges(bytes);
    lines(bytes)
        .into_iter()
        .map(|(range, line)| {
            // A fence range starts at its opener's line start and ends at a line
            // boundary, so containment by line start is exact.
            let fenced = fences
                .iter()
                .any(|fence| range.start >= fence.start && range.start < fence.end);
            (range, line, fenced)
        })
        .collect()
}

/// The drift normaliser: a blank-line run outside a fence collapses to one line,
/// a run reaching the end of the input is dropped, and a fence's bytes are
/// emitted verbatim.
pub fn normalise(bytes: &[u8]) -> Vec<u8> {
    let mut emitted: Vec<(&[u8], bool)> = Vec::new();
    for (_, line, fenced) in lines_and_fences(bytes) {
        if fenced || !line.is_empty() {
            emitted.push((line, fenced));
        } else if emitted.last().is_some_and(|(last, _)| !last.is_empty()) {
            emitted.push((line, false));
        }
    }
    // A blank line inside an unclosed fence is content, so only an unfenced run
    // reaching the end is dropped.
    while emitted
        .last()
        .is_some_and(|(last, fenced)| last.is_empty() && !fenced)
    {
        emitted.pop();
    }
    let mut out = Vec::with_capacity(bytes.len());
    for (index, (line, _)) in emitted.iter().enumerate() {
        if index > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(line);
    }
    // The joining above supplies every separator but the last line's; add that
    // one only when the input ended with it.
    if !emitted.is_empty() && bytes.last() == Some(&b'\n') {
        out.push(b'\n');
    }
    out
}

/// BLAKE3-128 of `bytes` as 32 lowercase hex characters.
pub fn digest(bytes: &[u8]) -> String {
    let mut out = [0u8; 16];
    blake3::Hasher::new()
        .update(bytes)
        .finalize_xof()
        .fill(&mut out);
    let mut hex = String::with_capacity(32);
    for byte in out {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
