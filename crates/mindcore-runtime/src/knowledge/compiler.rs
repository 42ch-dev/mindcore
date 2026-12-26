//! `CanonicalCompiler`: one pure function from submitted bytes to a
//! [`Compilation`].
//!
//! Purity is a property of the result, not of every dependency's internals: this
//! crate's compile path performs no I/O, reads no clock, calls no model and
//! draws no entropy, and nothing constructs an output by iterating a hash
//! container. `pulldown-cmark` internally backs two delimiter tables with
//! default-hashed `HashMap`s, so it does touch a per-thread seed drawn from system
//! entropy; the tables are used for lookup only, never for ordering, so they
//! cannot change a `Compilation` field. The same bytes therefore produce
//! byte-identical output on any host.

use std::collections::BTreeSet;
use std::ops::Range;

use mindcore_spi::knowledge::{
    Compilation, Compiler, KnowledgeError, MetadataCard, Section, Violation,
};
use pulldown_cmark::{CodeBlockKind, Event, HeadingLevel, Parser, Tag, TagEnd};

use crate::knowledge::digest;
use crate::knowledge::grammar::{self, violation};
use crate::knowledge::metadata;

/// Pinned into every view compiled by this implementation.
pub const VERSION: &str = "canonical-knowledge/3";

/// The deterministic compiler over the canonical dialect.
#[derive(Clone, Copy, Debug, Default)]
pub struct CanonicalCompiler;

impl Compiler for CanonicalCompiler {
    fn version(&self) -> &str {
        VERSION
    }

    fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
        Ok(compile(bytes))
    }
}

/// Compile `bytes` at [`VERSION`]. Never repairs and never fails.
pub fn compile(bytes: &[u8]) -> Compilation {
    let mut violations = Vec::new();

    // `\r` is refused anywhere, inside a fence included, so the byte scan runs
    // before the text rules and before a non-UTF-8 document short-circuits them.
    for (index, byte) in bytes.iter().enumerate() {
        if *byte == b'\r' {
            violations.push(violation(
                grammar::DOCUMENT_CARRIAGE_RETURN,
                index..index + 1,
            ));
        }
    }

    // Bytes that are not UTF-8 are not a document at all: every remaining rule
    // reads text, so nothing else can be classified. Both detections survive,
    // and the single sort below orders them like any other pair.
    let (metadata_card, sections, outline, document_digest) = match std::str::from_utf8(bytes) {
        Ok(text) => classify(text, bytes, &mut violations),
        Err(_) => {
            violations.push(violation(grammar::DOCUMENT_NOT_UTF8, 0..bytes.len()));
            // No fence can be recognised in bytes that are not a document, so the
            // map has no fenced line and normalisation only collapses blank lines.
            let digest = digest::digest_normalised(
                bytes,
                &digest::FenceMap::new(bytes, &[]),
                0..bytes.len(),
            );
            (None, Vec::new(), Vec::new(), digest)
        }
    };

    violations
        .sort_by(|left, right| (left.span.start, left.rule).cmp(&(right.span.start, right.rule)));
    Compilation {
        metadata: metadata_card,
        sections,
        outline,
        digest: document_digest,
        violations,
    }
}

