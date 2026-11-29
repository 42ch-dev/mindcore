//! One regression per finding of the task-3 review (F1–F8). Each asserts the
//! behaviour the review named, on the exact bytes it named, so a later change
//! that reintroduces the defect fails here rather than only in review.

use std::ops::Range;

use mindcore_knowledge::CanonicalCompiler;
use mindcore_spi::knowledge::{Compilation, Compiler};

const PRE: &str = "---\ncanonical_path: a/b\nsummary: s\n---\n\n# Title\n\n";

/// The same metadata block and lead blank line, with no H1 yet, for tests that
/// place their own pre-H1 content.
const META: &str = "---\ncanonical_path: a/b\nsummary: s\n---\n\n";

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

/// BLAKE3-128 of zero bytes: what an empty body must hash to.
const EMPTY_DIGEST: &str = "af1349b9f5f9a1a6a0404dea36dcc949";

/// A section's fingerprint, read off a compilation of `document`.
fn fingerprint(document: &str, id: &str) -> String {
    section(&compile(document), id).fingerprint.clone()
}

/// F2: an input ending in `\n` ends with a terminator, not with a blank line.
/// `normalise` must be the identity on a fenced body for every count of terminal
/// newlines; an extra synthetic one would be hashed into two digests.
#[test]
fn an_unclosed_fences_fingerprint_distinguishes_every_terminal_newline_count() {
    // Inside a fence a terminal newline is content, so each count must produce its
    // own fingerprint. A normaliser that appended a synthetic one would collapse two
    // of these into one value.
    let bodies = [
        "~~~\ncode",
        "~~~\ncode\n",
        "~~~\ncode\n\n",
        "~~~\ncode\n\n\n",
    ];
    let mut seen = Vec::new();
    for tail in bodies {
        let document = format!("{PRE}## Sec {{#s kind=n}}\n\n{tail}");
        let compilation = compile(&document);
        assert_eq!(
            rules(&compilation),
            Vec::<&str>::new(),
            "trailing whitespace inside a fence is content: {tail:?}"
        );
        assert!(compilation.metadata.is_some());
        seen.push(section(&compilation, "s").fingerprint.clone());
    }
    let unique: std::collections::BTreeSet<&String> = seen.iter().collect();
    assert_eq!(
        unique.len(),
        bodies.len(),
        "each count is its own fingerprint: {seen:?}"
    );
}

