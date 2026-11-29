//! Fixture-corpus assertions: one positive document asserted field by field and
//! every negative document asserted against its complete declared diagnostic set.

use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};

use mindcore_knowledge::{grammar, CanonicalCompiler, VERSION};
use mindcore_spi::knowledge::{Compilation, Compiler};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The compiled bytes plus the expectations the file declares, both after the
/// leading `# expect:` comment lines are stripped.
fn load(name: &str) -> (Vec<u8>, Vec<(&'static str, Range<usize>)>) {
    let raw = fs::read(fixtures().join(name)).expect("fixture reads");
    let mut body = Vec::new();
    let mut expected = Vec::new();
    let mut in_header = true;
    for line in raw.split_inclusive(|byte| *byte == b'\n') {
        match line.strip_prefix(b"# expect:").filter(|_| in_header) {
            Some(spec) => expected.push(expectation(spec)),
            None => {
                in_header = false;
                body.extend_from_slice(line);
            }
        }
    }
    (body, expected)
}

/// The rule constant a fixture names, so the assertion compares against the
/// documented wire name rather than against whatever the compiler emits.
fn rule(name: &str) -> &'static str {
    const RULES: [&str; 23] = [
        grammar::DOCUMENT_NOT_UTF8,
        grammar::DOCUMENT_CARRIAGE_RETURN,
        grammar::METADATA_MISSING,
        grammar::METADATA_UNTERMINATED,
        grammar::METADATA_LINE_INVALID,
        grammar::METADATA_DUPLICATE_KEY,
        grammar::METADATA_UNKNOWN_KEY,
        grammar::METADATA_KEY_MISSING,
        grammar::METADATA_VALUE_INVALID,
        grammar::CONTENT_BEFORE_H1,
        grammar::HEADING_H1_MISSING,
        grammar::HEADING_H1_MULTIPLE,
        grammar::HEADING_H1_ATTRIBUTE,
        grammar::HEADING_NOT_ATX,
        grammar::HEADING_ID_MISSING,
        grammar::HEADING_ID_INVALID,
        grammar::HEADING_ID_DUPLICATE,
        grammar::HEADING_KIND_MISSING,
        grammar::HEADING_KIND_INVALID,
        grammar::HEADING_ATTR_UNEXPECTED,
        grammar::HEADING_TEXT_INVALID,
        grammar::HTML_NOT_ALLOWED,
        grammar::TRAILING_WHITESPACE,
    ];
    RULES
        .into_iter()
        .find(|candidate| *candidate == name)
        .unwrap_or_else(|| panic!("fixture names an unknown rule: {name}"))
}

fn expectation(spec: &[u8]) -> (&'static str, Range<usize>) {
    let spec = std::str::from_utf8(spec).expect("expectation is ASCII");
    let mut named = None;
    let mut span = None;
    for field in spec.split_whitespace() {
        if let Some(name) = field.strip_prefix("rule=") {
            named = Some(rule(name));
        }
        if let Some(range) = field.strip_prefix("span=") {
            let (start, end) = range.split_once("..").expect("span is `start..end`");
            span = Some(
                start.parse::<usize>().expect("span start is decimal")
                    ..end.parse::<usize>().expect("span end is decimal"),
            );
        }
    }
    (
        named.expect("expectation names a rule"),
        span.expect("expectation names a span"),
    )
}

fn compile(name: &str) -> Compilation {
    let (body, _) = load(name);
    CanonicalCompiler
        .compile(&body)
        .expect("compilation never fails")
}

fn reported(compilation: &Compilation) -> Vec<(&'static str, Range<usize>)> {
    compilation
        .violations
        .iter()
        .map(|violation| (violation.rule, violation.span.clone()))
        .collect()
}

