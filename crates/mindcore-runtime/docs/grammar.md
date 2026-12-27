# Spec: Canonical knowledge grammar (compiler contract)

## Scope

The exact Markdown dialect a Knowledge document must be written in, the metadata block
grammar, the section and heading rules, the two section digests (`span_digest`,
`fingerprint`) plus the document digest, the drift normaliser, the
outline row format, and the closed list of rules a compilation refusal names. It also
states the revised `Compiler` DTO shapes the compiler produces.

Out of scope: lineage and history rules (they need inputs one document cannot supply —
see the sibling spec `lineage-validator.md`), storage and refs (`git-store-layout.md`), and the read
projection. Both sibling specs live in the repository's iteration control checkout
(`.mstar/iterations/018-knowledge-write-store/specs/architecture/`), not in this crate's
`docs/` tree, until S3/S4 promote them to durable normative locations.

The compiler version `compiler::VERSION` is valid only in combination with the exact
`pulldown-cmark` pin declared in `crates/mindcore-runtime/Cargo.toml` (resolved in
`Cargo.lock`). The pin is part of the version contract:
a parser upgrade that changes any compiler output — a digest, a span, an acceptance
decision — requires a compiler version bump, because the cache key `(blob, compiler
version)` must identify one reproducible byte-to-output interpretation across every
consumer.

A rendered human view is a projection over these bytes; no rule here exists to make raw
bytes pleasant to read.

## Current state

### Dialect

One dialect, machine-first. `pulldown-cmark` (version declared in
`crates/mindcore-runtime/Cargo.toml` and resolved in `Cargo.lock`) parses it with exactly two
options set:

```rust
let options = pulldown_cmark::Options::ENABLE_YAML_STYLE_METADATA_BLOCKS
    | pulldown_cmark::Options::ENABLE_HEADING_ATTRIBUTES;
```

Every other `Options` bit stays clear: tables, footnotes, strikethrough, task lists, smart
punctuation, math, definition lists, superscript, subscript and wikilinks are not part of
the dialect, and a future option added to the enum is off by construction.

The document must be valid UTF-8 and must contain no `\r` byte. Line breaks are `\n`. A
line is the byte run between two `\n` bytes, or from the last `\n` to end of input; a
line's range excludes its `\n`.

A blank line is a zero-length line. A line holding only spaces or tabs is not blank: it
violates `trailing_whitespace`.

### Document shape

1. A metadata block at byte offset 0, delimited by `---` on its own first line and by a last
   line of three hyphens or three periods.
2. One and only one ATX H1 (`# `), with no attribute braces: the document's canonical name.
   The H1 is the first **top-level** block after the metadata block — a heading nested in a
   container (a block quote, a list item) is not the document's H1, so a document whose only
   H1 sits inside a container violates `heading_h1_missing`. Content the parser consumes
   without emitting a block event — a link-reference definition is the one construct of that
   kind — counts as content before the H1 and violates `content_before_h1`.
3. Zero or more sections: ATX headings at levels 2 to 6, each carrying exactly one id
   attribute and exactly one `kind` attribute.
4. Anything between the H1 and the first section is lead text: part of the document, part
   of no section.

The canonical name is the H1 text by definition of the grammar. Machine identity is
`DocumentRef.entry_id`, which the validator ties to the declared path — see the sibling
spec `lineage-validator.md` (control checkout, as above).

### Metadata block

The block's first line is exactly `---` (three bytes, no indentation, no trailing
whitespace). Its content ends at the first line inside the block that is exactly three
hyphens or exactly three periods followed by nothing but spaces. The content lines are the
lines between the first line and that closing line, and their ranges come from the source
bytes inside the block's own byte range: the parser may split one block's text into several
events, and it synthesizes whitespace text for an indented line, so neither the event text
nor the block range's last line is a reliable boundary — the block range also swallows a
blank line that follows the closing marker. A content line with leading whitespace is
refused, so the synthesized-indent path never applies to an accepted document.

A content line is either `key:` (empty value) or `key: value` (exactly one space after the
colon, value to end of line). No quoting, no escapes, no continuation lines, no comments,
no leading whitespace: a line that is not one of those two forms violates
`metadata_line_invalid`, which is what refuses a multi-line value. Tab, other C0 control
bytes and DEL are refused inside a key or a value.

Two boundary consequences of the parser's own scanner, both named rather than silent:

- A blank line immediately after the opening line means the parser recognizes no block at
  all, so the document is refused by `metadata_unterminated`, not by
  `metadata_line_invalid`.
- The closing-line match tolerates trailing spaces only so the boundary is found. Such a
  line is still outside a fence, so `trailing_whitespace` refuses it.

