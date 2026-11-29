# Fixture corpus for the canonical knowledge grammar

Authoritative grammar: `../../docs/grammar.md` (verbatim copy of
`.mstar/iterations/018-knowledge-write-store/specs/architecture/knowledge-grammar.md`).

## Files

- `positive-valid.md` — one document that compiles with zero violations: metadata block
  with all four keys, exactly one H1, lead text with an explicit hard break (backslash
  before `\n`), three sections at levels 2, 2, 3 each carrying `#id` and `kind=`
  attributes, and a fenced block containing trailing spaces (content inside a fence).
- `negative-<rule>.md` — exactly 23 documents, one per rule in the spec § Rule list, plus
  two more for the document-shape rules D22 added a case to. `negative-nested-h1-in-quote.md`
  covers "a container is not the document's heading": the parser sees the quoted `# Title` as
  a heading inside a block quote, so the document has no top-level H1 and the rule table's
  `heading_h1_missing` row applies. `negative-link-reference-before-h1.md` covers a
  link-reference definition, the one construct the parser consumes without emitting an
  event; it is still content before the H1, so `content_before_h1` points at its line.
  Each negative triggers exactly its declared diagnostic set: single-rule for every
  fixture except where the input inherently cannot isolate one rule (the unterminated
  metadata case — see Caveats). Task 3 assertions must match the complete declared
  (rule, span) list for each fixture exactly — no more, no fewer.

## Loader contract

The first lines of every negative file are expectation comments of the form

```
# expect: rule=<rule-name> span=<start>..<end>
```

Most files have exactly one such line; files that unavoidably trigger several rules list
one line per expected violation. The loader strips every leading `# expect:` line before
compilation; the span numbers refer to the bytes **after** stripping (the compiled
document itself), as half-open byte ranges per the spec § Violations. The same mapping
is machine-readable below as CSV (one row per expected violation).

## Rule ↔ file index

```csv
rule,file,span
content_before_h1,negative-content-before-h1.md,40..57
document_carriage_return,negative-document-carriage-return.md,53..54
document_not_utf8,negative-document-not-utf8.md,0..85
heading_attr_unexpected,negative-heading-attr-unexpected.md,72..76
heading_h1_attribute,negative-heading-h1-attribute.md,40..62
heading_h1_missing,negative-heading-h1-missing.md,0..76
heading_h1_multiple,negative-heading-h1-multiple.md,56..64
heading_id_duplicate,negative-heading-id-duplicate.md,90..93
heading_id_invalid,negative-heading-id-invalid.md,58..61
heading_id_missing,negative-heading-id-missing.md,49..67
heading_kind_invalid,negative-heading-kind-invalid.md,67..70
heading_kind_missing,negative-heading-kind-missing.md,49..62
heading_not_atx,negative-heading-not-atx.md,49..73
heading_text_invalid,negative-heading-text-invalid.md,52..60
heading_h1_missing,negative-nested-h1-in-quote.md,0..87
html_not_allowed,negative-html-not-allowed.md,74..78
metadata_duplicate_key,negative-metadata-duplicate-key.md,35..42
metadata_key_missing,negative-metadata-key-missing.md,0..27
metadata_line_invalid,negative-metadata-line-invalid.md,24..37
metadata_missing,negative-metadata-missing.md,0..45
metadata_unknown_key,negative-metadata-unknown-key.md,35..40
metadata_unterminated,negative-metadata-unterminated.md,0..3
content_before_h1,negative-metadata-unterminated.md,0..4
content_before_h1,negative-metadata-unterminated.md,4..35
metadata_value_invalid,negative-metadata-value-invalid.md,20..23
content_before_h1,negative-link-reference-before-h1.md,40..65
content_before_h1,negative-link-reference-titled.md,40..75
content_before_h1,negative-link-reference-multiline-destination.md,40..67
content_before_h1,negative-link-reference-balanced-parens.md,40..71
trailing_whitespace,negative-trailing-whitespace.md,84..85
```

## Caveats

- `negative-metadata-unterminated.md` is the one fixture whose expected set is
  multi-valued by design. EOF without a closing delimiter leaves no metadata block: the
  opening `---` parses as a thematic break (span `0..4`, including its `\n`) and the two
  apparent metadata lines as a paragraph (span `4..35`, including its final `\n`). Both
  blocks precede the H1, so the complete diagnostic set is `metadata_unterminated` at
  `0..3` plus two `content_before_h1` violations at `0..4` and `4..35`. Task 3 must assert
  all three for this input; single-rule purity is impossible here because the spec
  reports every applicable rule.
- `negative-document-not-utf8.md` contains a raw `0xff` byte; the span `0..len` is the
  whole compiled document (85 bytes), per the spec.
- `negative-heading-text-invalid.md` contains a raw DEL (`0x7f`) byte in the heading
  text. Handle with byte-level tools.
