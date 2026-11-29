//! One regression per finding of the task-3 review (F1–F8). Each asserts the
//! behaviour the review named, on the exact bytes it named, so a later change
//! that reintroduces the defect fails here rather than only in review.

use std::ops::Range;

use mindcore_knowledge::{digest, CanonicalCompiler};
use mindcore_spi::knowledge::{Compilation, Compiler};

const PRE: &str = "---\ncanonical_path: a/b\nsummary: s\n---\n\n# Title\n\n";

fn compile(document: &str) -> Compilation {
    CanonicalCompiler
        .compile(document.as_bytes())
        .expect("compilation never fails")
}

fn reported(compilation: &Compilation) -> Vec<(&'static str, Range<usize>)> {
    compilation
        .violations
        .iter()
        .map(|violation| (violation.rule, violation.span.clone()))
        .collect()
}

fn rules(compilation: &Compilation) -> Vec<&'static str> {
    compilation
        .violations
        .iter()
        .map(|violation| violation.rule)
        .collect()
}

fn section<'a>(compilation: &'a Compilation, id: &str) -> &'a mindcore_spi::knowledge::Section {
    compilation
        .sections
        .iter()
        .find(|section| section.id == id)
        .unwrap_or_else(|| panic!("section `{id}` compiled"))
}

/// F1: the parser records a heading's offset at its first `#`, past any consumed
/// indentation. A span anchored there would start two bytes late and would hash
/// the child's spaces as the parent's body bytes.
#[test]
fn indented_child_heading_anchors_both_spans_at_the_physical_line_start() {
    let indented = compile(&format!(
        "{PRE}## Parent {{#p kind=note}}\n\nbody\n\n  ### Child {{#c kind=note}}\nchild\n"
    ));
    let flush = compile(&format!(
        "{PRE}## Parent {{#p kind=note}}\n\nbody\n\n### Child {{#c kind=note}}\nchild\n"
    ));

    // The child's `###` sits at byte 83 but its line starts at 81; the parent
    // stops at 81 and the child starts there, so neither span holds the other's
    // bytes.
    assert_eq!(section(&indented, "p").span, 49..81);
    assert_eq!(section(&indented, "c").span, 81..114);
    assert_eq!(
        &indented.sections[1].span,
        &section(&indented, "c").span,
        "sections are ordered by document position"
    );

    // Indenting only the child changes the child's own bytes and nothing of the
    // parent's.
    assert_eq!(
        section(&indented, "p").fingerprint,
        section(&flush, "p").fingerprint,
        "a child's indentation is outside its parent's body"
    );
    assert_ne!(
        section(&indented, "c").span_digest,
        section(&flush, "c").span_digest,
        "the child's own span bytes did"
    );
    assert_eq!(
        section(&indented, "c").fingerprint,
        section(&flush, "c").fingerprint,
        "the child's body is `child` either way"
    );
}

/// F1 (second half): the parent's body slice must not end in the child's
/// indentation, whatever that indentation is.
#[test]
fn a_parents_body_slice_excludes_the_following_line_indent() {
    let document = format!(
        "{PRE}## Parent {{#p kind=note}}\n\nbody\n\n   ### Child {{#c kind=note}}\nchild\n"
    );
    let compilation = compile(&document);
    let parent = section(&compilation, "p");
    assert_eq!(
        &document.as_bytes()[parent.span.clone()],
        b"## Parent {#p kind=note}\n\nbody\n\n"
    );
    assert_eq!(
        &document.as_bytes()[parent.span.end..parent.span.end + 3],
        b"   "
    );
}

/// F2: an input ending in `\n` ends with a terminator, not with a blank line.
/// `normalise` must be the identity on a fenced body for every count of terminal
/// newlines; an extra synthetic one would be hashed into two digests.
#[test]
fn normalise_is_identity_on_an_unclosed_fence_for_every_terminal_newline() {
    for tail in [
        "~~~\ncode",
        "~~~\ncode\n",
        "~~~\ncode\n\n",
        "~~~\ncode\n\n\n",
    ] {
        let document = format!("{PRE}## Sec {{#s kind=n}}\n\n{tail}");
        let compilation = compile(&document);
        assert_eq!(
            digest::normalise(tail.as_bytes()),
            tail.as_bytes(),
            "an unclosed fence's bytes are verbatim for {tail:?}"
        );
        assert_eq!(
            rules(&compilation),
            Vec::<&str>::new(),
            "trailing whitespace inside a fence is content: {tail:?}"
        );
        assert!(compilation.metadata.is_some());
    }
}

/// F2 (document level): the same holds for the whole-document digest input.
#[test]
fn the_document_digest_input_does_not_grow_a_terminal_newline() {
    let document = format!("{PRE}## Sec {{#s kind=n}}\n\n~~~\ncode\n\n");
    assert_eq!(
        digest::normalise(document.as_bytes()),
        document.as_bytes(),
        "the normalised document is the submitted document here"
    );
}

