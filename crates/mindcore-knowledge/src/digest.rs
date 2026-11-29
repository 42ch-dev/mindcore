//! The three digests and the drift normaliser.
//!
//! A digest is BLAKE3-128: the first 16 bytes of the BLAKE3 output, rendered as
//! 32 lowercase hex characters. [`normalise`] is the only place blank lines are
//! allowed not to matter, and it reads lines and the fence rule, never parser
//! events, so its output cannot depend on how the parser fragments text. Its
//! line and fence rules reproduce the pinned `pulldown-cmark` 0.13 scanners, so
//! the normaliser and the parser agree on where a fence begins and ends.

use std::fmt::Write as _;
use std::ops::Range;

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

/// An open fence: its character, its run length and its opener's indent, which
/// bounds how far a closing delimiter may be indented.
type Fence = (u8, usize, usize);

/// Every line paired with whether it belongs to a fenced code block, its own
/// delimiter lines included.
pub(crate) fn lines_and_fences(bytes: &[u8]) -> Vec<(Range<usize>, &[u8], bool)> {
    let mut open: Option<Fence> = None;
    let mut out = Vec::new();
    for (range, line) in lines(bytes) {
        let fenced = match open {
            Some(fence) => {
                if closes_fence(line, fence) {
                    open = None;
                }
                true
            }
            None => match opens_fence(line) {
                Some(fence) => {
                    open = Some(fence);
                    true
                }
                None => false,
            },
        };
        out.push((range, line, fenced));
    }
    out
}

/// The fence a line opens: at most three spaces of indent, then three or more of
/// one character. The pinned parser refuses a backtick opener whose info string
/// holds a backtick, so this does too.
fn opens_fence(line: &[u8]) -> Option<Fence> {
    let indent = line.iter().take_while(|byte| **byte == b' ').count();
    if indent > 3 {
        return None;
    }
    let body = &line[indent..];
    let ch = *body.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let run = body.iter().take_while(|byte| **byte == ch).count();
    if run < 3 || (ch == b'`' && body[run..].contains(&b'`')) {
        return None;
    }
    Some((ch, run, indent))
}

/// Whether `line` closes `fence`: at least as long as the opener, followed by
/// spaces only, and indented so that `opener_indent + closer_indent <= 3`. The
/// pinned parser scans the opener's indent, then requires fewer than the
/// remaining `4 - indent` spaces before a delimiter, so a delimiter indented four
/// or more columns stays content. Its closing scan also takes spaces but not
/// tabs before the line ending.
fn closes_fence(line: &[u8], fence: Fence) -> bool {
    let (ch, min, indent) = fence;
    let spaces = line.iter().take_while(|byte| **byte == b' ').count();
    if indent + spaces > 3 {
        return false;
    }
    let run = line[spaces..]
        .iter()
        .take_while(|byte| **byte == ch)
        .count();
    run >= min && line[spaces + run..].iter().all(|byte| *byte == b' ')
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