/// Every rule that reads text, for a document that is valid UTF-8. Returns the
/// card, the sections, the outline and the document digest, which needs the same
/// whole-document parse as everything else.
fn classify(
    text: &str,
    bytes: &[u8],
    violations: &mut Vec<Violation>,
) -> (Option<MetadataCard>, Vec<Section>, Vec<String>, String) {
    let parsed = parse(text);
    // One fence map for the whole compilation: a section slice cannot be re-parsed
    // in isolation because its container context is what decides where a fence ends.
    let fences = digest::FenceMap::new(bytes, &parsed.fences);
    let document_digest = digest::digest_normalised(bytes, &fences, 0..bytes.len());

    // The canonical block needs both halves of the opening condition: a first line
    // that is exactly `---`, and the parser's event starting at byte zero. Either
    // alone admits a document the grammar refuses — a form feed after the hyphens
    // is ASCII whitespace to the parser, so its event starts at zero over a line
    // that is not `---`. A metadata event anywhere else is an ordinary block
    // before the H1, never the document's metadata.
    let lines = LineIndex::new(bytes);
    let first_line = LineIndex::range_of(bytes, 0);
    let opens_exactly = bytes[first_line.clone()] == *b"---";
    let canonical = parsed
        .metadata
        .clone()
        .filter(|block| block.start == 0 && opens_exactly);
    let metadata_card = match canonical.clone() {
        Some(block) => {
            let (card, metadata_violations) = metadata::parse(text, block);
            violations.extend(metadata_violations);
            card
        }
        None if opens_exactly => {
            violations.push(violation(grammar::METADATA_UNTERMINATED, first_line));
            None
        }
        None => {
            violations.push(violation(grammar::METADATA_MISSING, 0..text.len()));
            None
        }
    };

    if let Some(first_h1) = parsed.first_h1 {
        let h1_start = LineIndex::start_of(bytes, parsed.headings[first_h1].range.start);
        for block in &parsed.top {
            if block.start < h1_start && Some(block) != canonical.as_ref() {
                violations.push(violation(grammar::CONTENT_BEFORE_H1, block.clone()));
            }
        }
        // A link-reference definition emits no event, so it cannot appear in `top`.
        // It is the one construct the parser consumes invisibly, and it still counts
        // as content before the H1.
        for definition in link_reference_definitions(text, &lines, &fences, h1_start) {
            violations.push(violation(grammar::CONTENT_BEFORE_H1, definition));
        }
    }
    for span in &parsed.html {
        violations.push(violation(grammar::HTML_NOT_ALLOWED, span.clone()));
    }
    check_trailing_whitespace(bytes, &fences, violations);
    if parsed.first_h1.is_none() {
        violations.push(violation(grammar::HEADING_H1_MISSING, 0..text.len()));
    }

    let mut sections = Vec::new();
    let mut outline = Vec::new();
    let mut seen_ids: BTreeSet<&str> = BTreeSet::new();
    for (index, heading) in parsed.headings.iter().enumerate() {
        // The parser's heading offset points at the first `#`, past any consumed
        // indentation or container marker. A span is anchored at the physical line
        // start, but the syntax test must read from the marker: a quoted heading's
        // line starts with `>`, which is a container, not a setext-style ATX miss.
        let start = LineIndex::start_of(bytes, heading.range.start);
        let line = LineIndex::range_of(bytes, heading.range.start);
        if !is_atx(&bytes[heading.range.start.min(bytes.len())..line.end]) {
            violations.push(violation(grammar::HEADING_NOT_ATX, line.clone()));
        }
        check_heading_text(text, heading, &line, violations);
        if heading.level == 1 {
            if heading.has_attributes {
                violations.push(violation(grammar::HEADING_H1_ATTRIBUTE, line.clone()));
            }
            // Only one top-level H1 names the document. A nested H1 is not a name
            // candidate at all (a quote's heading is not the document's), so it
            // never matches `first_h1`; a second top-level one is a plain duplicate.
            if heading.depth == 0 && parsed.first_h1 != Some(index) {
                violations.push(violation(grammar::HEADING_H1_MULTIPLE, line));
            }
            continue;
        }
        let Some((id, id_span, kind)) =
            section_attributes(text, heading, &line, &mut seen_ids, violations)
        else {
            continue;
        };
        let end = parsed.headings.get(index + 1).map_or(text.len(), |next| {
            LineIndex::start_of(bytes, next.range.start)
        });
        let span = start..end;
        let heading_text = heading_text(text, heading);
        outline.push(format!("{}\t{id}\t{kind}\t{heading_text}", heading.level));
        sections.push(Section {
            id: id.to_string(),
            id_span,
            heading: heading_text.to_string(),
            level: heading.level,
            kind: kind.to_string(),
            span_digest: digest::digest(&bytes[span.clone()]),
            // The heading line and a blank line after it are outside a body's
            // meaning, so the fingerprint starts at the body's first byte: the
            // heading line's terminator is skipped, not the line's last content byte.
            fingerprint: digest::digest_normalised(
                bytes,
                &fences,
                // A blank line after the heading is outside the body's meaning, so
                // the slice starts at the body's first byte.
                (line.end + usize::from(bytes.get(line.end) == Some(&b'\n')))..span.end,
            ),
            span,
        });
    }

    (metadata_card, sections, outline, document_digest)
}

/// The id, the id's byte range and the `kind` of one level 2 to 6 heading, or
/// `None` when a rule already refused one of them. The range is the value token
/// without its `#`, which is what the id rules point at.
fn section_attributes<'a>(
    text: &'a str,
    heading: &Heading,
    line: &Range<usize>,
    seen_ids: &mut BTreeSet<&'a str>,
    violations: &mut Vec<Violation>,
) -> Option<(&'a str, Range<usize>, &'a str)> {
    if !heading.has_attributes {
        violations.push(violation(grammar::HEADING_ID_MISSING, line.clone()));
        violations.push(violation(grammar::HEADING_KIND_MISSING, line.clone()));
        return None;
    }
    // The token scan is bounded to this heading's own extent, not its whole physical
    // line: the pinned parser accepts a `\r`-separated setext heading pair on one LF
    // line (measured — `A {#a}\n===\rB {#b}\n===\r` yields two headings at 0..18 and
    // 18..36), so a shared line must not be re-tokenised per heading. The parser's
    // heading range is the heading's own bytes, and its text lies inside them.
    let extent = heading.range.end.clamp(line.start, line.end);
    let attributes = attributes(&text[line.start..extent], line.start);

    let ids: Vec<&Attribute> = attributes.iter().filter(|attribute| attribute.id).collect();
    let mut id_span = None;
    let id = match ids.split_last() {
        None => {
            violations.push(violation(grammar::HEADING_ID_MISSING, line.clone()));
            None
        }
        Some((chosen, extras)) => {
            for extra in extras {
                violations.push(violation(
                    grammar::HEADING_ATTR_UNEXPECTED,
                    extra.token.clone(),
                ));
            }
            let value = &text[chosen.name.clone()];
            id_span = Some(chosen.name.clone());
            if !is_id(value) {
                violations.push(violation(grammar::HEADING_ID_INVALID, chosen.name.clone()));
                None
            } else {
                if !seen_ids.insert(value) {
                    violations.push(violation(
                        grammar::HEADING_ID_DUPLICATE,
                        chosen.name.clone(),
                    ));
                }
                Some(value)
            }
        }
    };

    // The parser keeps the last `#id` and the last `kind` it sees, so the
    // grammar's "exactly one" rule reports every earlier one as unexpected.
    let kinds: Vec<&Attribute> = attributes
        .iter()
        .filter(|attribute| attribute.is_named("kind", text))
        .collect();
    let kind = match kinds.split_last() {
        None => {
            violations.push(violation(grammar::HEADING_KIND_MISSING, line.clone()));
            None
        }
        Some((chosen, extras)) => {
            for extra in extras {
                violations.push(violation(
                    grammar::HEADING_ATTR_UNEXPECTED,
                    extra.token.clone(),
                ));
            }
            let value = chosen.value.clone().map(|span| &text[span]);
            match value {
                Some(value) if metadata::is_kind(value) => Some(value),
                _ => {
                    violations.push(violation(
                        grammar::HEADING_KIND_INVALID,
                        chosen.value.clone().unwrap_or_else(|| chosen.name.clone()),
                    ));
                    None
                }
            }
        }
    };

    for attribute in &attributes {
        if attribute.class || (!attribute.id && !attribute.is_named("kind", text)) {
            violations.push(violation(
                grammar::HEADING_ATTR_UNEXPECTED,
                attribute.token.clone(),
            ));
        }
    }

    Some((id?, id_span?, kind?))
}

