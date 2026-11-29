//! Differential oracle for the invisible-definition scan.
//!
//! The definition scanner has to agree with the pinned parser about which bytes the parser
//! consumes **without emitting any event**. Rather than assert a hand-written list of cases
//! (which would drift with each reviewer counterexample), this file takes the parser's own
//! event stream as the oracle: any byte range in the pre-H1 region that the parser consumed
//! but never covered with an event is invisible, and every maximal run of such bytes must
//! appear as exactly one `content_before_h1` diagnostic.
//!
//! The matrix is generated from a grammar of fragments, so a future divergence fails here
//! instead of in a review round.

use std::ops::Range;

use mindcore_knowledge::CanonicalCompiler;
use mindcore_spi::knowledge::Compiler;
use pulldown_cmark::{Event, Options, Parser, Tag};

const META: &str = "---\ncanonical_path: a/b\nsummary: s\n---\n\n";

/// The header with **no** blank line after the closing delimiter, for the adjacent case.
const HEADER: &str = "---\ncanonical_path: a/b\nsummary: s\n---\n";

/// The dialect's options, duplicated here on purpose: the oracle must not share the
/// compiler's option helper, or a change to it would move both sides of the comparison.
fn oracle_options() -> Options {
    Options::ENABLE_YAML_STYLE_METADATA_BLOCKS | Options::ENABLE_HEADING_ATTRIBUTES
}

