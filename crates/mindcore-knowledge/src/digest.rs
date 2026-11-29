//! The three digests and the drift normaliser.
//!
//! A digest is BLAKE3-128: the first 16 bytes of the BLAKE3 output, rendered as
//! 32 lowercase hex characters.
//!
//! [`normalise`] consumes the document's [`FenceMap`] rather than scanning for
//! fences itself. Fence membership is decided once, by the pinned parser over the
//! whole document: container context (a list that continues, a quote that
//! prefixes) determines where a fence ends, and that context does not exist in an
//! isolated slice. A hand-written scanner cannot reproduce it, so this module
//! never guesses.

use std::fmt::Write as _;
use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, Event, Options, Parser, Tag};

/// Every source line's content range, its terminator excluded. An input ending in
/// `\n` therefore yields no final zero-length line: that terminator is the last
/// line's separator, not a line of its own. Treating it as one would hash a
/// synthetic blank line.
pub(crate) fn line_ranges(bytes: &[u8]) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let mut start = 0;
    for (offset, byte) in bytes.iter().enumerate() {
        if *byte == b'\n' {
            out.push(start..offset);
            start = offset + 1;
        }
    }
    if start < bytes.len() {
        out.push(start..bytes.len());
    }
    out
}

/// The dialect's two options; every other bit stays clear.
pub(crate) fn options() -> Options {
    Options::ENABLE_YAML_STYLE_METADATA_BLOCKS | Options::ENABLE_HEADING_ATTRIBUTES
}

/// The parser's fenced-code-block ranges for `text`, in source order.
pub(crate) fn fence_ranges(text: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    for (event, range) in Parser::new_ext(text, options()).into_offset_iter() {
        if let Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(_))) = event {
            out.push(range);
        }
    }
    out
}

/// One document's fence membership, one flag per source line.
///
/// Built from the parser's fenced-block ranges, which is the only authority on
/// where a fence begins and ends.
pub struct FenceMap {
    lines: Vec<Range<usize>>,
    fenced: Vec<bool>,
}

impl FenceMap {
    /// Project `fences` (the parser's fenced-block ranges) onto `bytes`' lines.
    ///
    /// One source-ordered sweep, so the cost is linear in lines plus blocks rather
    /// than their product.
    pub(crate) fn new(bytes: &[u8], fences: &[Range<usize>]) -> Self {
        let lines = line_ranges(bytes);
        let mut fenced = Vec::with_capacity(lines.len());
        let mut next = 0usize;
        for line in &lines {
            // Include the terminator, because a block's start is the marker offset,
            // which sits past an indent or a container prefix on the opener line.
            let end = if line.end < bytes.len() {
                line.end + 1
            } else {
                line.end
            };
            while next < fences.len() && fences[next].end <= line.start {
                next += 1;
            }
            fenced.push(next < fences.len() && fences[next].start < end);
        }
        Self { lines, fenced }
    }

    /// A map for a sequence no fence can be recognised in: every line unfenced.
    fn empty(bytes: &[u8]) -> Self {
        let lines = line_ranges(bytes);
        let fenced = vec![false; lines.len()];
        Self { lines, fenced }
    }

    /// The index of the line holding `offset`, or the last line when `offset`
    /// falls past the end.
    fn line_at(&self, offset: usize) -> usize {
        self.lines
            .partition_point(|line| line.start <= offset)
            .saturating_sub(1)
    }

    /// Every line of `range` with its fence flag, in source order: the line's
    /// content range and whether the parser put it inside a fence.
    ///
    /// An empty range yields no lines. Without that guard, `line_at` at the
    /// document length resolves to the last physical line, and a bodyless final
    /// section would hash its own heading into its fingerprint.
    pub(crate) fn within(
        &self,
        range: Range<usize>,
    ) -> impl Iterator<Item = (Range<usize>, bool)> + '_ {
        let first = if range.start >= range.end {
            self.lines.len()
        } else {
            self.line_at(range.start)
        };
        self.lines[first..]
            .iter()
            .zip(&self.fenced[first..])
            .take_while(move |(line, _)| line.start < range.end)
            .map(|(line, fenced)| (line.clone(), *fenced))
    }
}

/// The fence map of a standalone byte sequence, by parsing it as a whole
/// document. The compiler holds a parser result already and uses
/// [`FenceMap::new`] with its ranges instead of parsing twice.
pub fn fence_map(bytes: &[u8]) -> FenceMap {
    match std::str::from_utf8(bytes) {
        Ok(text) => FenceMap::new(bytes, &fence_ranges(text)),
        Err(_) => FenceMap::empty(bytes),
    }
}

/// The drift normaliser over `range` of `bytes`, using the document's fence map.
///
/// A blank-line run outside a fence collapses to one line, a run reaching the end
/// of `range` is dropped, and every fenced line is emitted verbatim. Container and
/// indentation context come from the map, so a section body normalised here is
/// normalised as the document parsed it.
pub fn normalise(bytes: &[u8], map: &FenceMap, range: Range<usize>) -> Vec<u8> {
    let mut emitted: Vec<(&[u8], bool)> = Vec::new();
    for (line, fenced) in map.within(range.clone()) {
        let content = &bytes[line];
        // A fenced line and any non-empty line are emitted. A blank unfenced line is
        // emitted only when the previous emitted line was not itself blank, which
        // collapses a run to one line.
        let keep = fenced
            || !content.is_empty()
            || emitted.last().is_some_and(|(last, _)| !last.is_empty());
        if keep {
            emitted.push((content, fenced));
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
    let mut out = Vec::with_capacity(range.len());
    for (position, (line, _)) in emitted.iter().enumerate() {
        if position > 0 {
            out.push(b'\n');
        }
        out.extend_from_slice(line);
    }
    // The joining above supplies every separator but the last line's; add that one
    // only when the range ends on a terminator, which is what the source had.
    if !emitted.is_empty() && range.end > 0 && bytes.get(range.end - 1) == Some(&b'\n') {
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