fn check_heading_text(
    text: &str,
    heading: &Heading,
    line: &Range<usize>,
    violations: &mut Vec<Violation>,
) {
    let (span, heading_text) = heading_text_span(text, heading);
    let invalid = heading_text.is_empty()
        || heading_text
            .as_bytes()
            .iter()
            .any(|byte| *byte < 0x20 || *byte == 0x7f);
    if invalid {
        violations.push(violation(
            grammar::HEADING_TEXT_INVALID,
            if heading_text.is_empty() {
                line.clone()
            } else {
                span
            },
        ));
    }
}

fn check_trailing_whitespace(
    bytes: &[u8],
    fences: &digest::FenceMap,
    violations: &mut Vec<Violation>,
) {
    for (range, fenced) in fences.within(0..bytes.len()) {
        if fenced {
            continue;
        }
        let line = &bytes[range.clone()];
        let run = line
            .iter()
            .rev()
            .take_while(|byte| **byte == b' ' || **byte == b'\t')
            .count();
        if run > 0 {
            violations.push(violation(
                grammar::TRAILING_WHITESPACE,
                range.end - run..range.end,
            ));
        }
    }
}

/// The byte ranges of link-reference definitions before `limit`.
///
/// A definition is a block-level construct the parser consumes **without emitting an
/// event**, so it never appears in the parsed block list, yet the grammar counts it as
/// content before the H1. This is a transcription of the pinned parser's
/// `parse_refdef_total` → `scan_refdef` at 0.13.6, branch for branch.
///
/// Fenced lines are skipped, because a `[label]: dest` inside a fence is content and
/// never a definition. Fence membership comes from the document's own map, so there is
/// no second parse and no parallel fence scanner.
fn link_reference_definitions(
    text: &str,
    lines: &LineIndex,
    fences: &digest::FenceMap,
    limit: usize,
) -> Vec<Range<usize>> {
    // `parse_refdef_total` is only called where a block can start, so a definition is
    // recognised at a block boundary: the metadata block's end, after a blank line, or
    // at the top. Mid-paragraph lines are the parser's lazy continuation and are not
    // definitions.
    //
    // The metadata block is itself a block, so the line after its closing delimiter is a
    // block start — including when no blank line separates them. Treating that closer as
    // ordinary content would hide a definition that directly follows it.
    let mut at_block_start = true;
    let mut out = Vec::new();
    // The opening `---` is skipped by index, not by the closing test: it looks exactly like
    // a closing delimiter, so testing every line would treat the opener as the closer and
    // expose the metadata content lines as ordinary blocks.
    let opens_metadata = lines
        .lines
        .first()
        .is_some_and(|line| &text.as_bytes()[line.clone()] == b"---");
    let mut in_metadata = opens_metadata;
    for (index, line) in lines.lines.iter().enumerate() {
        if line.start >= limit {
            break;
        }
        let content = &text.as_bytes()[line.clone()];
        if in_metadata {
            if index == 0 {
                continue;
            }
            // Skip the header wholesale; its closing delimiter ends it.
            let marker = content.first().copied();
            let closing = matches!(marker, Some(b'-' | b'.'))
                && content.len() >= 3
                && content
                    .iter()
                    .take_while(|byte| Some(**byte) == marker)
                    .count()
                    == 3
                && content[3..].iter().all(|byte| *byte == b' ');
            if closing {
                in_metadata = false;
                at_block_start = true;
            }
            continue;
        }
        // A blank line always ends the preceding block, and a fenced line is content
        // that also ends it, so either makes the next line a block start.
        if content.iter().all(u8::is_ascii_whitespace) {
            at_block_start = true;
            continue;
        }
        if fences.is_fenced(line.start) {
            at_block_start = true;
            continue;
        }
        if at_block_start {
            match reference_definition_at(text, line.start, line.end) {
                // A definition is a whole block, so the following line may be another.
                Some(definition) => {
                    out.push(definition);
                    continue;
                }
                // Any other line opens a paragraph, and a paragraph is lazy continuation
                // from that point until a blank line, fence or interrupt.
                None => at_block_start = false,
            }
        }
    }
    out
}

/// One definition at a block start, reproducing `parse_refdef_total` + `scan_refdef`.
///
/// Returns the definition's byte range: `[` through the destination, or through the
/// title when a title is recognised and the definition then ends the block.
fn reference_definition_at(text: &str, start: usize, line_end: usize) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let indent = bytes[start..line_end]
        .iter()
        .take_while(|byte| **byte == b' ')
        .count();
    if indent > 3 || bytes.get(start + indent) != Some(&b'[') {
        return None;
    }
    let open = start + indent;
    let label_end = reference_label(bytes, open + 1)?;
    if bytes.get(label_end + 1) != Some(&b':') {
        return None;
    }
    scan_refdef(text, open, label_end + 2)
}