Keys are a closed list. Duplicates and unknown keys are refused.

| Key | Required | Value rule |
|-----|----------|------------|
| `canonical_path` | yes | 1 to 16 `/`-separated segments, each 1 to 64 bytes matching `[A-Za-z0-9][A-Za-z0-9._-]*`; total length 1 to 512 bytes; no leading or trailing `/`; no `.` or `..` segment |
| `summary` | yes | 1 to 500 bytes, single line, no leading or trailing whitespace, no control bytes |
| `kind` | no | 1 to 32 bytes matching `[a-z][a-z0-9._-]*` |
| `tags` | no | zero to 32 tags separated by `, ` (comma and one space), each matching `[a-z0-9][a-z0-9._-]*` and at most 32 bytes, no duplicates, declared order preserved; an empty value means no tags |

`canonical_path` is the document's path **below** the tenant root: the tenant and Mind
prefix is composed by the write gate, which knows the admitted tenant, and the store's
`StageRequest.path` is the full tree path. The path is ASCII by rule because its segments
become Git tree and ref components; a collection's display name is not its id.

Key order is free and carries no meaning; the card is emitted in the fixed field order
below. A metadata block that parses but violates any key rule yields `metadata: None`.

### Headings and sections

- ATX only. A setext heading (text underlined with `===` or `---`) violates
  `heading_not_atx`.
- The H1 carries no id, no class and no attribute: any of them violates
  `heading_h1_attribute`. A second H1 violates `heading_h1_multiple`.
- A level 2 to 6 heading carries exactly one id (`heading_id_missing` when absent) matching
  `[a-z0-9][a-z0-9._-]*` and at most 64 bytes (`heading_id_invalid`), exactly one `kind`
  attribute with a value matching the `kind` value rule (`heading_kind_missing`,
  `heading_kind_invalid`), and nothing else — no class, no other attribute name, no
  repeated key (`heading_attr_unexpected`).
- Section ids are unique in one document (`heading_id_duplicate`, span is the second
  occurrence).
- A heading's text is at least one byte and holds no control bytes or DEL
  (`heading_text_invalid`). `Section.heading` is that text, without the attribute braces.
- `kind` vocabulary is not closed by the grammar: the grammar fixes the token shape; the
  set of kinds is knowledge-layer vocabulary.

### Section span

A section's span is half-open, `[start, end)`, where `start` is the first byte of its
heading line and `end` is the first byte of the next heading line at any level, or the
document length for the last section. A child section's bytes are therefore inside no
ancestor's span: a parent's bytes are its heading line plus its direct body.

### Whitespace, fences and hard breaks

- Trailing whitespace — a space or tab as the last byte of a line — is refused outside a
  fenced code block (`trailing_whitespace`, span is that trailing run). Inside a fence it
  is content.
- Fence recognition is exactly the pinned parser's, container-aware: a fenced block opens
  on a line whose first non-space run is at least three backticks or at least three tildes
  and closes on a line whose first non-space run is at least as long, of the same
  character, followed by spaces only (never a tab). The parser consumes a closing line's
  leading spaces up to the opener's indentation before measuring the fence run, so an
  opener and a closer indented two spaces each do close; a backtick opener's info string
  may not contain a backtick. A fence inside a container ends where the container's
  continuation fails — an unclosed fence runs to end of input only at the top level. The
  compiler never recognises a fence the parser does not, because a divergent scan would
  drop or re-slice sections the parser produced. (Aligned to parser behaviour in iteration
  018 task 3; earlier wordings admitted tabs the parser rejects, summed opener/closer
  indentation the parser never sums, and forgot container endings.)
- An explicit hard break is a backslash immediately before the line's `\n`. Two trailing
  spaces are not the hard-break form: they are refused.
- No HTML: an HTML block or inline HTML event violates `html_not_allowed`. The dialect's
  own constructs carry everything the format needs.
- No content other than the metadata block precedes the H1 (`content_before_h1`).

### Digests

All three digests are BLAKE3-128 rendered as 32 lowercase hex characters: the first 16
bytes of the BLAKE3 output, hex-encoded.

| Digest | Input | Job |
|--------|-------|-----|
| `Section.span_digest` | the section's span bytes, verbatim | prove a hydration returned the bytes the handle names |
| `Section.fingerprint` | `normalise(span bytes after the heading line, document fence map)` — the body bytes plus the full-document fence map projected onto them; a fingerprint is a function of the **document** bytes, since container context outside the span decides where a fence inside it ends | decide drift: an edit never drifts a section iff it leaves the normalised body bytes unchanged — a heading/level/position/child edit, a blank-line edit insignificant under step 3's exact rule, or even a fence-context reclassification that leaves the normalised bytes unchanged (see Invariants); conversely a reclassification that changes the normalised bytes drifts the section |
| `Compilation.digest` | `normalise(whole document bytes)` | the document's stable identity across blank-line edits insignificant under step 3's exact rule |

