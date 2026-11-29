//! The three digests and the drift normaliser.
//!
//! A digest is BLAKE3-128: the first 16 bytes of the BLAKE3 output, rendered as
//! 32 lowercase hex characters. [`normalise`] is the only place blank lines are
//! allowed not to matter, and it reads lines, never parser events, so its output
//! cannot depend on how the parser fragments text.

use std::fmt::Write as _;
use std::ops::Range;

/// Every source line as `(range excluding the terminator, bytes)`. A document
/// ending in `\n` therefore yields a final zero-length line, which is what the
/// grammar calls a blank line.
pub(crate) fn lines(bytes: &[u8]) -> Vec<(Range<usize>, &[u8])> {
    let mut out = Vec::new();
    let mut start = 0;
    while let Some(offset) = bytes[start..].iter().position(|byte| *byte == b'\n') {
        out.push((start..start + offset, &bytes[start..start + offset]));
        start += offset + 1;
    }
    out.push((start..bytes.len(), &bytes[start..]));
    out
}

/// Every line paired with whether it belongs to a fenced block, its own
/// delimiter lines included.
pub(crate) fn lines_and_fences(bytes: &[u8]) -> Vec<(Range<usize>, &[u8], bool)> {
    let mut open: Option<(u8, usize)> = None;
    let mut out = Vec::new();
    for (range, line) in lines(bytes) {
        let fenced = match open {
            Some((ch, len)) => {
                if closes_fence(line, ch, len) {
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

/// The fence a line opens: its character and run length.
fn opens_fence(line: &[u8]) -> Option<(u8, usize)> {
    let body = unindented(line)?;
    let ch = *body.first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let run = body.iter().take_while(|byte| **byte == ch).count();
    (run >= 3).then_some((ch, run))
}

fn closes_fence(line: &[u8], ch: u8, min: usize) -> bool {
    let Some(body) = unindented(line) else {
        return false;
    };
    let run = body.iter().take_while(|byte| **byte == ch).count();
    run >= min && body[run..].iter().all(u8::is_ascii_whitespace)
}

/// The line after at most three leading spaces, or `None` when it is indented
/// further and so cannot open or close a fence.
fn unindented(line: &[u8]) -> Option<&[u8]> {
    let indent = line.iter().take_while(|byte| **byte == b' ').count();
    (indent <= 3).then(|| &line[indent..])
}

/// The drift normaliser: a blank-line run outside a fence collapses to one
/// line, a run reaching the end of the input is dropped, and a fence's bytes are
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
    if !out.is_empty() && bytes.last() == Some(&b'\n') {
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