/// `parse_refdef_label` → `scan_link_label_rest`: the byte index of the closing `]`.
///
/// The label is non-empty, at most 1000 codepoints, holds no unescaped `[`, and an
/// escape (`\` + ASCII punctuation) is consumed as a unit. A single line break inside it
/// is allowed and does not terminate it; two refuse it.
fn reference_label(bytes: &[u8], mut cursor: usize) -> Option<usize> {
    let mut codepoints = 0usize;
    let mut linebreaks = 0usize;
    let mut only_whitespace = true;
    loop {
        if codepoints >= 1000 {
            return None;
        }
        match *bytes.get(cursor)? {
            b'[' => return None,
            b']' => break,
            b'\\' if bytes.get(cursor + 1).is_some_and(u8::is_ascii_punctuation) => {
                cursor += 2;
                codepoints += 2;
                only_whitespace = false;
            }
            byte if byte.is_ascii_whitespace() => {
                let mut whitespace = 0usize;
                while let Some(byte) = bytes.get(cursor) {
                    if !byte.is_ascii_whitespace() {
                        break;
                    }
                    if *byte == b'\n' {
                        linebreaks += 1;
                        if linebreaks > 1 {
                            return None;
                        }
                        cursor += 1;
                        // The parser also skips the next line's block prefix; a
                        // definition cannot start inside a container here because only
                        // top-level pre-H1 lines are examined, and an indented
                        // continuation is still label text.
                        whitespace += 2;
                    } else {
                        whitespace += 1;
                        cursor += 1;
                    }
                }
                codepoints += if whitespace > 1 { whitespace } else { 1 };
            }
            byte => {
                only_whitespace = false;
                cursor += 1;
                if byte & 0b1000_0000 != 0 {
                    codepoints += 1;
                }
            }
        }
    }
    (!only_whitespace).then_some(cursor)
}

/// `scan_refdef` from `start` (the opening `[`) with the destination beginning at
/// `dest_start`. Returns the definition's range.
fn scan_refdef(text: &str, start: usize, dest_start: usize) -> Option<Range<usize>> {
    let bytes = text.as_bytes();
    let (mut cursor, _) = refdef_space(bytes, dest_start)?;
    let (width, _) = link_destination(bytes, cursor)?;
    cursor += width;
    let backup = start..cursor;

    // A title only counts when the definition then ends the block. `scan_refdef_space`
    // here refuses when it consumes nothing and stays on the current line, and a second
    // newline means the title belongs to the next block.
    let (title_start, newlines) = match refdef_space(bytes, cursor) {
        Some(next) => next,
        None => return Some(backup),
    };
    if title_start == cursor && newlines == 0 {
        return None;
    }
    if newlines > 1 {
        return Some(backup);
    }
    cursor = title_start;
    if let Some(width) = link_title(&bytes[cursor..]) {
        let end = cursor + width;
        // The parser only accepts the title when a blank line follows it.
        if scan_blank(bytes, end) {
            return Some(start..end);
        }
    }
    if newlines > 0 {
        Some(backup)
    } else {
        None
    }
}

/// `scan_refdef_space`: spaces and tabs, then at most one newline, then the next line's
/// block prefix. Returns the cursor after it and the newline count, or `None` when a
/// second newline or a paragraph-interrupting line ends the run.
fn refdef_space(bytes: &[u8], mut cursor: usize) -> Option<(usize, usize)> {
    let mut newlines = 0usize;
    loop {
        while bytes
            .get(cursor)
            .is_some_and(|byte| *byte == b' ' || *byte == b'\t')
        {
            cursor += 1;
        }
        match bytes.get(cursor) {
            Some(b'\n') => {
                cursor += 1;
                newlines += 1;
                if newlines > 1 {
                    return None;
                }
            }
            _ => break,
        }
        // The next line's prefix: up to three spaces of indent, then a paragraph
        // interrupt refuses the whole run — an ATX heading is the case that matters, so
        // `[ref]: done` immediately followed by `# Title` is not a definition.
        let line_start = cursor;
        let indent = bytes[cursor..]
            .iter()
            .take_while(|byte| **byte == b' ')
            .count();
        if indent > 3 {
            return None;
        }
        cursor = line_start + indent;
        if paragraph_interrupt(&bytes[cursor..]) || setext_underline(&bytes[cursor..]) {
            return None;
        }
    }
    Some((cursor, newlines))
}

/// The paragraph-interrupt set of `scan_paragraph_interrupt_no_table` for this dialect:
/// end of input, a blank line, a thematic break, an ATX heading, a code fence, a
/// blockquote, a list item, or an HTML block opener.
fn paragraph_interrupt(bytes: &[u8]) -> bool {
    if bytes.is_empty() {
        return true;
    }
    // Only the **first line** matters: a blank first line interrupts, but a non-blank line
    // followed by a blank one does not make the whole tail blank.
    let line_end = bytes
        .iter()
        .position(|byte| *byte == b'\n' || *byte == b'\r')
        .unwrap_or(bytes.len());
    if bytes[..line_end]
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\t'))
    {
        return true;
    }
    let bytes = &bytes[..line_end];
    thematic_break(bytes)
        || atx_heading(bytes)
        || code_fence(bytes)
        || bytes.first() == Some(&b'>')
        || list_item(bytes)
        || html_block_opener(bytes)
}

