//! Shared deterministic Write Lint engine: zero LLM, zero network, zero I/O.
//!
//! Every external write path runs the same pure checks and returns a stable list of
//! [`WriteLintViolation`] items sorted by `(field, rule)`. Secret values are never echoed.

use std::collections::BTreeSet;

use serde_json::{Map, Value};
use spoke_schemas::data::knowledge_entry::{
    KnowledgeEntryBodyAttributesItemValue, KnowledgeEntryModulesValue,
};
use spoke_schemas::KnowledgeEntry;

/// The refusal details code every Write Lint failure carries.
pub const WRITE_LINT_FAILED: &str = "WRITE_LINT_FAILED";

/// Secret or credential-shaped content was found.
pub const RULE_SECRET_LEAK: &str = "secret_leak";
/// Content is empty or whitespace-only.
pub const RULE_BLANK_CONTENT: &str = "blank_content";
/// Content consists only of placeholder markers such as `TODO` or `TBD`.
pub const RULE_PLACEHOLDER_CONTENT: &str = "placeholder_content";
/// Content exceeds [`MAX_TEXT_BYTES`].
pub const RULE_TEXT_TOO_LONG: &str = "text_too_long";
/// A knowledge entry carries no body summary, attributes, state, or computable content.
pub const RULE_EMPTY_SHELL_KNOWLEDGE: &str = "empty_shell_knowledge";
/// A caller supplied a field the Mind facade owns.
pub const RULE_UNAUTHORIZED_FIELD: &str = "unauthorized_field";
/// Content carries a C0/C1 control character other than `\n`, `\r`, or `\t`.
pub const RULE_ILLEGAL_CONTROL_CHAR: &str = "illegal_control_char";
/// Provenance does not match the strict typed provenance contract.
pub const RULE_PROVENANCE_INVALID: &str = "provenance_invalid";
/// A cited cognition evidence id does not exist or is not live-readable.
pub const RULE_EVIDENCE_UNAVAILABLE: &str = "evidence_unavailable";

/// Runaway text length threshold, in UTF-8 bytes: 65,536 bytes (the capture content ceiling).
pub const MAX_TEXT_BYTES: usize = 65_536;

/// One stable Write Lint violation.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WriteLintViolation {
    pub rule: String,
    pub field: String,
    pub message: String,
    pub hint: String,
}

impl WriteLintViolation {
    fn new(
        rule: &str,
        field: impl Into<String>,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            rule: rule.to_owned(),
            field: field.into(),
            message: message.into(),
            hint: hint.into(),
        }
    }
}

/// The structured result of one lint pass; empty violations means ok.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WriteLintReport {
    pub ok: bool,
    pub violations: Vec<WriteLintViolation>,
}

impl WriteLintReport {
    /// Build a deduplicated report in deterministic `(field, rule)` order.
    #[must_use]
    pub fn from_violations(mut violations: Vec<WriteLintViolation>) -> Self {
        violations.sort_by(|left, right| {
            (&left.field, &left.rule, &left.message).cmp(&(
                &right.field,
                &right.rule,
                &right.message,
            ))
        });
        violations.dedup();
        Self {
            ok: violations.is_empty(),
            violations,
        }
    }
}

/// One evidence reference a cognition record cites in `basis.evidence`.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct CitedEvidence {
    pub kind: String,
    pub id: String,
}

/// Run the text rules (secret, floor, length, control characters) over one field.
#[must_use]
pub fn lint_text(field: &str, text: &str) -> Vec<WriteLintViolation> {
    let mut out = Vec::new();
    if let Some(violation) = lint_content_floor(field, text) {
        out.push(violation);
    }
    out.extend(lint_text_rules(field, text));
    out
}

/// Run the content-floor, secret and illegal control-character rules over one document's text.
///
/// Documents keep their own size contract and are not subject to [`MAX_TEXT_BYTES`].
#[must_use]
pub fn lint_document(text: &str) -> Vec<WriteLintViolation> {
    const FIELD: &str = "bytes";
    let mut out = Vec::new();
    if let Some(violation) = lint_content_floor(FIELD, text) {
        out.push(violation);
    }
    out.extend(lint_content_rules(FIELD, text));
    out
}

fn lint_content_floor(field: &str, text: &str) -> Option<WriteLintViolation> {
    if text.trim().is_empty() {
        Some(WriteLintViolation::new(
            RULE_BLANK_CONTENT,
            field,
            "content is empty or whitespace-only",
            "provide non-empty content before writing",
        ))
    } else if is_placeholder_only(text) {
        Some(WriteLintViolation::new(
            RULE_PLACEHOLDER_CONTENT,
            field,
            "content is only a placeholder marker",
            "replace TODO/TBD with the actual content",
        ))
    } else {
        None
    }
}

/// Run the length, secret and illegal control-character rules without content-floor checks.
fn lint_text_rules(field: &str, text: &str) -> Vec<WriteLintViolation> {
    let mut out = Vec::new();
    if text.len() > MAX_TEXT_BYTES {
        out.push(WriteLintViolation::new(
            RULE_TEXT_TOO_LONG,
            field,
            format!(
                "content is {} bytes, above the {MAX_TEXT_BYTES}-byte limit",
                text.len()
            ),
            "split or shorten the content so it stays within the limit",
        ));
    }
    out.extend(lint_content_rules(field, text));
    out
}

/// Run the secret and illegal control-character rules over one field.
fn lint_content_rules(field: &str, text: &str) -> Vec<WriteLintViolation> {
    let mut out = Vec::new();
    if secret_pattern(text).is_some() {
        out.push(WriteLintViolation::new(
            RULE_SECRET_LEAK,
            field,
            "content looks like a credential or secret",
            "remove secrets and credentials before writing",
        ));
    }
    if text
        .chars()
        .any(|ch| ch.is_control() && !matches!(ch, '\n' | '\r' | '\t'))
    {
        out.push(WriteLintViolation::new(
            RULE_ILLEGAL_CONTROL_CHAR,
            field,
            "content carries an illegal control character",
            "remove C0/C1 control characters; only newline, carriage return and tab are allowed",
        ));
    }
    out
}

