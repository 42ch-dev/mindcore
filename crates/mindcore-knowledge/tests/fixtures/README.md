# Fixture corpus for the canonical knowledge grammar

Authoritative grammar: `../../docs/grammar.md` (verbatim copy of
`.mstar/iterations/018-knowledge-write-store/specs/architecture/knowledge-grammar.md`).

## Files

- `positive-valid.md` — one document that compiles with zero violations: metadata block
  with all four keys, exactly one H1, lead text with an explicit hard break (backslash
  before `\n`), three sections at levels 2, 2, 3 each carrying `#id` and `kind=`
  attributes, and a fenced block containing trailing spaces (content inside a fence).
- `negative-<rule>.md` — exactly 23 documents, one per rule in the spec § Rule list.
  Each negative triggers its expected rule and no other rule.

## Loader contract

The first line of every negative file is an HTML-free comment of the form

```
# expect: rule=<rule-name> span=<start>..<end>
```

The loader strips this line before compilation; the span numbers refer to the bytes
**after** stripping (the compiled document itself), as a half-open byte range per the
spec § Violations. The same mapping is machine-readable below as CSV.

## Rule ↔ file index

```csv
rule,file,span
content_before_h1,negative-content-before-h1.md,40..56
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
heading_not_atx,negative-heading-not-atx.md,49..56
heading_text_invalid,negative-heading-text-invalid.md,52..60
html_not_allowed,negative-html-not-allowed.md,74..78
metadata_duplicate_key,negative-metadata-duplicate-key.md,35..42
metadata_key_missing,negative-metadata-key-missing.md,0..27
metadata_line_invalid,negative-metadata-line-invalid.md,24..37
metadata_missing,negative-metadata-missing.md,0..45
metadata_unknown_key,negative-metadata-unknown-key.md,35..40
metadata_unterminated,negative-metadata-unterminated.md,0..3
metadata_value_invalid,negative-metadata-value-invalid.md,20..23
trailing_whitespace,negative-trailing-whitespace.md,84..85
```

## Caveats

- `negative-document-not-utf8.md` contains a raw `0xff` byte; the span `0..len` is the
  whole compiled document (85 bytes), per the spec.
- `negative-metadata-unterminated.md`: an unterminated metadata block swallows the rest
  of the document, so `heading_h1_missing` is unavoidable as a secondary violation — the
  H1 exists in the bytes but is never a parsed block. This is inherent to the malformed
  input; compiler tests should assert `metadata_unterminated` is present rather than
  exact equality for this one file.
- `negative-heading-text-invalid.md` contains a raw DEL (`0x7f`) byte in the heading
  text. Handle with byte-level tools.