/// `scan_hrule`: three or more of one of `*`, `-`, `_`, spaces and tabs allowed between.
///
/// Public so a writer that projects source text into a document body escapes exactly the lines
/// this compiler reads as a rule: one predicate, both sides.
#[must_use]
pub fn thematic_break(bytes: &[u8]) -> bool {
    let Some(marker) = bytes
        .first()
        .copied()
        .filter(|byte| matches!(byte, b'*' | b'-' | b'_'))
    else {
        return false;
    };
    let mut count = 0usize;
    for byte in bytes {
        match *byte {
            b'\n' | b'\r' => break,
            matched if matched == marker => count += 1,
            b' ' | b'\t' => {}
            _ => return false,
        }
    }
    count >= 3
}

/// `scan_atx_heading`: one to six `#` then whitespace or the line's end.
fn atx_heading(bytes: &[u8]) -> bool {
    let level = bytes.iter().take_while(|byte| **byte == b'#').count();
    (1..=6).contains(&level)
        && bytes
            .get(level)
            .is_none_or(|byte| byte.is_ascii_whitespace())
}

/// `scan_code_fence`: three or more backticks or tildes, with no backtick in a backtick
/// opener's info string.
fn code_fence(bytes: &[u8]) -> bool {
    let Some(marker) = bytes
        .first()
        .copied()
        .filter(|byte| matches!(byte, b'`' | b'~'))
    else {
        return false;
    };
    let run = bytes.iter().take_while(|byte| **byte == marker).count();
    if run < 3 {
        return false;
    }
    if marker == b'`' {
        let suffix = &bytes[run..];
        let end = suffix
            .iter()
            .position(|byte| *byte == b'\n')
            .unwrap_or(suffix.len());
        if suffix[..end].contains(&b'`') {
            return false;
        }
    }
    true
}

/// `scan_listitem`: a bullet or an ordered marker with up to four spaces after it.
fn list_item(bytes: &[u8]) -> bool {
    let width = match bytes.first() {
        Some(b'-' | b'+' | b'*') => 1,
        Some(b'0'..=b'9') => {
            let digits = bytes
                .iter()
                .take(9)
                .take_while(|byte| byte.is_ascii_digit())
                .count();
            if !matches!(bytes.get(digits), Some(b'.' | b')')) {
                return false;
            }
            digits + 1
        }
        _ => return false,
    };
    let after = &bytes[width..];
    let indent = after.iter().take_while(|byte| **byte == b' ').count();
    indent <= 4 && (indent > 0 || after.first() == Some(&b'\n'))
}

/// `get_html_end_tag` / `starts_html_block_type_6`: a `<` followed by a known block tag.
fn html_block_opener(bytes: &[u8]) -> bool {
    let Some(rest) = bytes.strip_prefix(b"<") else {
        return false;
    };
    const BLOCK: [&[u8]; 4] = [b"pre", b"style", b"script", b"textarea"];
    const TYPE6: [&[u8]; 3] = [b"!--", b"?", b"![CDATA["];
    if BLOCK
        .iter()
        .chain(TYPE6.iter())
        .any(|tag| rest.len() >= tag.len() && rest[..tag.len()].eq_ignore_ascii_case(tag))
    {
        return true;
    }
    // Type 6: a known block-level tag name, delimited by whitespace, `>`, or `/`.
    let name = rest
        .iter()
        .take_while(|byte| byte.is_ascii_alphabetic())
        .count();
    let name = &rest[..name];
    const TYPE6_NAMES: [&[u8]; 25] = [
        b"address",
        b"article",
        b"aside",
        b"base",
        b"blockquote",
        b"body",
        b"caption",
        b"center",
        b"col",
        b"colgroup",
        b"dd",
        b"details",
        b"dialog",
        b"dir",
        b"div",
        b"dl",
        b"dt",
        b"fieldset",
        b"figcaption",
        b"figure",
        b"footer",
        b"form",
        b"frame",
        b"frameset",
        b"h1",
    ];
    TYPE6_NAMES
        .iter()
        .any(|known| known.eq_ignore_ascii_case(name))
        && rest
            .get(name.len())
            .is_none_or(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'>' | b'/'))
}

/// `scan_setext_heading`: a line of `=` or `-` only.
fn setext_underline(bytes: &[u8]) -> bool {
    let Some(marker) = bytes
        .first()
        .copied()
        .filter(|byte| matches!(byte, b'=' | b'-'))
    else {
        return false;
    };
    let run = bytes.iter().take_while(|byte| **byte == marker).count();
    run > 0
        && bytes[run..]
            .iter()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
        && run >= 1
}

/// `scan_blank_line`: whitespace and then the line's end.
///
/// "Whitespace somewhere" is not enough: the parser requires the run to reach an end of
/// line, so `" \"cap\" trailing"` is not a blank continuation and its title is refused.
fn scan_blank(bytes: &[u8], cursor: usize) -> bool {
    let after = &bytes[cursor.min(bytes.len())..];
    // Only spaces and tabs may precede the terminator; a `\n` here is the terminator
    // itself, not whitespace to skip past.
    let spaces = after
        .iter()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    matches!(after.get(spaces), None | Some(b'\n') | Some(b'\r'))
}

