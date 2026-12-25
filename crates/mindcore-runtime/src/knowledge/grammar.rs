//! One constant per refusal rule, plus the constructor every rule reports
//! through. The strings are the wire names a fixture asserts verbatim; the
//! compiler reports them through `Violation::rule`.

use std::ops::Range;

use mindcore_spi::knowledge::Violation;

/// A refusal at `span`, naming `rule`. The message repeats the rule name, so no
/// caller has to parse it to learn which rule fired.
pub(crate) fn violation(rule: &'static str, span: Range<usize>) -> Violation {
    Violation {
        rule,
        span,
        message: format!("document violates `{rule}`"),
    }
}

pub const DOCUMENT_NOT_UTF8: &str = "document_not_utf8";
pub const DOCUMENT_CARRIAGE_RETURN: &str = "document_carriage_return";
pub const METADATA_MISSING: &str = "metadata_missing";
pub const METADATA_UNTERMINATED: &str = "metadata_unterminated";
pub const METADATA_LINE_INVALID: &str = "metadata_line_invalid";
pub const METADATA_DUPLICATE_KEY: &str = "metadata_duplicate_key";
pub const METADATA_UNKNOWN_KEY: &str = "metadata_unknown_key";
pub const METADATA_KEY_MISSING: &str = "metadata_key_missing";
pub const METADATA_VALUE_INVALID: &str = "metadata_value_invalid";
pub const CONTENT_BEFORE_H1: &str = "content_before_h1";
pub const HEADING_H1_MISSING: &str = "heading_h1_missing";
pub const HEADING_H1_MULTIPLE: &str = "heading_h1_multiple";
pub const HEADING_H1_ATTRIBUTE: &str = "heading_h1_attribute";
pub const HEADING_NOT_ATX: &str = "heading_not_atx";
pub const HEADING_ID_MISSING: &str = "heading_id_missing";
pub const HEADING_ID_INVALID: &str = "heading_id_invalid";
pub const HEADING_ID_DUPLICATE: &str = "heading_id_duplicate";
pub const HEADING_KIND_MISSING: &str = "heading_kind_missing";
pub const HEADING_KIND_INVALID: &str = "heading_kind_invalid";
pub const HEADING_ATTR_UNEXPECTED: &str = "heading_attr_unexpected";
pub const HEADING_TEXT_INVALID: &str = "heading_text_invalid";
pub const HTML_NOT_ALLOWED: &str = "html_not_allowed";
pub const TRAILING_WHITESPACE: &str = "trailing_whitespace";
