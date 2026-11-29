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

/// A whole-document normalisation through the parser-derived fence map.
fn normalise(bytes: &[u8]) -> Vec<u8> {
    let map = digest::fence_map(bytes);
    digest::normalise(bytes, &map, 0..bytes.len())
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
            normalise(tail.as_bytes()),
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
        normalise(document.as_bytes()),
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

/// F5 (second half): a first line that is not exactly `---` cannot be the
/// canonical opener even when the parser still reports a block at byte zero — a
/// form feed after the hyphens is ASCII whitespace to the parser's scanner. The
/// document therefore has no metadata, and the block before the H1 is reported.
#[test]
fn a_form_feed_after_the_opening_hyphens_is_not_a_canonical_opener() {
    let document = "---\x0c\ncanonical_path: a/b\nsummary: s\n---\n\n# Title\n";
    let compilation = CanonicalCompiler
        .compile(document.as_bytes())
        .expect("never fails");
    assert_eq!(compilation.metadata, None);
    assert_eq!(
        reported(&compilation),
        [("content_before_h1", 0..39), ("metadata_missing", 0..49),],
        "the block is not canonical, so it needs no exemption and the opener is absent"
    );
}

/// F5 (third half): a metadata block later in the document must not replace the
/// canonical event at byte zero. Keeping the first event is what makes the valid
/// preamble still compile; replacing it would falsely report `metadata_unterminated`.
#[test]
fn a_second_metadata_block_does_not_displace_the_canonical_one() {
    let document = format!("{PRE}--- \nx: y\n--- \n");
    let compilation = compile(&document);
    assert_eq!(
        compilation
            .metadata
            .as_ref()
            .expect("the byte-zero block is still canonical")
            .canonical_path,
        "a/b"
    );
    assert_eq!(
        rules(&compilation),
        ["trailing_whitespace", "trailing_whitespace"],
        "the later block is ordinary text, and its two suffixed delimiters are refused"
    );
    assert!(
        !rules(&compilation).contains(&"metadata_unterminated"),
        "the canonical event was not displaced"
    );
}

/// R1: a heading inside a container is still an ATX heading. The span must start at
/// the physical line (`>` included, so it holds the quote marker), but the syntax
/// test must read from the parser's `#` offset — testing the line would see `>` and
/// wrongly report `heading_not_atx`.
#[test]
fn a_quoted_atx_heading_is_not_a_setext_heading() {
    let document = format!("{PRE}> ## Child {{#c kind=note}}\n> child\n");
    let compilation = compile(&document);
    assert!(
        !rules(&compilation).contains(&"heading_not_atx"),
        "a container prefix is not a setext underline"
    );
    assert_eq!(compilation.outline, ["2\tc\tnote\tChild"]);
    let child = section(&compilation, "c");
    assert_eq!(
        child.span,
        49..83,
        "the span starts at the physical line, quote marker included"
    );
    assert_eq!(
        &document.as_bytes()[child.span.clone()],
        b"> ## Child {#c kind=note}\n> child\n"
    );
}

/// F6: fence state comes from the parser, so the two-space closer closes — the
/// parser consumes up to the opener's indent from the closing line, then has the
/// remaining columns, rather than charging both indents together. That makes
/// `after` ordinary body text, so its trailing run is refused and the terminal
/// blank run is collapsed.
///
/// This fixture discriminates: under the old `2 + 2 > 3` combined-indent rule the
/// fence runs to end of input, `after  ` is fence content, and both the diagnostic
/// and the normalised bytes differ.
#[test]
fn a_two_space_opener_and_closer_close_the_fence() {
    let document = format!("{PRE}  ~~~\ncode\n  ~~~\nafter  \n\n\n");
    let compilation = compile(&document);
    assert_eq!(
        rules(&compilation),
        ["trailing_whitespace"],
        "`after` is outside the fence"
    );
    assert_eq!(
        reported(&compilation),
        [("trailing_whitespace", 71..73)],
        "the span is `after`'s trailing run"
    );
    assert_eq!(
        normalise(document.as_bytes()),
        // The terminal blank run is dropped, so the normalised bytes end after
        // `after  `'s own line terminator.
        document.as_bytes()[..document.len() - 2].to_vec(),
        "the run after the closed fence is not body content"
    );
}

/// F6: a tab-suffixed delimiter does not close the fence, so everything after it
/// — including a later blank run and a trailing-space line — is fence content and
/// is emitted verbatim.
///
/// This fixture discriminates: under a scanner that closes on `~~~\t`, `Next`
/// becomes a section, `after  ` is refused, and the terminal run collapses.
#[test]
fn a_tab_suffixed_closing_delimiter_does_not_close_the_fence() {
    let document =
        format!("{PRE}~~~\ncode\n~~~\t\n## Next {{#n kind=note}}\nnext\n\n\nafter  \n\n\n");
    let compilation = compile(&document);
    assert!(
        compilation.sections.is_empty(),
        "`Next` is inside the fence"
    );
    assert!(
        compilation.outline.is_empty(),
        "the fence holds the heading line"
    );
    assert_eq!(
        rules(&compilation),
        Vec::<&str>::new(),
        "the tab and `after  ` are content, not trailing whitespace"
    );
    assert_eq!(
        normalise(document.as_bytes()),
        document.as_bytes(),
        "the fence runs to end of input, bytes verbatim"
    );
}

/// F6: the parser strips container markers before recognizing a fence, so a quoted
/// fenced block is a fence — its contents' trailing spaces are content, not a
/// refusal, and its blank lines survive normalisation.
///
/// This fixture discriminates: a line scanner that does not strip `> ` sees no
/// fence, refuses `code  `, and collapses the interior blank line.
#[test]
fn a_quoted_fenced_block_is_fence_content() {
    let document = format!("{PRE}> ~~~\n> code  \n> ~~~\n\n\n");
    let compilation = compile(&document);
    assert_eq!(
        rules(&compilation),
        Vec::<&str>::new(),
        "the quoted fence's trailing spaces are content"
    );
    assert_eq!(
        normalise(document.as_bytes()),
        document.as_bytes()[..document.len() - 2].to_vec(),
        "only the unfenced terminal run is dropped"
    );
}

/// F6: the parser refuses a backtick opener whose info string holds a backtick, so
/// that line is a paragraph and the later ``` opens a fence that swallows the rest.
///
/// This fixture discriminates: treating the backticked line as an opener would end
/// the fence at the later ``` and expose `after  ` as a refusal.
#[test]
fn a_backtick_info_string_holding_a_backtick_opens_no_fence() {
    let document =
        format!("{PRE}```ru`st\ncode\n```\n\n## Next {{#n kind=note}}\nnext\n\n\nafter  \n");
    let compilation = compile(&document);
    assert!(
        compilation.sections.is_empty(),
        "`Next` is inside the fence"
    );
    assert_eq!(
        rules(&compilation),
        Vec::<&str>::new(),
        "the paragraph's lines and the fence's lines are all verbatim"
    );
    assert_eq!(
        normalise(document.as_bytes()),
        document.as_bytes(),
        "the unclosed fence runs to end of input"
    );
}

/// F6: an indented fence's opener line is fence content, info-string trailing
/// spaces included. The parser's block start is the marker offset, past the indent,
/// so a line-start containment test would miss the opener and refuse those spaces.
#[test]
fn an_indented_openers_info_string_trailing_whitespace_is_fence_content() {
    // The opener's line-end spaces are the refusal case: with the marker-offset
    // projection they look like an unfenced line's trailing run.
    let document = format!("{PRE}  ~~~txt  \n  ~~~\n");
    let compilation = compile(&document);
    assert_eq!(
        rules(&compilation),
        Vec::<&str>::new(),
        "the opener line's trailing spaces are inside the fence"
    );
    assert_eq!(
        normalise(document.as_bytes()),
        document.as_bytes(),
        "the whole fence, opener included, is verbatim"
    );
}

/// F6: the fence map comes from the whole-document parse, so a section body is
/// normalised inside the container that decides where its fence ends. Here the list
/// ends at `outside`, so the trailing blank run is outside any fence and both
/// documents share one document digest.
///
/// Re-parsing the section slice in isolation would see no list marker, treat the
/// two-space opener as a top-level unclosed fence, keep the blank run, and let the
/// fingerprint drift on a blank-line-only change.
#[test]
fn a_list_context_fence_end_is_the_documents_not_the_slices() {
    let short = format!("{PRE}- ## Child {{#c kind=note}}\n  ~~~\n  code\noutside\n");
    let longer = format!("{PRE}- ## Child {{#c kind=note}}\n  ~~~\n  code\noutside\n\n\n");
    let before = compile(&short);
    let after = compile(&longer);

    assert_eq!(
        rules(&before),
        Vec::<&str>::new(),
        "nothing in the list or the fence is refused"
    );
    assert_eq!(
        before.digest, after.digest,
        "the trailing blank run sits outside the fence in both documents"
    );
    assert_eq!(
        section(&before, "c").fingerprint,
        section(&after, "c").fingerprint,
        "a blank-line-only change never drifts a section, whatever its container"
    );
    assert_ne!(
        section(&before, "c").span,
        section(&after, "c").span,
        "the spans still differ, so the assertion above is not vacuous"
    );
}

/// F6 (reverse direction): five spaces continue a list, so genuinely empty lines
/// stay inside its fenced body. Standalone the same bytes would be indented code,
/// and a slice-local normaliser would collapse those blank lines.
#[test]
fn an_ordered_list_continuation_keeps_its_fenced_blank_lines() {
    let document =
        format!("{PRE}123. ## Child {{#c kind=note}}\n     ~~~\n     code\n\n\n     ~~~\n");
    let compilation = compile(&document);
    assert_eq!(rules(&compilation), Vec::<&str>::new());
    assert_eq!(
        normalise(document.as_bytes()),
        document.as_bytes(),
        "the list's five-space fence holds its blank lines verbatim"
    );
    assert_eq!(
        &document.as_bytes()[section(&compilation, "c").span.clone()],
        b"123. ## Child {#c kind=note}\n     ~~~\n     code\n\n\n     ~~~\n",
        "the span starts at the physical line, list marker included, and runs to EOF"
    );
    // The fingerprint must come from the document's fence map, which knows the
    // five-space fence belongs to the list and holds its blank lines. A
    // fingerprint-only reparse of the slice would see indented code instead,
    // collapse the two blank lines to one, and land on a different digest.
    assert_eq!(
        section(&compilation, "c").fingerprint,
        digest::digest(b"     ~~~\n     code\n\n\n     ~~~\n"),
        "the body's blank lines are fence content under the document's context"
    );
    assert_ne!(
        section(&compilation, "c").fingerprint,
        digest::digest(b"     ~~~\n     code\n\n     ~~~\n"),
        "so the assertion above is not the run-collapsed value, which keeps one blank line"
    );
}

/// R2: a bodyless final section has an empty body, so its fingerprint must be the
/// digest of zero bytes. The body range is `N..N`, and a line lookup at the document
/// length resolves to the last physical line — the heading itself — unless empty
/// ranges yield no lines.
#[test]
fn a_bodyless_final_section_fingerprints_the_empty_body() {
    let document = format!("{PRE}## Last {{#last kind=note}}\n");
    let compilation = compile(&document);
    assert_eq!(rules(&compilation), Vec::<&str>::new());
    let last = section(&compilation, "last");
    assert_eq!(
        last.fingerprint,
        digest::digest(b""),
        "an empty body hashes zero bytes, not the heading"
    );
    assert_eq!(
        &document.as_bytes()[compilation.sections[0].span.end..],
        b""
    );
}

/// R2: the same empty body fingerprints identically without a final LF, and a
/// rename that changes only the heading line cannot reach the fingerprint.
#[test]
fn a_bodyless_final_sections_fingerprint_ignores_its_heading() {
    let with_lf = format!("{PRE}## Last {{#last kind=note}}\n");
    let without_lf = format!("{PRE}## Last {{#last kind=note}}");
    let renamed = format!("{PRE}## Renamed {{#last kind=note}}\n");

    let empty = digest::digest(b"");
    for document in [&with_lf, &without_lf, &renamed] {
        let compilation = compile(document);
        assert_eq!(
            section(&compilation, "last").fingerprint,
            empty,
            "a heading edit never drifts an empty body: {document:?}"
        );
    }
    // The heading still moves the span digest, so the fingerprint equality above is
    // not an artefact of nothing changing.
    assert_ne!(
        section(&compile(&with_lf), "last").span_digest,
        section(&compile(&renamed), "last").span_digest,
    );
}

/// R2: one added blank line after a bodyless section is a blank-line-only change, so
/// it must leave the fingerprint at the empty-body value rather than moving it away
/// from the heading and back.
#[test]
fn a_bodyless_final_sections_fingerprint_survives_an_added_blank_line() {
    let document = format!("{PRE}## Last {{#last kind=note}}\n");
    let padded = format!("{PRE}## Last {{#last kind=note}}\n\n");
    let empty = digest::digest(b"");
    assert_eq!(
        section(&compile(&document), "last").fingerprint,
        section(&compile(&padded), "last").fingerprint,
        "one blank line is not drift"
    );
    assert_eq!(section(&compile(&padded), "last").fingerprint, empty);
}

/// F6: duplicate detection tracks membership, and the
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