/// `scan_refdef_title`: `'…'`, `"…"` or `(…)`, possibly spanning a continuation line.
fn link_title(bytes: &[u8]) -> Option<usize> {
    let closing = match bytes.first()? {
        b'\'' => b'\'',
        b'"' => b'"',
        b'(' => b')',
        _ => return None,
    };
    let mut cursor = 1usize;
    while let Some(byte) = bytes.get(cursor) {
        match *byte {
            // A bare `(` cannot appear inside a parenthesised title, per the CommonMark
            // link-title rule the parser cites.
            b'(' if closing == b')' => return None,
            // A backslash escapes the next byte unconditionally here (the parser skips it
            // without checking that the byte is punctuation), so `"ti\"tle"` keeps its
            // quote. A backslash immediately before a line break escapes the break.
            b'\\' => {
                bytecount_advance(&mut cursor, bytes);
            }
            // A title may continue on the next line, but `scan_refdef_title` refuses the
            // continuation when the next line opens another block (a paragraph interrupt or a
            // setext underline) or is blank. Without those checks a title could run through the
            // heading line and close on a quote far below, extending a diagnostic past its
            // definition.
            b'\n' | b'\r' => {
                cursor += if *byte == b'\r' && bytes.get(cursor + 1) == Some(&b'\n') {
                    2
                } else {
                    1
                };
                let rest = &bytes[cursor..];
                // Slice the continuation **line** out of the tail: testing the whole tail
                // against a whitespace count can only fire when the entire remaining document
                // is blank, so it would never catch a blank continuation line.
                let line_end = rest
                    .iter()
                    .position(|byte| *byte == b'\n' || *byte == b'\r')
                    .unwrap_or(rest.len());
                let line = &rest[..line_end];
                let indent = line.iter().take_while(|byte| **byte == b' ').count();
                let content = &line[indent..];
                // A blank continuation line is not allowed, and a line that opens another
                // block ends the title.
                if content.iter().all(|byte| matches!(byte, b' ' | b'\t'))
                    || paragraph_interrupt(content)
                    || is_setext_underline_bytes(content)
                {
                    return None;
                }
                cursor += indent;
            }
            matched if matched == closing => return Some(cursor + 1),
            _ => cursor += 1,
        }
    }
    None
}

/// The destination run at `cursor` and its byte width, per `scan_link_dest` with
/// `LINK_MAX_NESTED_PARENS` (32).
fn link_destination(bytes: &[u8], cursor: usize) -> Option<(usize, ())> {
    let mut index = cursor;
    if bytes.get(index) == Some(&b'<') {
        index += 1;
        loop {
            match *bytes.get(index)? {
                b'\n' | b'\r' | b'<' => return None,
                b'>' => return Some((index + 1 - cursor, ())),
                b'\\' if bytes.get(index + 1).is_some_and(u8::is_ascii_punctuation) => index += 1,
                _ => {}
            }
            index += 1;
        }
    }
    let mut nest = 0usize;
    while let Some(byte) = bytes.get(index) {
        match *byte {
            0x00..=0x20 => break,
            b'(' => {
                if nest > 32 {
                    return None;
                }
                nest += 1;
            }
            b')' => {
                if nest == 0 {
                    break;
                }
                nest -= 1;
            }
            b'\\' if bytes.get(index + 1).is_some_and(u8::is_ascii_punctuation) => index += 1,
            _ => {}
        }
        index += 1;
    }
    // An unbalanced `(` makes the whole destination invalid: the parser returns `None`
    // when the run ends with nesting left open, so `/a(b` is not a destination at all.
    if nest != 0 || index == cursor {
        return None;
    }
    Some((index - cursor, ()))
}

/// An ATX heading line: one to six `#` bytes after at most three spaces, then a space or the
/// line's end. A setext heading's first line fails this test.
fn is_atx(line: &[u8]) -> bool {
    let indent = line.iter().take_while(|byte| **byte == b' ').count();
    if indent > 3 {
        return false;
    }
    let body = &line[indent..];
    let hashes = body.iter().take_while(|byte| **byte == b'#').count();
    (1..=6).contains(&hashes)
        && body
            .get(hashes)
            .is_none_or(|byte| *byte == b' ' || *byte == b'\t')
}

/// `[a-z0-9][a-z0-9._-]*`, at most 64 bytes.
fn is_id(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() <= 64
        && bytes
            .first()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        && bytes[1..].iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
}