fn is_placeholder_only(text: &str) -> bool {
    let words: Vec<String> = text
        .split(|ch: char| ch.is_whitespace() || matches!(ch, '.' | '!' | '?' | ':' | ';' | ','))
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_uppercase)
        .collect();
    !words.is_empty()
        && words
            .iter()
            .all(|word| matches!(word.as_str(), "TODO" | "TBD"))
}

/// Return whether content matches a known credential shape; never echoes the value.
fn secret_pattern(text: &str) -> Option<&'static str> {
    for header in [
        "BEGIN PRIVATE KEY",
        "BEGIN RSA PRIVATE KEY",
        "BEGIN EC PRIVATE KEY",
        "BEGIN OPENSSH PRIVATE KEY",
    ] {
        if text.contains(header) && text.contains("-----") {
            return Some("PEM private key");
        }
    }
    if text.contains("Bearer ")
        && text
            .split("Bearer ")
            .skip(1)
            .any(|tail| tail.chars().take_while(|ch| !ch.is_whitespace()).count() >= 8)
    {
        return Some("Bearer token");
    }
    for prefix in [
        "sk-", "sk_live_", "sk_test_", "rk_live_", "rk_test_", "ghp_", "gho_", "ghs_", "ghu_",
        "AKIA", "xoxb-", "xoxp-",
    ] {
        for (index, _) in text.match_indices(prefix) {
            if !credential_token_boundary(text, index) {
                continue;
            }
            let tail = &text[index + prefix.len()..];
            let tail_len = tail
                .chars()
                .take_while(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_'))
                .count();
            if tail_len >= 8 {
                return Some(prefix);
            }
        }
    }
    if assignment_credential(text) {
        return Some("credential assignment");
    }
    for raw in text.split_whitespace() {
        let token = raw.trim_matches(|ch: char| {
            matches!(
                ch,
                '"' | '\'' | '`' | ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}'
            )
        });
        if pem_payload_shaped(token) {
            return Some("PEM private key");
        }
    }
    None
}

/// A credential prefix must start at a token boundary, so `task-list` never matches `sk-`.
fn credential_token_boundary(text: &str, index: usize) -> bool {
    text[..index]
        .chars()
        .next_back()
        .is_none_or(|ch| !ch.is_ascii_alphanumeric() && !matches!(ch, '_' | '-'))
}

/// A credential key name may follow a `_` or `-` segment (`MIND_API_KEY=`), never a word.
fn assignment_key_boundary(text: &str, index: usize) -> bool {
    text[..index]
        .chars()
        .next_back()
        .is_none_or(|ch| !ch.is_ascii_alphanumeric())
}

fn skip_whitespace(text: &str, mut cursor: usize) -> usize {
    for ch in text[cursor..].chars() {
        if ch.is_whitespace() {
            cursor += ch.len_utf8();
        } else {
            break;
        }
    }
    cursor
}

/// Detect `key=value`, `key: value` and JSON-member credential assignments for sensitive keys.
fn assignment_credential(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for key in [
        "client_secret",
        "secret_access_key",
        "private_key",
        "access_token",
        "refresh_token",
        "session_token",
        "auth_token",
        "secret_key",
        "api_key",
        "api-key",
        "access-token",
        "apikey",
        "password",
        "passwd",
        "token",
        "secret",
    ] {
        for (index, _) in lower.match_indices(key) {
            if !assignment_key_boundary(text, index) {
                continue;
            }
            let after_key = index + key.len();
            if text[after_key..]
                .chars()
                .next()
                .is_some_and(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-'))
            {
                continue;
            }
            let mut cursor = skip_whitespace(text, after_key);
            if matches!(text[cursor..].chars().next(), Some('"' | '\'')) {
                cursor += 1;
                cursor = skip_whitespace(text, cursor);
            }
            if !matches!(text[cursor..].chars().next(), Some(':' | '=')) {
                continue;
            }
            cursor += 1;
            cursor = skip_whitespace(text, cursor);
            if matches!(text[cursor..].chars().next(), Some('"' | '\'')) {
                cursor += 1;
            }
            let value: String = text[cursor..]
                .chars()
                .take_while(|ch| {
                    ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | '/' | '+' | '=')
                })
                .collect();
            if assignment_value_shaped(&value) {
                return true;
            }
        }
    }
    false
}

fn assignment_value_shaped(value: &str) -> bool {
    value.len() >= 8
        && !matches!(
            value.to_ascii_lowercase().as_str(),
            "placeholder"
                | "required"
                | "optional"
                | "none"
                | "null"
                | "example"
                | "redacted"
                | "changeme"
                | "todo"
                | "tbd"
                | "password"
                | "passwd"
                | "secret"
                | "token"
        )
}

fn pem_payload_shaped(token: &str) -> bool {
    let token = token.trim_matches(|ch: char| matches!(ch, '"' | '\'' | ',' | ';'));
    token.len() >= 40
        && token.len() % 4 == 0
        && token.chars().any(|ch| ch.is_ascii_uppercase())
        && token
            .chars()
            .any(|ch| ch.is_ascii_digit() || matches!(ch, '/' | '+' | '='))
        && token.chars().all(|ch| {
            ch.is_ascii_uppercase() || ch.is_ascii_digit() || matches!(ch, '/' | '+' | '=')
        })
}

