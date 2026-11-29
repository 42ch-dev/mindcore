//! The three digests and the drift normaliser.
//!
//! A digest is BLAKE3-128: the first 16 bytes of the BLAKE3 output, rendered as
//! 32 lowercase hex characters.
//!
//! Nothing here is public. The only way to obtain a digest is to compile a
//! document, so a reader cannot bind a fence map to bytes it did not come from, and
//! a regression cannot pass through a parse path the compiler does not use.
//! [`CompilerDigest::digest`] feeds normalised bytes straight into the hasher rather
//! than staging a full copy, and [`FenceMap`] is built solely by the compiler's one
//! full-document parse.

use std::fmt::Write as _;
use std::ops::Range;

use pulldown_cmark::Options;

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

/// The dialect's two options; every other bit stays clear. One owner: the compiler
/// and the fence extractor both take them from here, so the parser cannot be
/// configured in two places.
pub(crate) fn options() -> Options {
    Options::ENABLE_YAML_STYLE_METADATA_BLOCKS | Options::ENABLE_HEADING_ATTRIBUTES
}

/// One document's fence membership, one flag per source line.
///
/// Built from the parser's fenced-block ranges and from nothing else. There is no
/// constructor that invents an unfenced map: bytes that are not a UTF-8 document
/// are not passed here at all, because the compiler returns before a map is needed.
pub(crate) struct FenceMap {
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

    /// Whether the line holding `offset` is inside a fenced block.
    pub(crate) fn is_fenced(&self, offset: usize) -> bool {
        self.fenced
            .get(self.line_at(offset))
            .copied()
            .unwrap_or(false)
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

/// The drift normaliser over `range` of `bytes`, using the document's fence map.
///
/// A blank-line run outside a fence collapses to one line, a run reaching the end
/// of `range` is dropped, and every fenced line is emitted verbatim. Container and
/// indentation context come from the map, so a section body normalised here is
/// normalised as the document parsed it.
///
/// Normalised bytes go straight into the hasher: there is no staging buffer, so a
/// large document costs one pass plus the hasher's own state. The only pending state
/// is whether the last emitted line was blank and whether anything was emitted at
/// all.
pub(crate) fn digest_normalised(bytes: &[u8], map: &FenceMap, range: Range<usize>) -> String {
    let mut hasher = blake3::Hasher::new();
    // Whether a line has already been emitted, and whether the last one was blank.
    let mut emitted_any = false;
    let mut last_blank = false;
    let mut pending: Option<&[u8]> = None;
    for (line, fenced) in map.within(range.clone()) {
        let content = &bytes[line];
        if !fenced && content.is_empty() {
            // A blank line outside a fence is held back: it is emitted only if
            // something follows it, and only one of a run survives.
            if emitted_any && !last_blank {
                pending = Some(content);
                last_blank = true;
            }
            continue;
        }
        if let Some(blank) = pending.take() {
            hasher.update(b"\n");
            hasher.update(blank);
            emitted_any = true;
        }
        if emitted_any {
            hasher.update(b"\n");
        }
        hasher.update(content);
        emitted_any = true;
        last_blank = false;
    }
    // The joining above supplies every separator but the last line's; add that one
    // only when the range ends on a terminator, which is what the source had.
    if emitted_any && range.end > 0 && bytes.get(range.end - 1) == Some(&b'\n') {
        hasher.update(b"\n");
    }
    render(&hasher)
}

/// BLAKE3-128 of `bytes` as 32 lowercase hex characters.
pub(crate) fn digest(bytes: &[u8]) -> String {
    render(blake3::Hasher::new().update(bytes))
}

fn render(hasher: &blake3::Hasher) -> String {
    let mut out = [0u8; 16];
    hasher.finalize_xof().fill(&mut out);
    let mut hex = String::with_capacity(32);
    for byte in out {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}