/// The heading's text, taken verbatim from the source, and its byte range.
///
/// The parser's text events cannot be concatenated for this: inline markup such as
/// `**Setup**` emits a `Strong` tag whose delimiters live outside the text events, so
/// concatenation yields `Setup` and drops the `**`. The text is therefore the heading's own
/// source extent, with the ATX marker run, the leading whitespace, the trailing attribute
/// block, the setext underline and the trailing whitespace all removed — and the range says
/// where those bytes are, so a `heading_text_invalid` can point at the text rather than the
/// whole line.
fn heading_text_span<'a>(text: &'a str, heading: &Heading) -> (Range<usize>, &'a str) {
    let Some(source) = text.get(heading.range.clone()) else {
        return (heading.range.start..heading.range.start, "");
    };
    // Every trim below is expressed as an index into `source`, so the range stays exact.
    let mut start = 0usize;
    let mut end = source.len();
    while end > start && matches!(source.as_bytes()[end - 1], b'\n' | b'\r') {
        end -= 1;
    }
    if !heading.atx {
        // A setext extent spans its underline as well; the text ends before that line.
        if let Some(newline) = source[..end].rfind(['\n', '\r']) {
            if is_setext_underline(&source[newline + 1..end]) {
                end = newline;
            }
        }
    }
    while end > start && matches!(source.as_bytes()[end - 1], b' ' | b'\t') {
        end -= 1;
    }
    if heading.atx {
        let marker = source[start..end].len() - source[start..end].trim_start_matches('#').len();
        if (1..=6).contains(&marker)
            && source[start + marker..end]
                .chars()
                .next()
                .is_some_and(|byte| byte == ' ' || byte == '\t')
        {
            start += marker;
        }
    }
    while start < end && matches!(source.as_bytes()[start], b' ' | b'\t') {
        start += 1;
    }
    // The attribute block is identified exactly as
    // `extract_attribute_block_content_from_header_text` does: from the last `}` scan backwards
    // over anything that is not `{`, `}`, `<`, `>`, `\\`, `\n` or `\r`, and require a `{`
    // at the stopping point. Scanning to the last `{` instead would treat a brace *inside* the
    // text as an opener — `{kind=note}` alone is all block, but `A {b} c` is all text.
    if end > start && source.as_bytes()[end - 1] == b'}' {
        let mut probe = end - 1;
        while probe > start
            && !matches!(
                source.as_bytes()[probe - 1],
                b'{' | b'}' | b'<' | b'>' | b'\\' | b'\n' | b'\r'
            )
        {
            probe -= 1;
        }
        if probe > start && source.as_bytes()[probe - 1] == b'{' {
            end = probe - 1;
            while end > start && matches!(source.as_bytes()[end - 1], b' ' | b'\t') {
                end -= 1;
            }
        }
    }
    let range = heading.range.start + start..heading.range.start + end;
    (range.clone(), text.get(range).unwrap_or_default())
}

/// `scan_setext_heading` on bytes: a run of `=` or `-` and nothing else.
fn is_setext_underline_bytes(line: &[u8]) -> bool {
    let Some(marker) = line
        .first()
        .copied()
        .filter(|byte| *byte == b'=' || *byte == b'-')
    else {
        return false;
    };
    let run = line.iter().take_while(|byte| **byte == marker).count();
    run > 0
        && line[run..]
            .iter()
            .all(|byte| matches!(byte, b' ' | b'\t' | b'\n' | b'\r'))
}

/// Advance `cursor` past a backslash and the byte it escapes, unless that byte is a line
/// break (the parser leaves the break for the newline branch, which permits one).
fn bytecount_advance(cursor: &mut usize, bytes: &[u8]) {
    if !matches!(bytes.get(*cursor + 1), Some(b'\n' | b'\r')) {
        *cursor += 2;
    } else {
        *cursor += 1;
    }
}

/// Whether `line` is a setext underline: a run of `=` or `-` and nothing else.
fn is_setext_underline(line: &str) -> bool {
    let Some(marker) = line
        .chars()
        .next()
        .filter(|byte| *byte == '=' || *byte == '-')
    else {
        return false;
    };
    !line.is_empty() && line.chars().all(|byte| byte == marker)
}

/// The heading's text, verbatim from the source.
fn heading_text<'a>(text: &'a str, heading: &Heading) -> &'a str {
    heading_text_span(text, heading).1
}

/// Whether `line` is a setext underline: a run of `=` or `-` and nothing else.
/// One document's line boundaries, built once and then only searched.
///
/// Heading offsets arrive in document order, so a per-heading backward scan would
/// walk the same line repeatedly on pathological input (a `n`-times repeated
/// `##\r` with no LF is one physical line holding `n` headings). A binary search
/// over the pre-built index makes each lookup logarithmic and independent of how
/// many headings share a line.
struct LineIndex {
    lines: Vec<Range<usize>>,
}

impl LineIndex {
    fn new(bytes: &[u8]) -> Self {
        Self {
            lines: digest::line_ranges(bytes),
        }
    }

    /// The first byte of the physical line holding `offset`. The parser consumes a
    /// heading's indentation before recording its offset, so spans anchored on
    /// parser offsets alone would start two or three bytes late.
    ///
    /// A bare `\r` also ends a physical line for the parser: two setext headings can sit
    /// on one LF line separated by `\r` (measured). This scans back to the nearer of `\n`
    /// and `\r` so each such heading anchors on its own line, without changing the `\n`
    /// line index the digest normaliser relies on.
    fn start_of(bytes: &[u8], offset: usize) -> usize {
        bytes[..offset.min(bytes.len())]
            .iter()
            .rposition(|byte| *byte == b'\n' || *byte == b'\r')
            .map_or(0, |index| index + 1)
    }

    /// The physical line's content range around `offset`, its terminator excluded.
    ///
    /// Bounded by `\n` or `\r`, matching `start_of`: the parser treats a bare `\r` as a
    /// line end, so a line it recognises may be shorter than the `\n` index's line.
    fn range_of(bytes: &[u8], offset: usize) -> Range<usize> {
        let start = Self::start_of(bytes, offset);
        let end = bytes[start..]
            .iter()
            .position(|byte| *byte == b'\n' || *byte == b'\r')
            .map_or(bytes.len(), |offset_from_start| start + offset_from_start);
        start..end
    }
}

/// One heading's parse facts. The parser's own values only decide whether an
/// attribute block exists; spans come from the source so a violation points at
/// the token the author wrote.
struct Heading {
    level: u8,
    range: Range<usize>,
    /// How many enclosing blocks the parser had open when it started this
    /// heading. Zero means a top-level block, which is what the document's H1
    /// must be.
    depth: usize,
    /// Whether the parser read this as an ATX heading, so its marker run is stripped from
    /// the text. A setext heading reports `false`.
    atx: bool,
    has_attributes: bool,
}