/// Validate the `extensions.mindcore` namespace against the typed provenance contract.
#[must_use]
pub fn lint_provenance_namespace(namespace: &Map<String, Value>) -> Vec<WriteLintViolation> {
    let field = "extensions.mindcore";
    let non_empty = |name: &str| {
        namespace
            .get(name)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    };
    let valid_quote_span = namespace
        .get("quote_span")
        .is_some_and(quote_span_coordinates);
    let kind = match namespace.get("provenance_kind") {
        None => "document_span",
        Some(Value::String(kind)) => kind.as_str(),
        Some(_) => {
            return vec![WriteLintViolation::new(
                RULE_PROVENANCE_INVALID,
                field,
                "provenance_kind must be a string: document_span, conversation_ref or manual_note",
                "set extensions.mindcore.provenance_kind to a supported kind",
            )];
        }
    };
    let mut out = Vec::new();
    match kind {
        "document_span" => {
            if !non_empty("source_id") {
                out.push(WriteLintViolation::new(
                    RULE_PROVENANCE_INVALID,
                    field,
                    "document_span requires a non-empty extensions.mindcore.source_id",
                    "provide the source document id that the span refers to",
                ));
            }
            if !valid_quote_span {
                out.push(WriteLintViolation::new(
                    RULE_PROVENANCE_INVALID,
                    field,
                    "document_span requires quote_span with start<=end or byte_start<=byte_end",
                    "provide unsigned integer coordinates with start <= end",
                ));
            }
        }
        "conversation_ref" => {
            if !no_file_span(namespace) {
                out.push(WriteLintViolation::new(
                    RULE_PROVENANCE_INVALID,
                    field,
                    "conversation_ref must not carry a source_id or file byte-span member",
                    "remove source_id, quote_span, byte_start, byte_end, start and end",
                ));
            }
            for required in ["conversation_id", "turn_id", "message_id"] {
                if !non_empty(required) {
                    out.push(WriteLintViolation::new(
                        RULE_PROVENANCE_INVALID,
                        field,
                        format!("conversation_ref requires a non-empty {required}"),
                        format!("provide a non-empty extensions.mindcore.{required}"),
                    ));
                }
            }
        }
        "manual_note" => {
            let document_anchor = non_empty("source_id") && valid_quote_span;
            if !document_anchor {
                if !no_file_span(namespace) {
                    out.push(WriteLintViolation::new(
                        RULE_PROVENANCE_INVALID,
                        field,
                        "manual_note must not carry a source_id or file byte-span member",
                        "remove source_id, quote_span, byte_start, byte_end, start and end",
                    ));
                }
                for required in ["author_id", "note"] {
                    if !non_empty(required) {
                        out.push(WriteLintViolation::new(
                            RULE_PROVENANCE_INVALID,
                            field,
                            format!("manual_note requires a non-empty {required}"),
                            format!("provide a non-empty extensions.mindcore.{required}"),
                        ));
                    }
                }
            }
        }
        other => out.push(WriteLintViolation::new(
            RULE_PROVENANCE_INVALID,
            field,
            format!("unsupported provenance_kind {other:?}"),
            "use document_span, conversation_ref or manual_note",
        )),
    }
    out
}

fn quote_span_coordinates(quote_span: &Value) -> bool {
    let Some(object) = quote_span.as_object() else {
        return false;
    };
    let (start, end) = if object.contains_key("byte_start") || object.contains_key("byte_end") {
        (
            object.get("byte_start").and_then(Value::as_u64),
            object.get("byte_end").and_then(Value::as_u64),
        )
    } else {
        (
            object.get("start").and_then(Value::as_u64),
            object.get("end").and_then(Value::as_u64),
        )
    };
    start.zip(end).is_some_and(|(start, end)| start <= end)
}

fn no_file_span(namespace: &Map<String, Value>) -> bool {
    [
        "source_id",
        "quote_span",
        "byte_start",
        "byte_end",
        "start",
        "end",
    ]
    .iter()
    .all(|field| !namespace.contains_key(*field))
}

/// Validate a full extensions object carrying `mindcore`, as capture extensions do.
#[must_use]
pub fn lint_provenance(extensions: &Value) -> Vec<WriteLintViolation> {
    let Some(namespace) = extensions
        .as_object()
        .and_then(|object| object.get("mindcore"))
        .and_then(Value::as_object)
    else {
        return vec![WriteLintViolation::new(
            RULE_PROVENANCE_INVALID,
            "extensions.mindcore",
            "a source anchor under extensions.mindcore is required",
            "provide a document_span, conversation_ref or manual_note anchor",
        )];
    };
    lint_provenance_namespace(namespace)
}

/// Detect caller-supplied fields the Mind facade forbids.
#[must_use]
pub fn lint_unauthorized_fields(object: &Map<String, Value>) -> Vec<WriteLintViolation> {
    ["collection", "owner", "viewpoint"]
        .into_iter()
        .filter(|field| object.contains_key(*field))
        .map(|field| {
            WriteLintViolation::new(
                RULE_UNAUTHORIZED_FIELD,
                field,
                format!("{field} is owned by the Mind facade and cannot be caller-supplied"),
                format!("remove {field}; the opened Mind supplies it"),
            )
        })
        .collect()
}

