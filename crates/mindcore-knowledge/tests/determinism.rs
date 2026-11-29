//! Determinism and drift behaviour: the same bytes compile byte-identically, and
//! the fingerprint moves for exactly the mutations the grammar says it must.

use std::fs;
use std::path::Path;

use mindcore_knowledge::{CanonicalCompiler, VERSION};
use mindcore_spi::knowledge::{Compilation, Compiler};

fn fixture() -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/positive-valid.md");
    fs::read_to_string(path).expect("the positive fixture reads as UTF-8")
}

fn compile(bytes: &[u8]) -> Compilation {
    CanonicalCompiler
        .compile(bytes)
        .expect("compilation never fails")
}

/// Replace the one occurrence of `from`, so a mutation typo cannot silently do
/// nothing and leave the assertion vacuous.
fn mutate(document: &str, from: &str, to: &str) -> String {
    assert_eq!(
        document.matches(from).count(),
        1,
        "mutation target is unique"
    );
    document.replacen(from, to, 1)
}

fn fingerprint_of(compilation: &Compilation, id: &str) -> String {
    compilation
        .sections
        .iter()
        .find(|section| section.id == id)
        .unwrap_or_else(|| panic!("section `{id}` compiled"))
        .fingerprint
        .clone()
}

/// A byte-identical rendering of everything a consumer can observe.
fn rendered(compilation: &Compilation) -> String {
    let mut out = format!(
        "version={}\ndigest={}\nmetadata={:?}\noutline={:?}\n",
        CanonicalCompiler.version(),
        compilation.digest,
        compilation.metadata,
        compilation.outline
    );
    for section in &compilation.sections {
        out.push_str(&format!(
            "section {}|{}|{}|{}|{:?}|{}|{}\n",
            section.level,
            section.id,
            section.kind,
            section.heading,
            section.span,
            section.span_digest,
            section.fingerprint
        ));
    }
    for violation in &compilation.violations {
        out.push_str(&format!(
            "violation {} {:?} {}\n",
            violation.rule, violation.span, violation.message
        ));
    }
    out
}

#[test]
fn compilation_is_pinned_to_the_grammar_version() {
    assert_eq!(VERSION, "canonical-knowledge/1");
    assert_eq!(CanonicalCompiler.version(), VERSION);
}

#[test]
fn compiling_twice_is_byte_identical() {
    let document = fixture();
    let first = compile(document.as_bytes());
    let second = compile(document.as_bytes());
    assert_eq!(first, second);
    assert_eq!(rendered(&first), rendered(&second));
}

#[test]
fn blank_line_only_change_keeps_the_fingerprint_and_document_digest() {
    let document = fixture();
    let mutated = mutate(
        &document,
        "Seams are traits over DTOs, never concrete drivers.\n\n",
        "Seams are traits over DTOs, never concrete drivers.\n\n\n",
    );
    let before = compile(document.as_bytes());
    let after = compile(mutated.as_bytes());

    assert_ne!(document.len(), mutated.len(), "the mutation adds a byte");
    assert_eq!(
        before.digest, after.digest,
        "a blank line outside a fence is not drift"
    );
    assert_eq!(
        fingerprint_of(&before, "why-seams"),
        fingerprint_of(&after, "why-seams"),
        "a blank-line-only change never drifts a section"
    );
    // Everything but the position shift is unchanged.
    assert_eq!(before.sections.len(), after.sections.len());
    assert_eq!(before.outline, after.outline);
}

#[test]
fn indentation_change_that_alters_block_structure_moves_the_fingerprint() {
    let document = fixture();
    let mutated = mutate(
        &document,
        "Seams are traits over DTOs, never concrete drivers.",
        "    Seams are traits over DTOs, never concrete drivers.",
    );
    let before = compile(document.as_bytes());
    let after = compile(mutated.as_bytes());

    assert_eq!(before.violations, Vec::new());
    assert_eq!(after.violations, Vec::new());
    assert_ne!(
        fingerprint_of(&before, "why-seams"),
        fingerprint_of(&after, "why-seams"),
        "four spaces turn a paragraph into a code block, so the body changed"
    );
}

#[test]
fn any_change_inside_a_fence_moves_the_fingerprint() {
    let document = fixture();
    let mutated = mutate(
        &document,
        "let x = compile(bytes);",
        "let y = compile(bytes);",
    );
    let before = compile(document.as_bytes());
    let after = compile(mutated.as_bytes());

    assert_ne!(
        fingerprint_of(&before, "why-seams"),
        fingerprint_of(&after, "why-seams"),
        "a fence is section content, so its bytes are fingerprinted"
    );
}

#[test]
fn heading_edit_moves_the_span_digest_but_not_the_fingerprint() {
    let document = fixture();
    let mutated = mutate(
        &document,
        "## Decision {#why-seams kind=decision}",
        "## Chosen {#why-seams kind=decision}",
    );
    let before = compile(document.as_bytes());
    let after = compile(mutated.as_bytes());

    let (old, new) = (
        before.sections.first().expect("section compiled"),
        after.sections.first().expect("section compiled"),
    );
    assert_ne!(old.span_digest, new.span_digest, "the span bytes changed");
    assert_eq!(old.fingerprint, new.fingerprint, "the body did not");
    assert_eq!(
        after.outline.first().map(String::as_str),
        Some("2\twhy-seams\tdecision\tChosen")
    );
}

#[test]
fn a_child_section_edit_does_not_drift_its_parent() {
    let document = fixture();
    // `cost-detail` is a child of `cost`, and the child's bytes are outside the
    // parent's span.
    let mutated = mutate(
        &document,
        "The cost is paid once per compilation.",
        "The cost is paid once, at compile time.",
    );
    let before = compile(document.as_bytes());
    let after = compile(mutated.as_bytes());

    assert_eq!(
        fingerprint_of(&before, "cost"),
        fingerprint_of(&after, "cost"),
        "a parent's fingerprint covers its direct body only"
    );
    assert_ne!(
        fingerprint_of(&before, "cost-detail"),
        fingerprint_of(&after, "cost-detail"),
    );
}