/// The byte offsets of the pre-H1 region, and the set the parser covered with an event.
///
/// "Covered" is deliberately literal: every event's own offset range is marked. A byte the
/// parser consumed as part of a block's text is therefore covered, and a byte it skipped
/// entirely — a definition's bytes, a blank line, a list marker — is not.
fn parser_oracle(document: &str) -> Vec<Range<usize>> {
    let bytes = document.as_bytes();
    let mut covered = vec![false; bytes.len()];
    let mut top_level_h1 = None;
    let mut depth = 0usize;
    for (event, range) in Parser::new_ext(document, oracle_options()).into_offset_iter() {
        if depth == 0 {
            if let Event::Start(Tag::Heading {
                level: pulldown_cmark::HeadingLevel::H1,
                ..
            }) = event
            {
                top_level_h1.get_or_insert(range.start);
            }
        }
        for offset in range.clone() {
            if let Some(slot) = covered.get_mut(offset) {
                *slot = true;
            }
        }
        match event {
            Event::Start(_) => depth += 1,
            Event::End(_) => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    // Without a top-level H1 the document is already refused for its shape, and there is
    // no "before the H1" region to compare; the generator always supplies one, so this
    // only guards the case where a fence swallowed it.
    let Some(h1) = top_level_h1 else {
        return Vec::new();
    };
    let limit = {
        let start = h1;
        bytes[..start]
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1)
    };
    // The metadata block is the document's own header, not content before the H1.
    let header_end = header_end(document);
    uncovered_runs(&covered, header_end..limit, bytes)
        .into_iter()
        .filter(|run| !is_blank_run(bytes, run))
        .collect()
}

/// The byte just past a metadata block's closing delimiter, or 0 when none is present.
///
/// The parser's block range swallows the blank line after the closing marker, so this
/// re-derives the marker's own end from the raw bytes: the closing delimiter is the first
/// line after the opener that is three hyphens or three periods.
fn header_end(document: &str) -> usize {
    let mut offset = 0usize;
    let mut first = true;
    for line in document.split_inclusive('\n') {
        if first {
            if line.trim_end_matches(['\n', '\r']) != "---" {
                return 0;
            }
            first = false;
        } else {
            let trimmed = line.trim_end_matches(['\n', '\r']);
            let marker = trimmed.as_bytes().first().copied();
            let closing = matches!(marker, Some(b'-' | b'.'))
                && trimmed.len() >= 3
                && trimmed
                    .bytes()
                    .take_while(|byte| Some(*byte) == marker)
                    .count()
                    == 3
                && trimmed[3..].bytes().all(|byte| byte == b' ');
            if closing {
                return offset + line.len();
            }
        }
        offset += line.len();
    }
    0
}

/// Whether every byte in `run` is whitespace, i.e. a blank line's bytes rather than
/// consumed content.
fn is_blank_run(bytes: &[u8], run: &Range<usize>) -> bool {
    bytes[run.clone()].iter().all(u8::is_ascii_whitespace)
}

/// Maximal runs of uncovered bytes in `region`, with the line terminators trimmed off.
///
/// A definition's bytes are invisible, and so are the newlines around it. The grammar's
/// diagnostic names the definition, not the blank space that follows it, so the run is
/// trimmed to its content: leading spaces (part of an indented opener) are kept, trailing
/// line terminators are not.
fn uncovered_runs(covered: &[bool], region: Range<usize>, bytes: &[u8]) -> Vec<Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    for offset in region.clone() {
        match (covered.get(offset).copied().unwrap_or(true), start) {
            (false, None) => start = Some(offset),
            (true, Some(from)) => {
                runs.push(from..offset);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(from) = start {
        runs.push(from..region.end);
    }
    // Split each run at line breaks first: a blank line between a definition and the H1
    // is layout, not consumed content, so it ends the definition's range.
    let mut pieces = Vec::new();
    for run in runs {
        let mut from = run.start;
        for (offset, byte) in bytes[run.clone()].iter().enumerate() {
            if *byte == b'\n' {
                pieces.push(from..run.start + offset);
                from = run.start + offset + 1;
            }
        }
        pieces.push(from..run.end);
    }
    pieces
        .into_iter()
        .filter(|piece| !is_blank_run(bytes, piece) && piece.end > piece.start)
        .collect()
}

/// Generated definition bodies: the fragments whose combinations exercise the scanner's
/// branches. Deliberately includes malformed forms — they are the ones that separate a
/// faithful transcription from a permissive approximation.
const DEFECTS: [&str; 12] = [
    "[a]: http://one.example\n",
    "[a]: http://one.example \"title\"\n",
    "[a]: http://one.example 'title'\n",
    "[a]: http://one.example (title)\n",
    "[a]: http://one.example \"title\" trailing\n",
    "[a]: http://one.example/a(b)c\n",
    "[a]: http://one.example/a(b\n",
    "[a]: http://one.example/a((b))\n",
    "[a]: <http://one.example>\n",
    "[a]: <http://one.example\n",
    "[a]: http://one.example\n[b]: http://two.example\n",
    "[a]: http://one.example/nodest\n[b]: http://two.example\n",
];

/// Interruptions that a definition's gap has to notice.
const INTERRUPTS: [&str; 8] = [
    "\n",
    "\n\n",
    "\n# Heading\n",
    "\n---\n",
    "\n```\n",
    "\n> quote\n",
    "\n- item\n",
    "\n=== \n",
];

fn compile(document: &str) -> mindcore_spi::knowledge::Compilation {
    CanonicalCompiler
        .compile(document.as_bytes())
        .expect("compilation never fails")
}

fn reported(document: &str) -> Vec<Range<usize>> {
    compile(document)
        .violations
        .iter()
        .filter(|violation| violation.rule == "content_before_h1")
        .map(|violation| violation.span.clone())
        .collect()
}

/// The oracle's verdict for a document, with the header excluded.
fn expected_definitions(document: &str) -> Vec<Range<usize>> {
    parser_oracle(document)
}

/// The generated matrix: each defect alone, each defect followed by each interruption, and
/// consecutive pairs of defects.
fn matrix() -> Vec<String> {
    let mut cases = Vec::new();
    for defect in DEFECTS {
        cases.push(format!("{META}{defect}\n# Title\n"));
        for interrupt in INTERRUPTS {
            cases.push(format!("{META}{defect}{interrupt}\n# Title\n"));
        }
    }
    for left in DEFECTS {
        for right in DEFECTS {
            cases.push(format!("{META}{left}{right}\n# Title\n"));
        }
    }
    // The same lines inside a fence are content, never definitions.
    for defect in DEFECTS {
        cases.push(format!("{META}```\n{defect}```\n\n# Title\n"));
    }
    // A definition directly after the metadata closing delimiter, with no blank line: the
    // closer ends a block, so the next line is a block start. (PR #76 finding 1.)
    for defect in DEFECTS {
        cases.push(format!("{HEADER}{defect}\n# Title\n"));
    }
    // Escaped-title and duplicate-label forms the reviewer named.
    for body in [
        "[a]: http://x \"ti\\\"tle\"\n",
        "[a]: http://x 'ti\\'tle'\n",
        "[a]: http://x (ti\\)tle)\n",
        "[a]: http://a1\n[a]: http://a2\n",
        "[a]: http://a1\n[b]: http://a2\n[a]: http://a3\n",
        // Title continuation shapes. The closing quote sits after the interrupting line, so a
        // title that ran past it would close there and make the definition invisible; a correct
        // scan refuses at the interruption and leaves the lines visible. The H1 is appended
        // **after** these bodies, so the bytes under test stay inside the oracle's pre-H1 region.
        "[a]: http://x \"cap\n## H \"x\"\nmore\n",
        "[a]: http://x \"cap\n---\nend\"\n",
        "[a]: http://x \"cap\n\nmore \"q\"\n",
        "[a]: http://x \"ti\\\"tle\"\n\nbody \"here\"\n",
        // A closed title on the first line: no continuation branch is entered.
        "[a]: http://x \"cap\"\n",
    ] {
        cases.push(format!("{META}{body}\n# Title\n"));
        cases.push(format!("{HEADER}{body}\n# Title\n"));
    }
    cases
}

#[test]
fn the_scanner_agrees_with_the_parser_on_every_generated_definition_form() {
    let mut failures = Vec::new();
    for document in matrix() {
        let expected = expected_definitions(&document);
        let actual = reported(&document);
        // `content_before_h1` also reports visible blocks before the H1, so compare only
        // the ranges that fall in the oracle's uncovered set: every uncovered run must be
        // reported, and every reported range must be either an uncovered run or a block
        // the parser did emit.
        let reported_set: Vec<Range<usize>> = actual.clone();
        for run in &expected {
            if !reported_set.contains(run) {
                failures.push(format!(
                    "missing {run:?} in {document:?}\n  oracle: {expected:?}\n  actual: {actual:?}"
                ));
            }
        }
        // Nothing may be reported as a definition that the parser did not leave invisible,
        // unless it is a block the parser emitted (a paragraph or a fence carrying it).
        for span in &actual {
            if !expected.contains(span) && !emitted_block(&document, span) {
                failures.push(format!(
                    "spurious {span:?} in {document:?}\n  oracle: {expected:?}\n  actual: {actual:?}"
                ));
            }
        }
    }
    assert!(
        failures.is_empty(),
        "{} differential failures:\n{}",
        failures.len(),
        failures.join("\n")
    );
}

/// Whether the parser emitted anything whose range is exactly `span`.
///
/// A block the compiler reports as `content_before_h1` is a visible block, and the
/// compiler points at the whole block's range. A `Rule` (thematic break) is a leaf
/// event rather than a `Start`, so the test must accept any event, not only starts.
fn emitted_block(document: &str, span: &Range<usize>) -> bool {
    Parser::new_ext(document, oracle_options())
        .into_offset_iter()
        .any(|(_, range)| &range == span)
}