/// Run the knowledge entry rules over one entry.
#[must_use]
pub fn lint_knowledge(entry: &KnowledgeEntry) -> Vec<WriteLintViolation> {
    let mut out = Vec::new();
    if let Some(summary) = entry.body.summary.as_deref() {
        // A blank optional summary is an empty-shell concern below, not a separate content error.
        if !summary.trim().is_empty() {
            out.extend(lint_text("body.summary", summary));
        }
    }
    out.extend(lint_text_rules("entry_id", &entry.entry_id));
    out.extend(lint_text_rules("entry_type", &entry.entry_type));
    out.extend(lint_text_rules("status", &entry.status));
    out.extend(lint_text_rules(
        "canonical_name",
        entry.canonical_name.as_str(),
    ));
    if let Some(disclosure) = entry.disclosure.as_ref() {
        out.extend(lint_text_rules("disclosure", disclosure.as_str()));
    }
    for tag in &entry.body.tags {
        out.extend(lint_text_rules("body.tags", tag));
    }
    for attribute in &entry.body.attributes {
        out.extend(lint_text_rules(
            "body.attributes.trait_type",
            attribute.trait_type.as_str(),
        ));
        if let Some(display_type) = attribute.display_type.as_deref() {
            out.extend(lint_text_rules(
                "body.attributes.display_type",
                display_type,
            ));
        }
        if let KnowledgeEntryBodyAttributesItemValue::String(value) = &attribute.value {
            out.extend(lint_text_rules("body.attributes.value", value));
        }
    }
    scan_json_map("body.state", &entry.body.state, &mut out);
    if let Some(computable) = &entry.body.computable {
        scan_json_map("body.computable", computable, &mut out);
    }
    for module in entry.modules.values() {
        match module {
            KnowledgeEntryModulesValue::Object(map) => {
                scan_json_map("modules", map, &mut out);
            }
            KnowledgeEntryModulesValue::Array(items) => {
                for item in items {
                    scan_json_strings("modules", item, &mut out);
                }
            }
        }
    }
    for (namespace, map) in &entry.extensions {
        out.extend(lint_text_rules("extensions", namespace.as_str()));
        scan_json_map("extensions", map, &mut out);
    }
    if let Some(anchor) = &entry.source_anchor {
        out.extend(lint_text_rules(
            "source_anchor.source_id",
            &anchor.source_id,
        ));
        if let Some(label) = anchor.label.as_deref() {
            out.extend(lint_text_rules("source_anchor.label", label));
        }
        if let Some(mime_type) = anchor.mime_type.as_deref() {
            out.extend(lint_text_rules("source_anchor.mime_type", mime_type));
        }
        if let Some(snapshot) = &anchor.source_snapshot {
            out.extend(lint_text_rules(
                "source_anchor.source_snapshot.revision",
                snapshot.revision.as_str(),
            ));
            if let Some(system) = &snapshot.system {
                out.extend(lint_text_rules(
                    "source_anchor.source_snapshot.system",
                    system.as_str(),
                ));
            }
        }
        if let Some(digest) = &anchor.span_digest {
            out.extend(lint_text_rules(
                "source_anchor.span_digest.value",
                digest.value.as_str(),
            ));
        }
        for (namespace, map) in anchor.extensions.iter() {
            out.extend(lint_text_rules(
                "source_anchor.extensions",
                namespace.as_str(),
            ));
            scan_json_map("source_anchor.extensions", map, &mut out);
        }
    }
    if let Some(anchor) = &entry.adoption_anchor {
        out.extend(lint_text_rules(
            "adoption_anchor.source_entry_id",
            anchor.source_entry_id.as_str(),
        ));
        out.extend(lint_text_rules(
            "adoption_anchor.source_scope_id",
            anchor.source_scope_id.as_str(),
        ));
        for (namespace, map) in anchor.extensions.iter() {
            out.extend(lint_text_rules(
                "adoption_anchor.extensions",
                namespace.as_str(),
            ));
            scan_json_map("adoption_anchor.extensions", map, &mut out);
        }
    }
    if let Some(owner) = entry.owner.as_deref() {
        out.push(WriteLintViolation::new(
            RULE_UNAUTHORIZED_FIELD,
            "owner",
            format!("owner {owner:?} is owned by the Mind facade and cannot be caller-supplied"),
            "remove owner; the opened Mind supplies it",
        ));
    }
    let attributes = !entry.body.attributes.is_empty();
    let has_state = !entry.body.state.is_empty();
    let has_summary = entry
        .body
        .summary
        .as_deref()
        .is_some_and(|summary| !summary.trim().is_empty());
    let has_computable = entry
        .body
        .computable
        .as_ref()
        .is_some_and(|computable| !computable.is_empty());
    let distinct_name = !entry.canonical_name.as_str().trim().is_empty()
        && entry.canonical_name.as_str() != entry.entry_id;
    if !attributes && !has_state && !has_summary && !has_computable && !distinct_name {
        out.push(WriteLintViolation::new(
            RULE_EMPTY_SHELL_KNOWLEDGE,
            "body",
            "knowledge entry carries no summary, attributes, state or content",
            "provide a body summary, attributes or state for the entry",
        ));
    }
    out
}

fn scan_json_map(field: &str, map: &Map<String, Value>, out: &mut Vec<WriteLintViolation>) {
    for (key, value) in map {
        out.extend(lint_text_rules(field, key));
        scan_json_strings(field, value, out);
    }
}