/// F3: encoding and carriage-return diagnostics are ordinary violations and take
/// part in the one `(start, rule)` sort, in either byte order.
#[test]
fn mixed_encoding_and_carriage_return_sort_by_position_then_rule() {
    let carriage_return_first = CanonicalCompiler.compile(b"\r\xff").expect("never fails");
    assert_eq!(
        reported(&carriage_return_first),
        [
            ("document_carriage_return", 0..1),
            ("document_not_utf8", 0..2),
        ],
        "both start at zero, so the rule name breaks the tie"
    );

    let encoding_first = CanonicalCompiler.compile(b"\xff\r").expect("never fails");
    assert_eq!(
        reported(&encoding_first),
        [
            ("document_not_utf8", 0..2),
            ("document_carriage_return", 1..2),
        ],
        "the earlier span sorts first whatever its rule"
    );
    assert_eq!(carriage_return_first.metadata, None);
    assert_eq!(encoding_first.sections.len(), 0);
}

/// F4: the parser trims tabs as well as spaces before recognizing an attribute
/// block, so a tab-suffixed block is a real block with a valid id and kind. The
/// only refusal is the trailing whitespace itself.
#[test]
fn a_tab_suffixed_attribute_block_still_yields_its_section() {
    let compilation = compile(&format!("{PRE}## Child {{#c kind=note}}\t\nbody\n"));
    assert_eq!(reported(&compilation), [("trailing_whitespace", 72..73)]);
    assert_eq!(compilation.outline, ["2\tc\tnote\tChild"]);
    assert_eq!(section(&compilation, "c").heading, "Child");
}

/// F4 (second half): a space-suffixed block behaves the same, and the two differ
/// only in the byte the whitespace rule points at.
#[test]
fn a_space_suffixed_attribute_block_still_yields_its_section() {
    let compilation = compile(&format!("{PRE}## Child {{#c kind=note}} \nbody\n"));
    assert_eq!(reported(&compilation), [("trailing_whitespace", 72..73)]);
    assert_eq!(compilation.outline, ["2\tc\tnote\tChild"]);
    assert_eq!(section(&compilation, "c").span_digest.len(), 32);
}

/// F5: the canonical metadata block is the one at byte zero. A metadata event the
/// parser recognizes after a leading blank line is an ordinary block before the
/// H1, so the document has no metadata and that block is reported.
#[test]
fn a_metadata_block_away_from_byte_zero_is_not_the_documents_metadata() {
    let document = b"\n---\ncanonical_path: a/b\nsummary: s\n---\n\n# Title\n";
    let compilation = CanonicalCompiler.compile(document).expect("never fails");
    assert_eq!(compilation.metadata, None);
    assert_eq!(
        reported(&compilation),
        [("metadata_missing", 0..49), ("content_before_h1", 1..39),],
        "the disallowed block gets no canonical exemption"
    );
}

/// F6: the pinned parser closes a fence on spaces only before the line ending, so a
/// tab-suffixed delimiter does not close it and the following heading stays
/// fence content.
#[test]
fn a_tab_suffixed_closing_delimiter_does_not_close_the_fence() {
    let document = format!("{PRE}~~~\ncode\n~~~\t\n## Next {{#n kind=note}}\nnext\n");
    let compilation = compile(&document);
    assert_eq!(compilation.sections.len(), 0, "`Next` is inside the fence");
    assert!(
        compilation.outline.is_empty(),
        "the fence holds the heading line"
    );
    assert_eq!(
        rules(&compilation),
        Vec::<&str>::new(),
        "the tab is content, not trailing whitespace"
    );
    assert_eq!(
        digest::normalise(document.as_bytes()),
        document.as_bytes(),
        "the fence runs to end of input"
    );
}

/// F6 (second half): the pinned parser refuses a backtick opener whose info string
/// holds a backtick, so that line is a paragraph and the next ``` opens a fence
/// that swallows the rest.
#[test]
fn a_backtick_info_string_holding_a_backtick_opens_no_fence() {
    let document = format!("{PRE}```ru`st\ncode\n```\n\n## Next {{#n kind=note}}\nnext\n");
    let compilation = compile(&document);
    assert_eq!(compilation.sections.len(), 0, "`Next` is inside the fence");
    assert_eq!(rules(&compilation), Vec::<&str>::new());
    assert_eq!(
        digest::normalise(document.as_bytes()),
        document.as_bytes(),
        "the paragraph's lines and the fence's lines are all verbatim"
    );
}

/// F8: duplicate detection tracks membership instead of rescanning, and the
/// emitted order is still source order for a document with many distinct ids.
#[test]
fn many_distinct_section_ids_keep_source_order() {
    let body: String = (0..64)
        .map(|index| format!("## Section {index} {{#s{index} kind=note}}\n\nbody {index}\n\n"))
        .collect();
    let compilation = compile(&format!("{PRE}{body}"));
    assert_eq!(rules(&compilation), Vec::<&str>::new());
    assert_eq!(compilation.sections.len(), 64);
    let ids: Vec<&str> = compilation
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect();
    let expected: Vec<String> = (0..64).map(|index| format!("s{index}")).collect();
    assert_eq!(ids, expected);
    // A repeat of the last id is still caught, so membership is per document.
    let repeated = compile(&format!("{PRE}{body}## Again {{#s63 kind=note}}\n\nx\n"));
    assert_eq!(rules(&repeated), ["heading_id_duplicate"]);
}