struct Parsed {
    /// The first metadata block the parser emitted, wherever it started.
    metadata: Option<Range<usize>>,
    /// Every fenced code block's range, in source order.
    fences: Vec<Range<usize>>,
    /// Every top-level block range, in document order.
    top: Vec<Range<usize>>,
    /// Index into [`Self::headings`] of the first H1 that is a top-level block.
    /// A heading inside a quote or a list is not the document's name, so a
    /// nested H1 never fills this.
    first_h1: Option<usize>,
    headings: Vec<Heading>,
    html: Vec<Range<usize>>,
}

fn parse(text: &str) -> Parsed {
    let mut parsed = Parsed {
        metadata: None,
        fences: Vec::new(),
        top: Vec::new(),
        first_h1: None,
        headings: Vec::new(),
        html: Vec::new(),
    };
    let mut depth = 0usize;
    let mut html_block = false;
    for (event, range) in Parser::new_ext(text, digest::options()).into_offset_iter() {
        if depth == 0 {
            parsed.top.push(range.clone());
        }
        match event {
            Event::Start(tag) => {
                if let Tag::MetadataBlock(_) = tag {
                    // Keep the first event: a later metadata block is a different
                    // block, and replacing the first would let it hide the
                    // canonical one at byte zero.
                    parsed.metadata.get_or_insert_with(|| range.clone());
                }
                if let Tag::CodeBlock(CodeBlockKind::Fenced(_)) = tag {
                    parsed.fences.push(range.clone());
                }
                if let Tag::HtmlBlock = tag {
                    // One refusal per HTML block, not one per line event inside it.
                    parsed.html.push(range.clone());
                    html_block = true;
                }
                if let Tag::Heading {
                    level,
                    id,
                    classes,
                    attrs,
                } = tag
                {
                    if level == HeadingLevel::H1 && depth == 0 {
                        parsed.first_h1.get_or_insert(parsed.headings.len());
                    }
                    let start = range.start;
                    parsed.headings.push(Heading {
                        level: level as u8,
                        range,
                        depth,
                        // A setext heading's extent begins with its text; an ATX one begins
                        // with its marker run. Reading the source at the extent's start is
                        // enough to tell them apart, so no second scan is needed.
                        atx: text.as_bytes().get(start).is_some_and(|byte| *byte == b'#'),
                        has_attributes: id.is_some() || !classes.is_empty() || !attrs.is_empty(),
                    });
                }
                depth += 1;
            }
            Event::End(end) => {
                depth = depth.saturating_sub(1);

                if matches!(end, TagEnd::HtmlBlock) {
                    html_block = false;
                }
            }
            Event::InlineHtml(_) => parsed.html.push(range),
            Event::Html(_) if !html_block => parsed.html.push(range),
            _ => {}
        }
    }
    parsed
}

/// One attribute token inside a heading's trailing `{...}` block.
struct Attribute {
    id: bool,
    class: bool,
    /// The whole token, `#`/`.` prefix and value included.
    token: Range<usize>,
    /// The key text, or the id/class value, without its `#` or `.`.
    name: Range<usize>,
    /// The value run after `=`, when the token has one.
    value: Option<Range<usize>>,
}

impl Attribute {
    fn is_named(&self, name: &str, text: &str) -> bool {
        !self.id && !self.class && text.get(self.name.clone()) == Some(name)
    }
}

/// Tokenise the heading line's trailing attribute block. A heading whose text
/// merely holds braces is not a block: the parser saw no attributes, and this is
/// only called when it did.
///
/// The trailing-whitespace trim matches the pinned parser's own boundary
/// (`\n`, `\r`, space and tab). Trimming spaces alone would miss a tab-suffixed
/// block the parser recognized, and report the block's attributes as absent.
fn attributes(line: &str, base: usize) -> Vec<Attribute> {
    let trimmed = line.trim_end_matches(['\n', '\r', ' ', '\t']);
    let Some(brace) = trimmed.strip_suffix('}').and_then(|head| head.rfind('{')) else {
        return Vec::new();
    };
    let inner = &trimmed[brace + 1..trimmed.len() - 1];
    let mut out = Vec::new();
    let mut cursor = 0usize;
    while cursor < inner.len() {
        if inner.as_bytes()[cursor].is_ascii_whitespace() {
            cursor += 1;
            continue;
        }
        let start = cursor;
        while cursor < inner.len() && !inner.as_bytes()[cursor].is_ascii_whitespace() {
            cursor += 1;
        }
        let token_start = base + brace + 1 + start;
        out.push(token(&inner[start..cursor], token_start));
    }
    out
}

fn token(text: &str, start: usize) -> Attribute {
    let end = start + text.len();
    let token = start..end;
    match text.as_bytes().first() {
        Some(b'#') => Attribute {
            id: true,
            class: false,
            token,
            name: start + 1..end,
            value: None,
        },
        Some(b'.') => Attribute {
            id: false,
            class: true,
            token,
            name: start + 1..end,
            value: None,
        },
        _ => match text.find('=') {
            Some(equal) => Attribute {
                id: false,
                class: false,
                token,
                name: start..start + equal,
                value: (start + equal + 1 < end).then_some(start + equal + 1..end),
            },
            None => Attribute {
                id: false,
                class: false,
                token,
                name: start..end,
                value: None,
            },
        },
    }
}