fn scan_json_strings(field: &str, value: &Value, out: &mut Vec<WriteLintViolation>) {
    match value {
        Value::String(text) => out.extend(lint_text_rules(field, text)),
        Value::Array(items) => {
            for item in items {
                scan_json_strings(field, item, out);
            }
        }
        Value::Object(object) => scan_json_map(field, object, out),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Run the memory content rules over one capture content value.
///
/// A whitespace-only or missing `content.text` is the capture protocol's zero-candidate drop
/// path (the adapter settles a committed receipt with no candidate), so memory lint never emits
/// `blank_content`; every other text rule still applies. Preserved `structured` and `cognition`
/// subtrees are scanned recursively with the secret, control-character and length rules; the
/// blank/placeholder floor stays specific to `content.text`.
#[must_use]
pub fn lint_memory_content(content: &Value) -> Vec<WriteLintViolation> {
    let mut out = Vec::new();
    let Some(object) = content.as_object() else {
        return out;
    };
    out.extend(lint_unauthorized_fields(object));
    if let Some(text) = object.get("text").and_then(Value::as_str) {
        if !text.trim().is_empty() {
            out.extend(lint_text("content.text", text));
        }
    }
    if let Some(structured) = object.get("structured") {
        scan_json_strings("content.structured", structured, &mut out);
    }
    if let Some(cognition) = object.get("cognition") {
        scan_json_strings("content.cognition", cognition, &mut out);
    }
    out
}

/// Run the memory content and typed provenance rules over one capture.
///
/// Missing extensions or a missing `mindcore` namespace fall through to the adapter's own
/// anchor refusal, matching what `capture` and `absorb` run before their transaction opens.
#[must_use]
pub fn lint_memory(content: &Value, extensions: Option<&Value>) -> Vec<WriteLintViolation> {
    if content.as_object().is_none() {
        return Vec::new();
    }
    let mut out = lint_memory_content(content);
    if let Some(namespace) = extensions
        .and_then(Value::as_object)
        .and_then(|object| object.get("mindcore"))
        .and_then(Value::as_object)
    {
        out.extend(lint_provenance_namespace(namespace));
    }
    out
}

/// Run text and structure rules over one cognition record.
#[must_use]
pub fn lint_cognition_record(record: &Value) -> Vec<WriteLintViolation> {
    let mut out = Vec::new();
    scan_strings(record, "record", &mut out);
    out
}

fn scan_strings(value: &Value, field: &str, out: &mut Vec<WriteLintViolation>) {
    match value {
        Value::String(text) => out.extend(lint_text(field, text)),
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                scan_strings(item, &format!("{field}[{index}]"), out);
            }
        }
        Value::Object(object) => {
            for (key, item) in object {
                scan_strings(item, &format!("{field}.{key}"), out);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// Every distinct evidence reference a cognition record cites, in sorted order.
#[must_use]
pub fn cited_evidence(record: &Value) -> Vec<CitedEvidence> {
    let Some(evidence) = record.pointer("/basis/evidence").and_then(Value::as_array) else {
        return Vec::new();
    };
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for entry in evidence {
        let kind = entry
            .get("kind")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let id = entry.get("id").and_then(Value::as_str).unwrap_or_default();
        if id.is_empty() {
            continue;
        }
        let item = CitedEvidence {
            kind: kind.to_owned(),
            id: id.to_owned(),
        };
        if seen.insert(item.clone()) {
            out.push(item);
        }
    }
    out
}

/// The violation shape for a cited evidence reference that is missing or unreadable.
#[must_use]
pub fn evidence_unavailable_violation(_evidence: &CitedEvidence) -> WriteLintViolation {
    WriteLintViolation::new(
        RULE_EVIDENCE_UNAVAILABLE,
        "basis.evidence",
        "a cited evidence reference is missing or not readable by this caller",
        "cite a memory or knowledge id that exists in this Mind and that this caller can read",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use spoke_schemas::data::knowledge_entry::{
        KnowledgeEntryBody, KnowledgeEntryBodyAttributesItem,
        KnowledgeEntryBodyAttributesItemTraitType, KnowledgeEntryCanonicalName,
        KnowledgeEntryModulesValue,
    };
    use std::collections::HashMap;
    use std::num::NonZeroU64;

    fn entry(entry_id: &str, canonical_name: &str, summary: Option<&str>) -> KnowledgeEntry {
        KnowledgeEntry {
            adoption_anchor: None,
            body: KnowledgeEntryBody {
                summary: summary.map(str::to_owned),
                ..KnowledgeEntryBody::default()
            },
            canonical_name: KnowledgeEntryCanonicalName::try_from(canonical_name.to_owned())
                .expect("a canonical name"),
            created_at: None,
            disclosure: None,
            entry_id: entry_id.to_owned(),
            entry_type: "fact".to_owned(),
            extensions: HashMap::new(),
            modules: HashMap::new(),
            owner: None,
            revision: Some(1),
            schema_version: NonZeroU64::new(1).expect("schema baseline"),
            source_anchor: None,
            status: "confirmed".to_owned(),
            updated_at: None,
        }
    }

    fn rules(violations: &[WriteLintViolation]) -> Vec<&str> {
        violations.iter().map(|v| v.rule.as_str()).collect()
    }

    #[test]
    fn secret_patterns_are_rejected_without_echoing_the_secret() {
        let pem = format!("-----BEGIN {}PRIVATE KEY-----", "");
        for secret in [
            "authorization sk-1234567890abcdef".to_owned(),
            "github ghp_1234567890abcdef".to_owned(),
            "aws AKIA1234567890ABCD".to_owned(),
            "header Bearer 1234567890abcdef".to_owned(),
            format!(
                "{pem}\nMIIEowIBAAKCAQEA0Z3VS5JJcds3xfn/ygWyF8PbnGy0AH\n-----END PRIVATE KEY-----"
            ),
        ] {
            let violations = lint_text("body.summary", &secret);
            assert!(
                violations.iter().any(|v| v.rule == RULE_SECRET_LEAK),
                "{secret}"
            );
            assert!(
                violations.iter().all(|v| !v.message.contains("1234567890")
                    && !v.message.contains("AKIA")
                    && !v.message.contains("PRIVATE KEY")),
                "the refusal never echoes the secret: {violations:?}"
            );
        }
        for plain in ["task-list", "risk-free label", "ask-for more"] {
            let violations = lint_text("body.summary", plain);
            assert!(
                violations.iter().all(|v| v.rule != RULE_SECRET_LEAK),
                "{plain}: {violations:?}"
            );
        }
    }

    #[test]
    fn compact_json_assignment_and_colon_credentials_are_detected_without_false_positives() {
        for secret in [
            r#"{"api_key":"sk-1234567890abcdef"}"#,
            r#"{"token":"ghp_1234567890abcdef"}"#,
            r#"{"password": "MySecret123"}"#,
            "api_key=ghp_1234567890abcdef",
            "token=abcdef123456",
            "token=abcdefgh",
            "password=hunter2hunter2",
            "secret=correct-horse-battery",
            "secret=mysecretvalue",
            "password: Hunter2Hunter2",
            "token: abc12345678",
            "MIND_API_KEY=abcdef123456",
            "Authorization: Bearer 1234567890abcdef",
        ] {
            let violations = lint_text("body.summary", secret);
            assert!(
                violations.iter().any(|v| v.rule == RULE_SECRET_LEAK),
                "{secret}: {violations:?}"
            );
            assert!(
                violations.iter().all(|v| !v.message.contains("1234567890")
                    && !v.message.contains("MySecret123")
                    && !v.message.contains("hunter2")),
                "the refusal never echoes the secret: {violations:?}"
            );
        }
        for plain in [
            "task-list",
            "risk-free label",
            "ask-for more",
            "disk-space",
            "token_count=100",
            "password: required",
            r#"{"secret_santa":"gifts-2026"}"#,
        ] {
            let violations = lint_text("body.summary", plain);
            assert!(
                violations.iter().all(|v| v.rule != RULE_SECRET_LEAK),
                "{plain}: {violations:?}"
            );
        }
    }

    #[test]
    fn memory_structured_and_cognition_subtrees_are_scanned_recursively() {
        let secret_structured = json!({
            "text": "a valid note",
            "structured": { "token": "ghp_1234567890abcdef" },
        });
        let violations = lint_memory_content(&secret_structured);
        assert!(
            violations
                .iter()
                .any(|v| v.rule == RULE_SECRET_LEAK && v.field == "content.structured"),
            "{violations:?}"
        );
        assert!(violations.iter().all(|v| !v.message.contains("1234567890")));

        let nested = json!({
            "text": "a valid note",
            "structured": { "nested": [{ "api_key": "sk-1234567890abcdef" }] },
        });
        assert!(lint_memory_content(&nested)
            .iter()
            .any(|v| v.rule == RULE_SECRET_LEAK && v.field == "content.structured"));

        let secret_key = json!({
            "text": "a valid note",
            "structured": { "sk-1234567890abcdef": { "note": "value" } },
        });
        assert!(lint_memory_content(&secret_key)
            .iter()
            .any(|v| v.rule == RULE_SECRET_LEAK && v.field == "content.structured"));

        let control = json!({
            "text": "a valid note",
            "structured": { "note": "gate\u{0007}closed" },
        });
        assert!(lint_memory_content(&control)
            .iter()
            .any(|v| v.rule == RULE_ILLEGAL_CONTROL_CHAR && v.field == "content.structured"));

        let oversized = json!({
            "text": "a valid note",
            "structured": { "long": "x".repeat(MAX_TEXT_BYTES + 1) },
        });
        assert!(lint_memory_content(&oversized)
            .iter()
            .any(|v| v.rule == RULE_TEXT_TOO_LONG && v.field == "content.structured"));

        let secret_cognition = json!({
            "text": "a valid note",
            "cognition": [{ "statement": "Bearer 1234567890abcdef" }],
        });
        assert!(lint_memory_content(&secret_cognition)
            .iter()
            .any(|v| v.rule == RULE_SECRET_LEAK && v.field == "content.cognition"));

        let blank_text_with_secret = json!({
            "text": "   ",
            "structured": { "token": "ghp_1234567890abcdef" },
        });
        assert!(lint_memory_content(&blank_text_with_secret)
            .iter()
            .any(|v| v.rule == RULE_SECRET_LEAK));

        let valid_metadata = json!({
            "text": "a valid note",
            "structured": { "empty": "", "nested": null, "tags": ["red", "blue"] },
            "cognition": [{ "statement": "the gate closes at dusk" }],
        });
        assert_eq!(
            lint_memory_content(&valid_metadata),
            Vec::new(),
            "blank metadata is not a content-floor failure; the floor stays on content.text"
        );
    }

    #[test]
    fn blank_and_placeholder_only_content_is_rejected() {
        for blank in ["", "   ", "\n\t\r"] {
            let violations = lint_text("content.text", blank);
            assert_eq!(rules(&violations), vec![RULE_BLANK_CONTENT], "{blank:?}");
            assert_eq!(
                lint_memory_content(&json!({ "text": blank })),
                Vec::new(),
                "blank memory capture is the classifier drop path"
            );
        }
        assert_eq!(lint_memory_content(&json!({})), Vec::new());
        assert_eq!(
            rules(&lint_memory_content(&json!({ "text": "TODO" }))),
            vec![RULE_PLACEHOLDER_CONTENT]
        );
        assert_eq!(
            rules(&lint_memory_content(
                &json!({ "text": "sk-1234567890abcdef" })
            )),
            vec![RULE_SECRET_LEAK]
        );
        let placeholder_capture = lint_memory(
            &json!({ "text": "   " }),
            Some(&json!({ "mindcore": {
                "provenance_kind": "manual_note",
                "source_id": "manual:operator_7",
                "author_id": "operator_7",
                "note": "kept",
            }})),
        );
        assert_eq!(rules(&placeholder_capture), vec![RULE_PROVENANCE_INVALID]);
        let valid_blank = lint_memory(
            &json!({ "text": "   " }),
            Some(&json!({ "mindcore": {
                "provenance_kind": "document_span",
                "source_id": "docs/blank",
                "quote_span": { "start": 0, "end": 3 },
            }})),
        );
        assert_eq!(valid_blank, Vec::new());
        for placeholder in ["TODO", "todo", "TBD.", "TODO TBD"] {
            let violations = lint_text("content.text", placeholder);
            assert_eq!(
                rules(&violations),
                vec![RULE_PLACEHOLDER_CONTENT],
                "{placeholder:?}"
            );
        }
        let violations = lint_text("content.text", "TODO: replace this later");
        assert_eq!(violations, Vec::new());
    }

    #[test]
    fn document_text_rejects_secrets_controls_blanks_and_placeholders_without_a_length_ceiling() {
        let secret = "authorization sk-1234567890abcdef";
        let violations = lint_document(secret);
        assert_eq!(rules(&violations), vec![RULE_SECRET_LEAK]);
        assert_eq!(violations[0].field, "bytes");
        assert!(!violations[0].message.contains("1234567890"));

        let control = "line one\u{0007}line two";
        let violations = lint_document(control);
        assert_eq!(rules(&violations), vec![RULE_ILLEGAL_CONTROL_CHAR]);

        for blank in ["", "  \n\t"] {
            assert_eq!(rules(&lint_document(blank)), vec![RULE_BLANK_CONTENT]);
        }
        for placeholder in ["TODO", "tbd.", "TODO TBD"] {
            assert_eq!(
                rules(&lint_document(placeholder)),
                vec![RULE_PLACEHOLDER_CONTENT],
                "{placeholder:?}"
            );
        }

        let multi_paragraph = "# Notes\n\nFirst paragraph.\n\nSecond paragraph with TODO: kept.\n";
        assert_eq!(lint_document(multi_paragraph), Vec::new());
        let oversized = "x".repeat(MAX_TEXT_BYTES + 1);
        assert_eq!(
            lint_document(&oversized),
            Vec::new(),
            "documents carry no capture length ceiling"
        );
    }

    #[test]
    fn runaway_length_uses_the_documented_threshold() {
        let at_limit = "x".repeat(MAX_TEXT_BYTES);
        assert_eq!(lint_text("content.text", &at_limit), Vec::new());
        let over_limit = "x".repeat(MAX_TEXT_BYTES + 1);
        let violations = lint_text("content.text", &over_limit);
        assert_eq!(rules(&violations), vec![RULE_TEXT_TOO_LONG]);
    }

    #[test]
    fn illegal_control_characters_are_rejected_but_layout_whitespace_is_allowed() {
        for bad in ["a\u{0000}b", "a\u{0007}b", "a\u{007f}b", "a\u{0085}b"] {
            let violations = lint_text("content.text", bad);
            assert!(
                violations
                    .iter()
                    .any(|v| v.rule == RULE_ILLEGAL_CONTROL_CHAR),
                "{bad:?}: {violations:?}"
            );
        }
        let allowed = "line one\nline two\r\n\ttabbed";
        assert!(lint_text("content.text", allowed)
            .iter()
            .all(|v| v.rule != RULE_ILLEGAL_CONTROL_CHAR));
    }

    #[test]
    fn empty_shell_and_unauthorized_fields_are_rejected() {
        let shell = entry("ke_shell", "ke_shell", None);
        assert!(rules(&lint_knowledge(&shell)).contains(&RULE_EMPTY_SHELL_KNOWLEDGE));

        let mut empty_computable = entry("ke_shell", "ke_shell", None);
        empty_computable.body.computable =
            Some(serde_json::from_value(json!({})).expect("computable map"));
        assert!(
            rules(&lint_knowledge(&empty_computable)).contains(&RULE_EMPTY_SHELL_KNOWLEDGE),
            "an empty computable map is not knowledge content"
        );

        let mut computable = entry("ke_computable_body", "ke_computable_body", None);
        computable.body.computable =
            Some(serde_json::from_value(json!({ "value": 1 })).expect("computable map"));
        assert!(!rules(&lint_knowledge(&computable)).contains(&RULE_EMPTY_SHELL_KNOWLEDGE));

        let named = entry("ke_named", "North gate policy", None);
        assert!(!rules(&lint_knowledge(&named)).contains(&RULE_EMPTY_SHELL_KNOWLEDGE));

        let mut owned = entry(
            "ke_named",
            "North gate policy",
            Some("keep the gate closed"),
        );
        owned.owner = Some("caller_someone".try_into().expect("owner"));
        let violations = lint_knowledge(&owned);
        assert!(violations
            .iter()
            .any(|v| v.rule == RULE_UNAUTHORIZED_FIELD && v.field == "owner"));

        let object = json!({
            "collection": "other",
            "owner": "other",
            "viewpoint": "other",
            "text": "fine",
        });
        let violations = lint_unauthorized_fields(object.as_object().expect("object"));
        let fields: Vec<&str> = violations.iter().map(|v| v.field.as_str()).collect();
        assert_eq!(fields, vec!["collection", "owner", "viewpoint"]);
    }

    #[test]
    fn knowledge_non_summary_fields_are_scanned_without_blank_false_positives() {
        let attribute = |value: &str| KnowledgeEntryBodyAttributesItem {
            display_type: None,
            max_value: None,
            trait_type: KnowledgeEntryBodyAttributesItemTraitType::try_from("tier")
                .expect("trait type"),
            value: KnowledgeEntryBodyAttributesItemValue::String(value.to_owned()),
        };
        let mut short = entry("ke_short", "North gate policy", None);
        short.body.attributes.push(attribute("red"));
        assert_eq!(lint_knowledge(&short), Vec::new());

        let mut secret = entry("ke_attr_secret", "North gate policy", None);
        secret
            .body
            .attributes
            .push(attribute("token ghp_1234567890abcdef"));
        let violations = lint_knowledge(&secret);
        assert!(violations
            .iter()
            .any(|v| v.rule == RULE_SECRET_LEAK && v.field == "body.attributes.value"));
        assert!(violations.iter().all(|v| !v.message.contains("1234567890")));

        let mut state = entry("ke_state", "North gate policy", None);
        state
            .body
            .state
            .insert("note".to_owned(), json!("gate\u{0007}closed"));
        assert!(rules(&lint_knowledge(&state)).contains(&RULE_ILLEGAL_CONTROL_CHAR));

        let mut computable = entry("ke_computable", "North gate policy", None);
        computable.body.computable = Some(
            serde_json::from_value(json!({ "api": "sk-1234567890abcdef" }))
                .expect("computable map"),
        );
        assert!(rules(&lint_knowledge(&computable)).contains(&RULE_SECRET_LEAK));

        let mut tagged = entry("ke_tags", "North gate policy", None);
        tagged.body.tags.push("Bearer 1234567890abcdef".to_owned());
        assert!(rules(&lint_knowledge(&tagged)).contains(&RULE_SECRET_LEAK));

        let mut module = entry("ke_module", "North gate policy", None);
        module.modules.insert(
            "activation".try_into().expect("module key"),
            KnowledgeEntryModulesValue::Object(Map::from_iter([(
                "secret".to_owned(),
                json!(concat!("xoxb", "-0000000000000000")),
            )])),
        );
        assert!(rules(&lint_knowledge(&module)).contains(&RULE_SECRET_LEAK));

        let canonical = entry("ke_canonical", "ghp_1234567890abcdef", None);
        assert!(lint_knowledge(&canonical)
            .iter()
            .any(|v| v.rule == RULE_SECRET_LEAK && v.field == "canonical_name"));
    }

    #[test]
    fn typed_provenance_validates_document_span_conversation_ref_and_manual_note() {
        for namespace in [
            json!({
                "provenance_kind": "document_span",
                "source_id": "docs/spec.md",
                "quote_span": { "start": 0, "end": 12 },
            }),
            json!({
                "provenance_kind": "document_span",
                "source_id": "docs/spec.md",
                "quote_span": { "byte_start": 10, "byte_end": 40 },
            }),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_1",
                "turn_id": "turn_2",
                "message_id": "msg_3",
            }),
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "kept the gate closed at dusk",
            }),
        ] {
            let violations = lint_provenance_namespace(namespace.as_object().expect("namespace"));
            assert_eq!(violations, Vec::new(), "{namespace}");
            let wrapped = json!({ "mindcore": namespace });
            assert_eq!(lint_provenance(&wrapped), Vec::new());
        }

        for malformed in [
            json!({ "provenance_kind": "document_span", "quote_span": { "start": 0, "end": 2 } }),
            json!({
                "provenance_kind": "document_span",
                "source_id": " ",
                "quote_span": { "start": 0, "end": 2 },
            }),
            json!({
                "provenance_kind": "document_span",
                "source_id": "docs/spec.md",
                "quote_span": { "start": 5, "end": 2 },
            }),
            json!({
                "provenance_kind": "document_span",
                "source_id": "docs/spec.md",
                "quote_span": { "byte_start": 5, "byte_end": 2 },
            }),
            json!({
                "provenance_kind": "conversation_ref",
                "source_id": "conversation:conv_1",
                "conversation_id": "conv_1",
                "turn_id": "turn_2",
                "message_id": "msg_3",
            }),
            json!({
                "provenance_kind": "conversation_ref",
                "conversation_id": "conv_1",
                "turn_id": "turn_2",
            }),
            json!({
                "provenance_kind": "manual_note",
                "source_id": "manual:operator_7",
                "author_id": "operator_7",
                "note": "kept",
            }),
            json!({
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": " ",
            }),
            json!({ "provenance_kind": "unknown" }),
            json!({}),
        ] {
            let violations = lint_provenance_namespace(malformed.as_object().expect("namespace"));
            assert!(
                violations.iter().any(|v| v.rule == RULE_PROVENANCE_INVALID),
                "{malformed}: {violations:?}"
            );
        }

        let missing = lint_provenance(&json!({}));
        assert!(rules(&missing).contains(&RULE_PROVENANCE_INVALID));
        let missing_extensions = lint_memory(&json!({ "text": "a valid note" }), None);
        assert_eq!(
            missing_extensions,
            Vec::new(),
            "missing extensions falls through to the adapter's anchor refusal"
        );
        let missing_namespace = lint_memory(&json!({ "text": "a valid note" }), Some(&json!({})));
        assert_eq!(missing_namespace, Vec::new());
        let invalid_namespace = lint_memory(
            &json!({ "text": "a valid note" }),
            Some(&json!({ "mindcore": { "provenance_kind": "unknown" } })),
        );
        assert!(rules(&invalid_namespace).contains(&RULE_PROVENANCE_INVALID));
        let non_object_content = lint_memory(
            &json!("not an object"),
            Some(&json!({ "mindcore": { "provenance_kind": "unknown" } })),
        );
        assert_eq!(non_object_content, Vec::new());
        assert_eq!(
            lint_memory_content(&json!({ "text": "a valid note" })),
            Vec::new()
        );
        let valid = lint_memory(
            &json!({ "text": "a valid note" }),
            Some(&json!({ "mindcore": {
                "provenance_kind": "manual_note",
                "author_id": "operator_7",
                "note": "a valid note",
            }})),
        );
        assert_eq!(valid, Vec::new());
    }

    #[test]
    fn cognition_cited_evidence_violation_shape_is_deterministic() {
        let record = json!({
            "kind": "belief",
            "record_id": "cog_one",
            "basis": {
                "kind": "evidence",
                "evidence": [
                    { "kind": "knowledge_entry", "namespace": "mindcore", "id": "ke_one" },
                    { "kind": "memory_record", "namespace": "mindcore", "id": "rec_one" },
                    { "kind": "memory_record", "namespace": "mindcore", "id": "rec_one" },
                ],
            },
        });
        let cited = cited_evidence(&record);
        assert_eq!(
            cited,
            vec![
                CitedEvidence {
                    kind: "knowledge_entry".to_owned(),
                    id: "ke_one".to_owned(),
                },
                CitedEvidence {
                    kind: "memory_record".to_owned(),
                    id: "rec_one".to_owned(),
                },
            ]
        );
        let violation = evidence_unavailable_violation(&cited[0]);
        assert_eq!(violation.rule, RULE_EVIDENCE_UNAVAILABLE);
        assert_eq!(violation.field, "basis.evidence");
        assert!(!violation.message.is_empty());
        assert!(!violation.hint.is_empty());

        let report = WriteLintReport::from_violations(vec![
            violation.clone(),
            WriteLintViolation {
                rule: RULE_SECRET_LEAK.to_owned(),
                field: "record.target.text".to_owned(),
                message: "secret".to_owned(),
                hint: "remove".to_owned(),
            },
            violation,
        ]);
        assert!(!report.ok);
        assert_eq!(report.violations.len(), 2);
        assert!(report
            .violations
            .windows(2)
            .all(|pair| (&pair[0].field, &pair[0].rule) <= (&pair[1].field, &pair[1].rule)));
        assert_eq!(
            report,
            WriteLintReport::from_violations(report.violations.clone())
        );
    }
}
