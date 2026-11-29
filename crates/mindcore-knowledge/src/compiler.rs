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

use crate::digest;
use crate::grammar::{self, violation};
use crate::metadata;

/// Pinned into every view compiled by this implementation.
pub const VERSION: &str = "canonical-knowledge/2";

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
    let first_line = lines.range_of(0);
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
        let h1_start = lines.start_of(parsed.headings[first_h1].range.start);
        for block in &parsed.top {
            if block.start < h1_start && Some(block) != canonical.as_ref() {
                violations.push(violation(grammar::CONTENT_BEFORE_H1, block.clone()));
            }
        }
        // A link-reference definition emits no event, so it cannot appear in `top`.
        // It is the one construct the parser consumes invisibly, and it still counts
        // as content before the H1.
        for definition in link_reference_definitions(text, &lines, h1_start) {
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
        let start = lines.start_of(heading.range.start);
        let line = lines.range_of(heading.range.start);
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
        let end = parsed
            .headings
            .get(index + 1)
            .map_or(text.len(), |next| lines.start_of(next.range.start));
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
    let attributes = attributes(&text[line.clone()], line.start);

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
    let invalid = heading_text(text, heading)
        .as_bytes()
        .iter()
        .any(|byte| *byte < 0x20 || *byte == 0x7f)
        || heading.text.is_none();
    if invalid {
        violations.push(violation(
            grammar::HEADING_TEXT_INVALID,
            heading.text.clone().unwrap_or_else(|| line.clone()),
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

/// The byte ranges of link-reference definitions in `text` before `limit`.
///
/// A definition is `[label]: destination [title]` at up to three spaces of indent,
/// and the parser consumes it without emitting an event — so it never shows up as
/// a block, yet the grammar counts it as content before the H1. The scan reuses the
/// document's line index and reads the raw bytes, so it needs no second parse; the
/// label must be non-empty and hold no unescaped `]`, which is the parser's rule for
/// a definition rather than an inline link.
fn link_reference_definitions(text: &str, lines: &LineIndex, limit: usize) -> Vec<Range<usize>> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    for line in lines.lines.iter() {
        if line.start >= limit {
            break;
        }
        let content = &bytes[line.clone()];
        let indent = content.iter().take_while(|byte| **byte == b' ').count();
        if indent > 3 || content.get(indent) != Some(&b'[') {
            continue;
        }
        let Some(close) = content[indent + 1..].iter().position(|byte| *byte == b']') else {
            continue;
        };
        let label = &content[indent + 1..indent + 1 + close];
        // A definition's label is non-empty, holds no unescaped `]` (already
        // excluded by the first `]`) and is followed by `:`.
        if label.is_empty() || content.get(indent + 1 + close + 1) != Some(&b':') {
            continue;
        }
        out.push(line.clone());
    }
    out
}

/// An ATX heading line: one to six `#` bytes after at most three spaces, then a
/// space or the line's end. A setext heading's first line fails this test.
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

/// The heading's text, taken verbatim from the source.
fn heading_text<'a>(text: &'a str, heading: &Heading) -> &'a str {
    heading
        .text
        .clone()
        .and_then(|range| text.get(range))
        .unwrap_or_default()
}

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

    /// The index of the line holding `offset`, clamped to an existing line.
    fn line_of(&self, offset: usize) -> usize {
        self.lines
            .partition_point(|line| line.start <= offset)
            .saturating_sub(1)
    }

    /// The first byte of the physical line holding `offset`. The parser consumes a
    /// heading's indentation before recording its offset, so spans anchored on
    /// parser offsets alone would start two or three bytes late.
    fn start_of(&self, offset: usize) -> usize {
        let index = self.line_of(offset);
        self.lines.get(index).map_or(0, |line| line.start)
    }

    /// The line's content range, its terminator excluded.
    fn range_of(&self, offset: usize) -> Range<usize> {
        self.lines
            .get(self.line_of(offset))
            .cloned()
            .unwrap_or(0..0)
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
    /// The heading text's own byte range: the source slice without the
    /// attribute braces, or `None` when the heading has no text at all.
    text: Option<Range<usize>>,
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
    let mut open: Option<usize> = None;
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
                    parsed.headings.push(Heading {
                        level: level as u8,
                        range,
                        depth,
                        text: None,
                        has_attributes: id.is_some() || !classes.is_empty() || !attrs.is_empty(),
                    });
                    open = Some(parsed.headings.len() - 1);
                }
                depth += 1;
            }
            Event::End(end) => {
                depth = depth.saturating_sub(1);
                if matches!(end, TagEnd::Heading(_)) {
                    open = None;
                }
                if matches!(end, TagEnd::HtmlBlock) {
                    html_block = false;
                }
            }
            // Every text node widens the heading's text range; the value is the
            // source slice, never the decoded event text.
            Event::Text(_) | Event::Code(_) => {
                if let Some(index) = open {
                    let heading = &mut parsed.headings[index];
                    heading.text = Some(match heading.text.take() {
                        None => range,
                        Some(span) => span.start..range.end,
                    });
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