fn sorted(mut set: Vec<(&'static str, Range<usize>)>) -> Vec<(&'static str, Range<usize>)> {
    set.sort_by(|left, right| (left.1.start, left.0).cmp(&(right.1.start, right.0)));
    set
}

#[test]
fn version_is_pinned() {
    assert_eq!(CanonicalCompiler.version(), "canonical-knowledge/2");
    assert_eq!(VERSION, CanonicalCompiler.version());
}

#[test]
fn positive_document_compiles_clean() {
    let (body, expected) = load("positive-valid.md");
    assert!(
        expected.is_empty(),
        "the positive fixture declares no refusal"
    );
    let compilation = CanonicalCompiler
        .compile(&body)
        .expect("compilation never fails");
    assert_eq!(compilation.violations, Vec::new());
    assert_eq!(body.len(), 521);
    assert_eq!(
        compilation.digest, "658570a685bdaff5668bf8e55f4dfe08",
        "the document digest covers the normalised whole document"
    );
}

#[test]
fn positive_document_metadata_card() {
    let compilation = compile("positive-valid.md");
    let card = compilation.metadata.expect("the block parses");
    assert_eq!(card.canonical_path, "mind-notes/why-seams");
    assert_eq!(card.summary, "Why the seams are traits over DTOs");
    assert_eq!(card.kind.as_deref(), Some("decision"));
    assert_eq!(card.tags, ["architecture", "seams"]);
}

#[test]
fn positive_document_sections_and_outline() {
    let compilation = compile("positive-valid.md");
    assert_eq!(
        compilation.outline,
        [
            "2\twhy-seams\tdecision\tDecision",
            "2\tcost\ttrade-off\tCost",
            "3\tcost-detail\tnote\tDetail",
        ]
    );
    let sections: Vec<(&str, &str, u8, &str, Range<usize>)> = compilation
        .sections
        .iter()
        .map(|section| {
            (
                section.id.as_str(),
                section.heading.as_str(),
                section.level,
                section.kind.as_str(),
                section.span.clone(),
            )
        })
        .collect();
    assert_eq!(
        sections,
        [
            ("why-seams", "Decision", 2, "decision", 204..387),
            ("cost", "Cost", 2, "trade-off", 387..445),
            ("cost-detail", "Detail", 3, "note", 445..521),
        ]
    );
}

#[test]
fn positive_document_digests() {
    let compilation = compile("positive-valid.md");
    let digests: Vec<(&str, &str, &str)> = compilation
        .sections
        .iter()
        .map(|section| {
            (
                section.id.as_str(),
                section.span_digest.as_str(),
                section.fingerprint.as_str(),
            )
        })
        .collect();
    assert_eq!(
        digests,
        [
            (
                "why-seams",
                "26bf4cd5787914880c39c5a8918c0a5e",
                "359760faaf606b6068c1a9bb8a0ba4ec",
            ),
            (
                "cost",
                "8a50e815363ae209a083645c484f4871",
                "7bb0759a0a682b863ce423f7048f7992",
            ),
            (
                "cost-detail",
                "a3e80cf3adc794a38f6c1ca6a3d71db4",
                "302cf9e1f91fd742ce5082d15ca3ef4b",
            ),
        ]
    );
}

/// Each `id_span` names the id token itself: no `#`, no attribute braces, and the
/// exact bytes that equal the section's id.
#[test]
fn positive_document_id_spans_name_the_id_tokens() {
    let (body, _) = load("positive-valid.md");
    let compilation = compile("positive-valid.md");
    let id_spans: Vec<Range<usize>> = compilation
        .sections
        .iter()
        .map(|section| section.id_span.clone())
        .collect();
    assert_eq!(id_spans, [218..227, 397..401, 458..469]);
    for section in &compilation.sections {
        assert_eq!(
            &body[section.id_span.clone()],
            section.id.as_bytes(),
            "`{}`'s id_span is its own token",
            section.id
        );
        assert_ne!(
            &body[section.id_span.start - 1..section.id_span.start],
            b" ",
            "the span excludes the `#` but not the token"
        );
    }
}

/// The card's `canonical_path_span` names the path value, not the key, the colon
/// or the separating space.
#[test]
fn positive_document_canonical_path_span_names_the_value() {
    let (body, _) = load("positive-valid.md");
    let compilation = compile("positive-valid.md");
    let card = compilation.metadata.expect("the block parses");
    assert_eq!(
        &body[card.canonical_path_span.clone()],
        card.canonical_path.as_bytes()
    );
    assert_eq!(card.canonical_path_span, 20..40);
    assert_eq!(
        &body[card.canonical_path_span.start - 2..card.canonical_path_span.start],
        b": ",
        "the span starts right after the colon and its one space"
    );
}

/// The positive document spans exactly the section boundaries it declares, so a
/// hydration can be checked against the bytes the span names.
#[test]
fn positive_document_spans_are_verbatim_slices() {
    let (body, _) = load("positive-valid.md");
    let compilation = compile("positive-valid.md");
    for section in &compilation.sections {
        let slice = &body[section.span.clone()];
        assert!(slice.starts_with(b"#"), "a span starts at its heading line");
        assert!(slice.ends_with(b"\n"));
    }
}

#[test]
fn negative_fixtures_report_their_complete_diagnostic_set() {
    let mut names: Vec<String> = fs::read_dir(fixtures())
        .expect("fixture directory reads")
        .map(|entry| {
            entry
                .expect("entry reads")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("negative-") && name.ends_with(".md"))
        .collect();
    names.sort();
    // 23 rule-named fixtures, plus the two document-shape cases D22 adds: a
    // container is not the document's heading (the rule table reports no H1) and a
    // link-reference definition is invisible content before it.
    assert_eq!(
        names.len(),
        25,
        "one negative fixture per rule, plus the two shape cases"
    );

    for name in names {
        let (body, expected) = load(&name);
        let compilation = CanonicalCompiler
            .compile(&body)
            .expect("compilation never fails");
        assert_eq!(
            reported(&compilation),
            sorted(expected),
            "{name} must report exactly its declared diagnostics"
        );
    }
}

/// The dialect's boundary cases the fixture corpus cannot isolate as one
/// negative file: two hard-break forms, an unclosed fence, a repeated attribute
/// key and a closing-metadata delimiter with trailing spaces.
mod boundary {
    use super::*;

    const HEAD: &str = "---\ncanonical_path: a/b\nsummary: s\n---\n\n# Title\n\n";

    fn compile_body(body: &str) -> Compilation {
        CanonicalCompiler
            .compile(format!("{HEAD}{body}").as_bytes())
            .expect("compilation never fails")
    }

    #[test]
    fn explicit_hard_break_is_accepted() {
        let compilation = compile_body("## Sec {#sec kind=note}\n\nlead\\\nnext\n");
        assert_eq!(compilation.violations, Vec::new());
    }

    #[test]
    fn two_trailing_spaces_are_refused() {
        let compilation = compile_body("## Sec {#sec kind=note}\n\nlead  \nnext\n");
        let rules: Vec<&str> = compilation.violations.iter().map(|v| v.rule).collect();
        assert_eq!(rules, ["trailing_whitespace"]);
    }

    #[test]
    fn trailing_whitespace_inside_a_fence_is_content() {
        let compilation = compile_body("## Sec {#sec kind=note}\n\n```\ncode  \n```\n");
        assert_eq!(compilation.violations, Vec::new());
    }

    #[test]
    fn an_unclosed_fence_runs_to_end_of_input() {
        let compilation = compile_body("## Sec {#sec kind=note}\n\n```\ncode  \n\n");
        assert_eq!(compilation.violations, Vec::new());
    }

    #[test]
    fn a_repeated_kind_reports_the_repeated_attribute() {
        let compilation = compile_body("## Sec {#sec kind=note kind=other}\n\nBody.\n");
        let reported: Vec<(&str, Range<usize>)> = compilation
            .violations
            .iter()
            .map(|v| (v.rule, v.span.clone()))
            .collect();
        // The parser keeps the last `kind`, so the earlier one is the
        // unexpected attribute and reports at its own whole token.
        assert_eq!(reported, [("heading_attr_unexpected", 62..71)]);
    }

    #[test]
    fn a_closing_delimiter_with_trailing_spaces_still_closes_the_block() {
        let compilation = CanonicalCompiler
            .compile(b"---\ncanonical_path: a/b\nsummary: s\n--- \n\n# Title\n")
            .expect("compilation never fails");
        assert!(compilation.metadata.is_some(), "the block parsed");
        let rules: Vec<&str> = compilation.violations.iter().map(|v| v.rule).collect();
        assert_eq!(rules, ["trailing_whitespace"]);
        assert_eq!(compilation.violations[0].span, 38..39);
    }

    #[test]
    fn a_blank_line_right_after_the_opening_delimiter_is_unterminated() {
        let compilation = CanonicalCompiler
            .compile(b"---\n\ncanonical_path: a/b\n---\n\n# Title\n")
            .expect("compilation never fails");
        assert_eq!(compilation.metadata, None);
        let rules: Vec<&str> = compilation.violations.iter().map(|v| v.rule).collect();
        assert!(rules.contains(&"metadata_unterminated"), "{rules:?}");
    }

    #[test]
    fn a_three_dot_closing_marker_closes_the_block() {
        let compilation = CanonicalCompiler
            .compile(b"---\ncanonical_path: a/b\nsummary: s\n...\n\n# Title\n")
            .expect("compilation never fails");
        assert_eq!(compilation.violations, Vec::new());
        let card = compilation.metadata.expect("the block parses");
        assert_eq!(card.canonical_path, "a/b");
        assert!(card.tags.is_empty(), "an absent `tags` key means no tags");
        assert_eq!(card.kind, None);
    }

    #[test]
    fn a_document_without_sections_has_an_empty_outline() {
        let compilation = compile_body("");
        assert!(compilation.sections.is_empty());
        assert!(compilation.outline.is_empty());
        assert_eq!(compilation.violations, Vec::new());
    }
}