`normalise(bytes, fence_map)` is a pure function of the bytes plus the document's fence
map. The fence map is authoritative and comes from exactly one place: **the single
full-document parse the compiler already performs** — the parser's fenced-block ranges,
projected so that every line of a fenced block (opener line included) is fenced. The
compiler never reparses a section slice in isolation, because container context (a list
that continues, a quote that prefixes) decides where a fence ends, and that context does
not exist outside the full document.

1. Split into lines at `\n`, remembering whether the input ended with `\n`.
2. A line whose start falls inside the fence map is emitted verbatim — fence recognition
   per the fence rule above is exactly the parser's, by construction.
3. Outside a fence, a blank line is emitted only when the previously emitted line is not
   blank. A run of blank lines at the very start of the normalised input or reaching its end
   (a boundary run) is dropped entirely. The equivalence is therefore exact: changing the
   **length** of an interior run of 1..n lines changes nothing; inserting a blank line where
   there were zero interior blanks — or removing the only blank line of an interior run —
   changes the digest input; and boundary runs are insignificant in both presence and
   length.
4. Reassemble the emitted lines with `\n` between them, append one `\n` when the input ended
   with one, and yield the empty string when no line is emitted.

Inside a fence nothing is normalised, because inside a fence a blank line is content. The
output remains a pure function of the input bytes: the fence map is itself a deterministic
function of those bytes under the pinned parser version, and every digest input — including a section fingerprint's — is therefore a pure function of the whole document's bytes, never of the section's bytes alone. (Amended in iteration 018 task 3:
the earlier "reads lines and the fence rule, not parser events" formulation described an
independent scan that cannot agree with the parser's container-aware boundaries.)

### Outline

`Compilation.outline` holds one row per section, in document order, each row the tab-joined
string

```
<level>\t<id>\t<kind>\t<heading>
```

`level` is the decimal digit `2` to `6`; heading text holds no tab by the control-byte rule,
so the four fields round-trip. A document with no sections has an empty outline.

### Violations

A violation is `Violation { rule: &'static str, span: Range<usize>, message: String }` with a
half-open byte range into the submitted bytes. A refusal never repairs, trims, reorders or
re-serialises anything: the caller stores the submitted bytes or nothing.

`Compilation.violations` is sorted by `(span.start, rule)`, so two runs over the same bytes
produce byte-identical output. Sections and metadata are populated from whatever parsed
successfully, and a consumer reads them only when `violations` is empty.

### Rule list

Every rule below is a compilation refusal. The span column is what the violation points at.

| Rule | Condition | Span |
|------|-----------|------|
| `document_not_utf8` | the bytes are not valid UTF-8 | `0..len` |
| `document_carriage_return` | a `\r` byte appears anywhere | that byte |
| `metadata_missing` | byte 0 starts no `---` line | `0..len` |
| `metadata_unterminated` | byte 0 starts a `---` line and no metadata block event starts at 0 | the first line |
| `metadata_line_invalid` | a content line is neither `key:` nor `key: value` | that line |
| `metadata_duplicate_key` | a key appears twice | the second line's key |
| `metadata_unknown_key` | a key outside the closed list | the key token |
| `metadata_key_missing` | a required key is absent | the block |
| `metadata_value_invalid` | a value breaks its key's rule | the value, or the line for an empty required value |
| `content_before_h1` | a block other than the metadata block precedes the H1 | that block |
| `heading_h1_missing` | no H1 | `0..len` |
| `heading_h1_multiple` | a second H1 | the second heading line |
| `heading_h1_attribute` | the H1 carries an id, a class or an attribute | the heading line |
| `heading_not_atx` | a heading comes from a setext underline | the heading line |
| `heading_id_missing` | a level 2 to 6 heading has no id | the heading line |
| `heading_id_invalid` | an id breaks its charset or length rule | the id token |
| `heading_id_duplicate` | two sections share an id | the second id token |
| `heading_kind_missing` | a level 2 to 6 heading has no `kind` | the heading line |
| `heading_kind_invalid` | `kind` has no value or breaks the token rule | the attribute value |
| `heading_attr_unexpected` | a class, another attribute name, or a repeated key | that attribute |
| `heading_text_invalid` | empty heading text, or a control byte in it | the text |
| `html_not_allowed` | an HTML block or inline HTML event | the event range |
| `trailing_whitespace` | a line outside a fence ends in a space or tab | the trailing run |