/// F2 (document level): the same holds for the whole-document digest input.
#[test]
fn the_document_digest_distinguishes_terminal_newlines_inside_a_fence() {
    let short = format!("{PRE}## Sec {{#s kind=n}}\n\n~~~\ncode\n");
    let long = format!("{PRE}## Sec {{#s kind=n}}\n\n~~~\ncode\n\n");
    let (a, b) = (compile(&short), compile(&long));
    assert_eq!(rules(&a), Vec::<&str>::new());
    assert_eq!(rules(&b), Vec::<&str>::new());
    assert_ne!(
        a.digest, b.digest,
        "a fence's extra terminal newline is content, so the digest moves"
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
    // The closed fence leaves `after  `'s terminal blank run outside it, and a run
    // reaching the end is dropped, so removing that run cannot change the digest.
    let trimmed = &document.as_bytes()[..document.len() - 2];
    assert_eq!(
        compilation.digest,
        compile(std::str::from_utf8(trimmed).expect("ASCII")).digest,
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
    // The fence runs to end of input, so a terminal blank line inside it is content:
    // adding one must move the digest, which a collapsing normaliser would not do.
    let longer = format!("{document}\n");
    assert_ne!(
        compilation.digest,
        compile(&longer).digest,
        "a terminating line inside the open fence is content, not collapsible"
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
    let trimmed = &document.as_bytes()[..document.len() - 2];
    assert_eq!(
        compilation.digest,
        compile(std::str::from_utf8(trimmed).expect("ASCII")).digest,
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
    let longer = format!("{document}\n");
    assert_ne!(
        compilation.digest,
        compile(&longer).digest,
        "the unclosed fence runs to end of input, so an added line is content"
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
    // The whole fence is content, opener included. The info string's trailing
    // spaces therefore survive normalisation, so the digest differs from the same
    // document with those spaces removed — the discriminator the line-start
    // containment projection fails, since it treats the opener as unfenced and
    // collapses the info string's trailing run away.
    let tightened = format!("{PRE}  ~~~txt\n  ~~~\n");
    assert_eq!(
        rules(&compile(&tightened)),
        Vec::<&str>::new(),
        "the tightened form is valid too"
    );
    assert_ne!(
        compilation.digest,
        compile(&tightened).digest,
        "the opener's info-string trailing spaces are fence content"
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
        "49d6c037c9d73b76dd04c373bea3e144",
        "the body's blank lines are fence content under the document's context"
    );
    // The same heading with the list marker removed keeps the body bytes identical
    // but turns the five-space lines into indented code, so the fence context is
    // lost and the run collapses. That is the amended invariant's counterexample:
    // fingerprint stability is conditioned on unchanged fence classification.
    let top_level = format!("{PRE}## Child {{#c kind=note}}\n     ~~~\n     code\n\n\n     ~~~\n");
    assert_ne!(
        section(&compilation, "c").fingerprint,
        fingerprint(&top_level, "c"),
        "identical body bytes under a different fence context are a different body"
    );
    assert_eq!(
        fingerprint(&top_level, "c"),
        "14386293511bf65f84d3a3d93f092e51",
        "which is the run-collapsed value"
    );
}

/// D22 / QC2-001: the invisible-definition scan is fence-aware. A `[label]: dest`
/// line inside a fence is content, so it is not a definition and earns no extra
/// diagnostic. Without the fence map this line would be reported twice: once as
/// fence content and once as a definition.
#[test]
fn a_definition_shaped_line_inside_a_pre_h1_fence_is_content() {
    let document = format!("{META}```\n[ref]: http://example.com\n```\n\n# Title\n");
    let compilation = compile(&document);
    // The fence is itself a block before the H1, so it is reported once as that
    // block. What must not happen is a *second* report for the `[ref]: …` line
    // inside it: a fenced lookalike is fence content, never a definition.
    let reported: Vec<(&str, Range<usize>)> = reported(&compilation);
    assert_eq!(reported.len(), 1, "{reported:?}");
    assert_eq!(reported[0].0, "content_before_h1");
    let fence_at = document.find("```").expect("fence present");
    assert_eq!(
        reported[0].1,
        // The parser's block range ends at the closing fence's last byte, before
        // its terminator.
        fence_at..fence_at + "```\n[ref]: http://example.com\n```".len(),
        "one report, and it is the fence block rather than the definition line"
    );
    assert!(compilation.metadata.is_some());
}

/// D22 / QC2-001: the scan requires a destination per the pinned parser's own rule,
/// so `[label]:` with nothing after it is a paragraph, not a definition, and the
/// document is refused for that paragraph rather than for an invisible definition.
#[test]
fn a_definition_without_a_destination_is_not_a_definition() {
    let document = format!("{META}[ref]:\n\n# Title\n");
    let compilation = compile(&document);
    let reported: Vec<(&str, Range<usize>)> = reported(&compilation);
    assert_eq!(
        reported,
        [("content_before_h1", 40..47)],
        "the paragraph is the content before the H1, not the line as a definition"
    );
}

/// D22 / QC2-001: a real definition before the H1 is reported at exactly its own
/// byte range, `[` through the destination.
#[test]
fn a_real_definition_before_the_h1_reports_its_exact_range() {
    let document = format!("{META}[ref]: http://example.com\n\n# Title\n");
    let compilation = compile(&document);
    let expected = "[ref]: http://example.com";
    assert_eq!(
        reported(&compilation),
        [("content_before_h1", 40..40 + expected.len())],
        "the range starts at `[` and ends after the destination"
    );
    assert_eq!(
        &document.as_bytes()[40..40 + expected.len()],
        expected.as_bytes()
    );
}

/// Interior 0↔1: inserting the FIRST interior blank line between two adjacent
/// section headings is significant. The normaliser collapses an interior run of 1..n
/// to exactly one line, so a run that did not exist becoming a run of one changes the
/// document digest. This is the companion to the existing 1↔n vector.
#[test]
fn the_first_interior_blank_line_between_headings_changes_the_document_digest() {
    let adjacent = format!("{PRE}## One {{#one kind=n}}\nbody\n## Two {{#two kind=n}}\nbody\n");
    let separated = format!("{PRE}## One {{#one kind=n}}\nbody\n\n## Two {{#two kind=n}}\nbody\n");
    let (before, after) = (compile(&adjacent), compile(&separated));
    assert_eq!(rules(&before), Vec::<&str>::new());
    assert_eq!(rules(&after), Vec::<&str>::new());
    assert_ne!(
        before.digest, after.digest,
        "a 0-to-1 interior run is not equivalent to a length change"
    );
    // The following 1-to-2 change is invisible, which is the contrast that makes the
    // 0-to-1 assertion above meaningful.
    let longer = format!("{PRE}## One {{#one kind=n}}\nbody\n\n\n## Two {{#two kind=n}}\nbody\n");
    assert_eq!(
        after.digest,
        compile(&longer).digest,
        "lengthening an existing interior run is not drift"
    );
}

/// Interior 0↔1 inside a section body: the first blank line in a body changes that
/// section's fingerprint, while a second one does not.
#[test]
fn the_first_blank_line_inside_a_section_body_changes_the_fingerprint() {
    let tight = format!("{PRE}## Sec {{#s kind=n}}\nline one\nline two\n");
    let one = format!("{PRE}## Sec {{#s kind=n}}\nline one\n\nline two\n");
    let two = format!("{PRE}## Sec {{#s kind=n}}\nline one\n\n\nline two\n");
    let tight_fp = fingerprint(&tight, "s");
    let one_fp = fingerprint(&one, "s");
    assert_ne!(
        tight_fp, one_fp,
        "a 0-to-1 interior run in the body changes the fingerprint"
    );
    assert_eq!(
        one_fp,
        fingerprint(&two, "s"),
        "lengthening that run to two does not"
    );
}

/// QC3-02 (setext): the pinned parser DOES admit two attributed setext headings on one
/// physical LF line, separated by a bare `\r` — measured, not assumed:
/// `A {#a kind=n}\n===\rB {#b kind=n}\n===\r` yields headings at `0..18` and `18..36`,
/// both on line 6. So the token scan must be bounded to each heading's own extent, which
/// it is; a whole-line scan would re-tokenise the shared line twice and, worse, attribute
/// one heading's id to the other.
///
/// Both are refused as setext (`heading_not_atx`) so neither becomes a section, and the
/// assertion is that each diagnostic points at its own heading rather than at the shared
/// line.
#[test]
fn two_setext_headings_share_one_physical_line_and_stay_separate() {
    let document = format!("{PRE}A {{#a kind=n}}\n===\rB {{#b kind=n}}\n===\r");
    let compilation = compile(&document);
    assert!(
        compilation.sections.is_empty(),
        "setext headings are not sections"
    );
    let not_atx: Vec<Range<usize>> = compilation
        .violations
        .iter()
        .filter(|violation| violation.rule == "heading_not_atx")
        .map(|violation| violation.span.clone())
        .collect();
    // Each heading anchors on its own physical line: `A {#a kind=n}` at 49..62 and
    // `B {#b kind=n}` at 67..80, split by the bare `\r`. A whole-LF-line scan would make
    // both spans the shared 49..80 range.
    assert_eq!(
        not_atx,
        [49..62, 67..80],
        "one per heading, each its own line"
    );
}

/// QC3-02 (setext, one physical line): a genuine setext pair — bare heading text with a
/// `---` underline, no `## ` marker — with **every** line break inside the pair a bare `\r`,
/// so both headings really do share one LF-delimited physical line. An LF anywhere between
/// them would split the line and make the claim false.
///
/// Verified against the pinned parser first: the LF offsets of the full document are
/// `[3, 23, 34, 38, 39, 47, 48]` — nothing after the H1's own terminator — and the parser
/// reports headings at `49..70` and `70..93` over the same bytes.
#[test]
fn a_cr_only_setext_pair_shares_one_lf_line() {
    let document = format!("{PRE}A {{#Bad kind=na}}\r---\rB {{#beta kind=Bad}}\r---\r");
    let lf: Vec<usize> = document
        .bytes()
        .enumerate()
        .filter(|(_, byte)| *byte == b'\n')
        .map(|(offset, _)| offset)
        .collect();
    assert_eq!(
        lf,
        [3, 23, 34, 38, 39, 47, 48],
        "no LF after the H1's own terminator, so both headings sit on one physical line"
    );
    // From the first heading's own start to the second's there is no LF at all: the pair
    // is one physical line.
    let first = document.find("A {#Bad").expect("first heading");
    let second = document.find("\rB ").expect("second heading");
    assert!(
        !document.as_bytes()[first..second].contains(&b'\n'),
        "the two headings are not separated by any LF"
    );

    let compilation = compile(&document);
    let reported: Vec<(&str, Range<usize>)> = reported(&compilation);
    assert_eq!(
        reported,
        [
            ("heading_not_atx", 49..65),
            ("heading_id_invalid", 53..56),
            ("document_carriage_return", 65..66),
            ("document_carriage_return", 69..70),
            ("heading_not_atx", 70..88),
            ("heading_kind_invalid", 84..87),
            ("document_carriage_return", 88..89),
            ("document_carriage_return", 92..93),
        ],
        "two not-atx diagnostics and two token spans, all on one physical line"
    );
    assert_eq!(&document.as_bytes()[53..56], b"Bad");
    assert_eq!(&document.as_bytes()[84..87], b"Bad");
}

/// PR #76 round 2, finding 1: the attribute block is the trailing `{…}` the parser
/// recognises, not "everything from the last `{`". The parser scans back from the final `}`
/// over anything that is not `{`, `}`, `<`, `>`, `\` or a line break, and needs a `{` there.
///
/// Measured against the pinned parser first: `## A {b} c` has **no** attribute block (text
/// `A {b} c`), `## {kind=note}` is **all** block (empty text), and `## A {x} and {#id kind=k}`
/// keeps `A {x} and` as text.
#[test]
fn the_attribute_block_is_the_trailing_brace_run_only() {
    // Braces in the middle are text, so the heading needs no id or kind from them; the
    // trailing block is what supplies them.
    let middle = format!("{PRE}## A {{x}} and {{#id kind=k}}\n");
    let compilation = compile(&middle);
    assert_eq!(compilation.outline, ["2\tid\tk\tA {x} and"]);

    // A heading that is nothing but a block has empty text, which the grammar refuses for
    // having fewer than one byte — not because the braces failed to parse.
    let block_only = format!("{PRE}## {{kind=note}}\n");
    let compilation = compile(&block_only);
    assert_eq!(
        compilation.outline,
        Vec::<String>::new(),
        "an id-less, text-less heading yields no section"
    );
    assert!(
        compilation
            .violations
            .iter()
            .any(|violation| violation.rule == "heading_text_invalid"),
        "empty text is refused as empty text"
    );

    // The scan-back stops at an inner `}`, `<`, `>` or `\\`. With a valid trailing block present,
    // text holding one of those before it is still text: measured against the pinned parser,
    // `## A {x} y {#id kind=k}` has text `A {x} y`, `{x<y` gives `A {x`+`<`+`y`, and `{x\\y`
    // gives `A {x\\y`. `rfind('{')` would strip from the inner `{` and yield `A `.
    for markup in ["A {x} y", "A {x<y", "A {x\\y"] {
        let document = format!("{PRE}## {markup} {{#id kind=k}}\n");
        let compilation = compile(&document);
        assert_eq!(
            compilation.outline,
            [format!("2\tid\tk\t{markup}")],
            "the inner brace run stays text for {markup:?}"
        );
    }

    // A run that does not reach a `{` is not a block, so the whole line is text.
    let no_block = format!("{PRE}## A {{b}} c\n");
    let compilation = compile(&no_block);
    assert_eq!(
        compilation
            .violations
            .iter()
            .map(|violation| violation.rule)
            .collect::<Vec<_>>(),
        ["heading_id_missing", "heading_kind_missing"],
        "no block was recognised, so id and kind are missing"
    );
}

/// PR #76 round 2, finding 2 / inspector round 3, finding 4: a link title stops at a blank
/// continuation line. The discriminating shape is an open title, a **blank** line, then a line
/// holding the closing quote: if the title scanned through the blank line it would close on
/// that quote and swallow both lines into one definition diagnostic.
///
/// Measured against the pinned parser first: it emits two paragraphs, `40..59` and `60..73`,
/// so the first line is not a definition at all.
#[test]
fn a_link_title_does_not_run_through_a_blank_line() {
    let document = format!("{META}[a]: http://x \"cap\n\nmore \"quote\"\n\n# Title\n");
    let compilation = compile(&document);
    let reported: Vec<(&str, Range<usize>)> = reported(&compilation);
    assert_eq!(
        reported,
        [("content_before_h1", 40..59), ("content_before_h1", 60..73),],
        "two paragraphs, so the open title did not close on the later quote"
    );
    // Non-vacuity: the region really does hold pre-H1 content this test can inspect.
    assert!(!reported.is_empty());
}

/// The same rule for an **interrupting** continuation line: `## H "x"` after the open title is
/// an ATX heading, so the title cannot continue into it. Measured against the pinned parser
/// first: it emits `PARA 40..59` (`[a]: http://x "cap`), then the H2 at `59..68`, then
/// `PARA 68..73`.
///
/// This is the discriminating shape: if the title scanned past the heading, it would close on
/// the quote inside `## H "x"` and the first paragraph would become a definition with a longer
/// span. The pre-fix code did exactly that, and reported no `content_before_h1` for the
/// paragraph at all.
#[test]
fn a_link_title_does_not_run_through_an_interrupting_heading_line() {
    let document = format!("{META}[a]: http://x \"cap\n## H \"x\"\nmore\n\n# T\n");
    let compilation = compile(&document);
    let reported: Vec<(&str, Range<usize>)> = reported(&compilation);
    assert!(
        !reported.is_empty(),
        "the open-quote paragraph must be reported, or this test proves nothing"
    );
    assert_eq!(
        reported,
        [
            ("content_before_h1", 40..59),
            ("content_before_h1", 59..68),
            ("heading_id_missing", 59..67),
            ("heading_kind_missing", 59..67),
            ("content_before_h1", 68..73),
        ],
        "the open-quote paragraph ends at the heading line; the title did not run into it"
    );
    assert_eq!(&document.as_bytes()[40..59], b"[a]: http://x \"cap\n");
}

/// QC3-02: many headings on one physical line/// QC3-02: many headings on one physical line/// QC3-02: many headings on one physical line
/// QC3-02: many headings on one physical line/// PR #76 finding 1: a definition directly after the metadata closing delimiter, with no blank line between, is still invisible content before the H1. The closer ends a block, so the
/// next line is a block start.
///
/// Measured against the pinned parser first: the document emits no paragraph, so the bytes are
/// consumed invisibly and must be reported.
#[test]
fn a_definition_immediately_after_the_metadata_closer_is_reported() {
    let document = "---\ncanonical_path: a/b\nsummary: s\n---\n[a]: http://x\n\n# Title\n";
    let compilation = CanonicalCompiler
        .compile(document.as_bytes())
        .expect("never fails");
    let reported: Vec<(&str, Range<usize>)> = reported(&compilation);
    assert!(
        reported.contains(&("content_before_h1", 39..52)),
        "the definition is reported at its own bytes, not hidden by the closer: {reported:?}"
    );
    assert_eq!(&document.as_bytes()[39..52], b"[a]: http://x");
    // The metadata card still parses; the closer was not consumed as content.
    assert!(compilation.metadata.is_some());
}

/// PR #76 finding 2: the heading text is the source slice, so inline markup is preserved.
/// The parser's text events omit the delimiters (`**Setup**` arrives as `Setup` plus
/// ` notes`), so concatenating them drops the opening `**` and keeps the closing one.
#[test]
fn heading_text_keeps_inline_markup_verbatim() {
    for (markup, expected) in [
        ("**Setup** notes", "**Setup** notes"),
        ("*Setup* notes", "*Setup* notes"),
        ("[Setup](http://x) notes", "[Setup](http://x) notes"),
        ("Setup notes", "Setup notes"),
    ] {
        let document = format!("{PRE}## {markup} {{#setup kind=note}}\n");
        let compilation = compile(&document);
        assert_eq!(
            compilation.outline,
            [format!("2\tsetup\tnote\t{expected}")],
            "the outline carries the verbatim heading text for {markup:?}"
        );
        assert_eq!(
            section(&compilation, "setup").heading,
            expected,
            "Section.heading matches for {markup:?}"
        );
    }
}

/// QC3-02: many headings on one physical line must not cost a rescan of that line
/// per heading. A bare `\r` ends an ATX heading for the pinned parser, so `n` copies
/// of `##\r` with no LF between them are `n` headings whose physical line start is the
/// same offset. A per-heading backward scan would walk that prefix `n` times.
///
/// This pins the observable contract, not a timing: every heading still classifies,
/// diagnostics still sort, and the same input compiles byte-identically twice. The
/// bound itself is structural — one line index built once, binary-searched per
/// offset — and cannot be asserted from the outside without a benchmark.
#[test]
fn many_headings_on_one_physical_line_stay_correct() {
    let document = format!("{PRE}# T\n\n{}", "##\r".repeat(64));
    let first = compile(&document);
    let second = compile(&document);
    assert_eq!(first, second, "the same bytes compile identically");

    // Each `##\r` is an empty H2 with no id and no kind, and each `\r` is its own
    // carriage-return diagnostic, so the two counts agree.
    let carriage_returns = first
        .violations
        .iter()
        .filter(|violation| violation.rule == "document_carriage_return")
        .count();
    assert_eq!(carriage_returns, 64);
    let missing_ids = first
        .violations
        .iter()
        .filter(|violation| violation.rule == "heading_id_missing")
        .count();
    assert_eq!(missing_ids, 64, "each copy is its own heading");
    // The diagnostics are ordered by position, and a heading's line start is
    // monotone, so a rescan that lost its cursor could not produce this.
    assert!(
        first
            .violations
            .windows(2)
            .all(|pair| (pair[0].span.start, pair[0].rule) <= (pair[1].span.start, pair[1].rule)),
        "diagnostics stay sorted by (start, rule)"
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
        last.fingerprint, EMPTY_DIGEST,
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

    let empty = EMPTY_DIGEST;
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
    let empty = EMPTY_DIGEST;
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