Precedence is not short-circuit: every applicable rule reports. Two document-level refusals
are mutually exclusive by construction: at byte 0 either a `---` line starts (then
`metadata_missing` cannot fire) or it does not (then `metadata_unterminated` cannot).

### DTOs (revised seam surface)

The compiler produces these shapes; the seam module declares them.

```rust
pub struct Compilation {
    pub metadata: Option<MetadataCard>,
    pub sections: Vec<Section>,
    pub outline: Vec<String>,
    pub digest: String,
    pub violations: Vec<Violation>,
}

pub struct MetadataCard {
    pub canonical_path: String,
    /// Byte range of the value, excluding the key, colon and space.
    pub canonical_path_span: std::ops::Range<usize>,
    pub summary: String,
    pub kind: Option<String>,
    pub tags: Vec<String>,
}

pub struct Section {
    pub id: String,
    /// Byte range of the id token, without its `#` prefix.
    pub id_span: std::ops::Range<usize>,
    pub heading: String,
    pub level: u8,
    pub kind: String,
    pub span: std::ops::Range<usize>,
    pub span_digest: String,
    pub fingerprint: String,
}
```

`CanonicalCompiler::version()` returns `canonical-knowledge/2`. A grammar change that alters
any accepted or refused byte sequence increments the trailing integer in the same change;
the derivation cache key is `(blob, compiler version)`.

### Worked example

These bytes compile with no violation:

```markdown
---
canonical_path: mind-notes/why-seams
summary: Why the seams are traits over DTOs
kind: decision
tags: architecture, seams
---

# Why seams

Composition beats a concrete driver.

## Decision {#why-seams kind=decision}

Seams are traits.

## Cost {#cost kind=trade-off}

One allocation per call.
```

The metadata card is `canonical_path: "mind-notes/why-seams"`, `summary: "Why the seams are
traits over DTOs"`, `kind: Some("decision")`, `tags: ["architecture", "seams"]`. The outline
is `["2\twhy-seams\tdecision\tDecision", "2\tcost\ttrade-off\tCost"]`. The first section's
span starts at the `## Decision` line and ends at the `## Cost` line.

## Invariants

- Compilation is a pure function of `(bytes, compiler version)`: no model, no network, no
  clock, no randomness, and the same bytes produce byte-identical `Compilation` on any host.
  "No randomness" constrains the output: the compile path performs no IO, clock, model or
  entropy work of its own, and no output is ever constructed by iterating a hash-based
  container. Lookup tables inside the pinned parser are keyed by entropy-seeded hashers but
  are never iterated for output, so they cannot affect any `Compilation` field.
- Every accepted or refused byte sequence is decided by a named rule above; there is no
  unclassified input and no repair path.
- The only bytes ever exempted from comparison are blank-line runs outside fences, and only
  for `fingerprint` and `Compilation.digest`.
- A section's span never overlaps a child section's span.
- `span_digest` changes whenever the section's span bytes change, including a heading text
  or attribute edit. `fingerprint` changes exactly when the normalised body bytes change —
  whether because the direct body bytes changed outside the normaliser's equivalence
  (step 3's exact rule) or because the projected full-document fence context reclassified
  the same bytes in a way that changes their normalisation. In practice: a heading edit, a
  level change, a position change or a child edit leaves the normalised bytes unchanged, so
  it never drifts a section. Fence reclassification is just one way the normalised bytes can
  change: de-indenting a list-item heading turns its five-space body from fence content
  into indented code, whose blank runs the normaliser now collapses — the fingerprint
  changes because the normalised bytes changed, which is what drift truthfully reflects.
  A reclassification that leaves the normalised bytes unchanged (for instance a body whose
  lines are all non-blank either way) changes nothing.
- Rule names are stable strings: a fixture asserts each one verbatim.

## Where it lives

- `crates/mindcore-runtime/src/knowledge/compiler.rs` — `CanonicalCompiler`
- `crates/mindcore-runtime/src/knowledge/grammar.rs` — one constant per rule name in the table
- `crates/mindcore-runtime/src/knowledge/metadata.rs` — the block parser
- `crates/mindcore-runtime/src/knowledge/digest.rs` — the three digests and `normalise`
- `crates/mindcore-runtime/docs/grammar.md` — this page, copied verbatim
- `crates/mindcore-runtime/tests/fixtures/` — one negative fixture per rule, one positive
  bundle
- `crates/mindcore-spi/src/knowledge/mod.rs` — the DTO declarations

## Change obligations

- A grammar change updates this page, the crate copy, the compiler version and the fixtures
  in one change.
- A new rule adds its constant, its negative fixture and a row above.
- A DTO field change updates this page and the S1 contract suite in the same change.
