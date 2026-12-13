use std::fs;
use std::path::{Path, PathBuf};

const CRATES: &[&str] = &[
    "mindcore-base",
    "mindcore-spi",
    "mindcore-runtime",
    "mindcore-sqlite",
    "mindcore-knowledge",
    "mindcore-spoke",
    "mindcore-binding",
    "mindcore-daemon",
];

fn rust_files(dir: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

/// A copy of `source` with comments, string and character literals blanked to spaces.
///
/// Offsets and newlines survive, so every position the scan reports still points into the real
/// source. Comments and literals are the only places Rust lets an `impl` or a declaration appear
/// without being one, so the scan reads this masked copy instead of guessing per line.
fn mask_literals(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut masked = bytes.to_vec();
    let mut index = 0;
    while index < bytes.len() {
        let start = index;
        let literal = match bytes[index] {
            b'/' if bytes.get(index + 1) == Some(&b'/') => {
                while index < bytes.len() && bytes[index] != b'\n' {
                    index += 1;
                }
                Some(index)
            }
            b'/' if bytes.get(index + 1) == Some(&b'*') => {
                // Rust block comments nest.
                let mut depth = 0usize;
                while index < bytes.len() {
                    if bytes[index..].starts_with(b"/*") {
                        depth += 1;
                        index += 2;
                    } else if bytes[index..].starts_with(b"*/") {
                        depth = depth.saturating_sub(1);
                        index += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        index += 1;
                    }
                }
                Some(index)
            }
            b'"' => Some(skip_string(bytes, index)),
            b'b' | b'c' if bytes.get(index + 1) == Some(&b'"') => {
                Some(skip_string(bytes, index + 1))
            }
            b'b' if bytes.get(index + 1) == Some(&b'\'') => skip_char(bytes, index + 1),
            b'r' if raw_string_start(bytes, index, 1) => Some(skip_raw(bytes, index, 1)),
            b'b' if raw_string_start(bytes, index, 2) => Some(skip_raw(bytes, index, 2)),
            b'\'' => skip_char(bytes, index),
            _ => None,
        };
        match literal {
            Some(end) => {
                blank_range(&mut masked, start, end);
                index = end.max(start + 1);
            }
            None => index += 1,
        }
    }
    String::from_utf8(masked).expect("masking keeps the source's UTF-8")
}

/// Whether a raw string starts at `index`, `prefix` bytes in: `r"`, `r#"…"#`, `br"`, `br#"…"#`.
fn raw_string_start(bytes: &[u8], index: usize, prefix: usize) -> bool {
    let mut cursor = index + prefix;
    while bytes.get(cursor) == Some(&b'#') {
        cursor += 1;
    }
    bytes.get(cursor) == Some(&b'"')
}

/// Blanks everything between `start` and `end` except newlines, so line structure is untouched.
fn blank_range(masked: &mut [u8], start: usize, end: usize) {
    let end = end.min(masked.len());
    for byte in &mut masked[start.min(end)..end] {
        if *byte != b'\n' {
            *byte = b' ';
        }
    }
}

/// The position after one quoted string whose opening quote is `quote`.
fn skip_string(bytes: &[u8], quote: usize) -> usize {
    let mut cursor = quote + 1;
    while cursor < bytes.len() {
        match bytes[cursor] {
            b'\\' => cursor += 2,
            b'"' => return cursor + 1,
            _ => cursor += 1,
        }
    }
    quote + 1
}

/// The position after one raw string starting at the `r` of `r"…"`/`r#"…"#`, `prefix` bytes in.
fn skip_raw(bytes: &[u8], index: usize, prefix: usize) -> usize {
    let mut cursor = index + prefix;
    let mut hashes = 0;
    while bytes.get(cursor) == Some(&b'#') {
        hashes += 1;
        cursor += 1;
    }
    if bytes.get(cursor) != Some(&b'"') {
        return index + prefix;
    }
    cursor += 1;
    while cursor < bytes.len() {
        if bytes[cursor] == b'"'
            && bytes[cursor + 1..]
                .iter()
                .take(hashes)
                .filter(|byte| **byte == b'#')
                .count()
                == hashes
        {
            return cursor + 1 + hashes;
        }
        cursor += 1;
    }
    bytes.len()
}

/// The position after one character literal, or `None` when the `'` opens a lifetime instead
/// (`'a`, `'static`, `'_`), which is code and stays as it is.
fn skip_char(bytes: &[u8], quote: usize) -> Option<usize> {
    let mut cursor = quote + 1;
    if bytes.get(cursor) == Some(&b'\\') {
        cursor += 2;
        while cursor < bytes.len() && bytes[cursor] != b'\'' {
            cursor += 1;
        }
    } else {
        // One character (its UTF-8 bytes), then the closing quote.
        let mut width = 1;
        while cursor + width < bytes.len() && (bytes[cursor + width] & 0b1100_0000) == 0b1000_0000 {
            width += 1;
        }
        if bytes.get(cursor + width) != Some(&b'\'') {
            return None;
        }
        cursor += width;
    }
    (cursor < bytes.len()).then_some(cursor + 1)
}

fn identifiers(source: &str) -> impl Iterator<Item = &str> {
    source
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
}

/// One identifier the scan reads: the source text, the name it declares, and where it starts.
///
/// A raw identifier's `r#` is notation, not part of its name, so `r#commit` declares `commit`; a
/// raw lifetime stays one token whose name is the whole lifetime, never its keyword suffix.
struct Token<'a> {
    text: &'a str,
    name: &'a str,
    at: usize,
}

/// One lexical item: an identifier, or the structure the `impl` walk needs (with its offset).
enum Item<'a> {
    Token(Token<'a>),
    Open(usize),
    Close,
    Semi,
}

/// Every identifier and structural item of `source`, in order.
fn items(source: &str) -> Vec<Item<'_>> {
    let bytes = source.as_bytes();
    let mut items = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'\'' {
            // Literals are masked, so a `'` opens a lifetime: one token, raw or not.
            let mut cursor = index + 1;
            if bytes.get(cursor) == Some(&b'r') && bytes.get(cursor + 1) == Some(&b'#') {
                cursor += 2;
            }
            while cursor < bytes.len()
                && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
            {
                cursor += 1;
            }
            let end = cursor.max(index + 1);
            items.push(Item::Token(Token {
                text: &source[index..end],
                name: &source[index..end],
                at: index,
            }));
            index = end;
            continue;
        }
        if byte.is_ascii_alphanumeric() || byte == b'_' {
            let start = index;
            while index < bytes.len()
                && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
            {
                index += 1;
            }
            let mut name = &source[start..index];
            if name == "r"
                && bytes.get(index) == Some(&b'#')
                && bytes
                    .get(index + 1)
                    .is_some_and(|byte| byte.is_ascii_alphabetic() || *byte == b'_')
            {
                let from = index + 1;
                index = from;
                while index < bytes.len()
                    && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                {
                    index += 1;
                }
                name = &source[from..index];
            }
            items.push(Item::Token(Token {
                text: &source[start..index],
                name,
                at: start,
            }));
            continue;
        }
        match byte {
            b'{' => items.push(Item::Open(index)),
            b'}' => items.push(Item::Close),
            b';' => items.push(Item::Semi),
            _ => {}
        }
        index += 1;
    }
    items
}

/// The identifiers of `source`, in order.
fn source_tokens(source: &str) -> Vec<Token<'_>> {
    items(source)
        .into_iter()
        .filter_map(|item| match item {
            Item::Token(token) => Some(token),
            _ => None,
        })
        .collect()
}

/// The type of the innermost `impl` block that encloses the declaration at `offset`.
///
/// Tracked through brace depth, so an `impl` nested in a `mod` counts and one that merely shares a
/// line range with a declaration never does.
fn enclosing_type(code: &str, offset: usize) -> Option<&str> {
    // The type of each open block: `Some` for an `impl` block, `None` for anything else.
    let mut blocks: Vec<Option<&str>> = Vec::new();
    let mut header = None;
    for item in items(&code[..offset]) {
        match item {
            // Only the keyword opens an impl: `r#impl` is a name, and `'r#impl` is a lifetime.
            Item::Token(token) if token.text == "impl" => {
                header = Some(token.at + token.text.len())
            }
            Item::Token(_) => {}
            Item::Open(at) => {
                blocks.push(header.take().and_then(|from| impl_type(&code[from..at])))
            }
            Item::Close => {
                blocks.pop();
            }
            Item::Semi => header = None,
        }
    }
    blocks.into_iter().rev().find_map(|owner| owner)
}

/// The implemented type's name from one `impl` header: the type after `for` when a trait is
/// implemented, otherwise the first type after the header's own generic parameters.
fn impl_type(header: &str) -> Option<&str> {
    let header = skip_generics(header);
    let target = header
        .split_once(" for ")
        .map_or(header, |(_, target)| target);
    source_tokens(target)
        .into_iter()
        .map(|token| token.name)
        .find(|name| name.starts_with(|c: char| c.is_ascii_uppercase()))
}

fn skip_generics(header: &str) -> &str {
    let header = header.trim_start();
    if !header.starts_with('<') {
        return header;
    }
    let mut depth = 0usize;
    for (index, character) in header.char_indices() {
        match character {
            '<' => depth += 1,
            '>' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return header[index + 1..].trim_start();
                }
            }
            _ => {}
        }
    }
    header
}

/// The owned connection's guard owns one transaction's terminal; exactly its own `commit` and
/// `rollback` functions in the innermost `impl TransactionGuard` are exempt. A same-named function
/// on any other type — the same file included — stays a violation; fields never reach this check.
fn sanctioned_guard_terminal(relative: &str, code: &str, offset: usize, declaration: &str) -> bool {
    relative.ends_with("mindcore-sqlite/src/connection.rs")
        && matches!(declaration, "commit" | "rollback")
        && enclosing_type(code, offset) == Some("TransactionGuard")
}

fn forbidden(source: &str, banned: &[&str]) -> Vec<String> {
    identifiers(source)
        .filter(|token| banned.iter().any(|name| token.eq_ignore_ascii_case(name)))
        .map(str::to_owned)
        .collect()
}

/// The owned connection's own transaction terminus names the rollback it observes before the lease
/// is served again (the I-000387 terminal accounting). Exactly these trimmed lines of that one file
/// are exempt: the binding that observes the unwind's rollback and its one use. Any other
/// occurrence of the retired term, in that file or elsewhere, stays a violation.
fn sanctioned_lease_line(path: &Path, line: &str) -> bool {
    path.ends_with("mindcore-sqlite/src/connection.rs")
        && matches!(
            line.trim(),
            "let rolled_back = catch_unwind(AssertUnwindSafe(|| {"
                | "if !matches!(rolled_back, Ok(Ok(()))) {"
        )
}

fn retired_settlement_terms(path: &Path, source: &str, banned: &[&str]) -> Vec<String> {
    let mut terms = Vec::new();
    for line in source.lines() {
        if sanctioned_lease_line(path, line) {
            continue;
        }
        terms.extend(forbidden(line, banned));
    }
    terms
}

fn unexpected_public_functions(source: &str, allowed: &[&str]) -> Vec<String> {
    let code = source
        .lines()
        .map(|line| line.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let tokens: Vec<_> = identifiers(&code).collect();
    tokens
        .windows(4)
        .filter_map(|tokens| {
            let name = match tokens {
                ["pub", "fn", name, ..] | ["pub", "async", "fn", name] => *name,
                _ => return None,
            };
            (!allowed.contains(&name)).then(|| name.to_owned())
        })
        .collect()
}
fn unexpected_write_declarations(root: &Path) -> Vec<String> {
    let allowed = [
        ("mindcore-base/src/cognition.rs", "append_cognition_record"),
        ("mindcore-base/src/ir.rs", "delete_provider_meta insert_candidate insert_grant insert_journal_intent insert_profile insert_receipt insert_record insert_reflection insert_review insert_subject put_provider_meta update_candidate update_grant update_journal_intent update_profile update_receipt update_record update_space update_subject"),
        ("mindcore-base/src/knowledge.rs", "fact_put_needs_anchor write_adopted_entry"),
        ("mindcore-spi/src/frame.rs", "admit"),
        ("mindcore-spi/src/knowledge/mod.rs", "publish publish_batch write_lineage"),
        ("mindcore-spi/src/workflows.rs", "admit_frame commit_cognition recorded_update settle_recall update_candidate"),
        ("mindcore-spi/src/retrieval.rs", "admit"),
        ("mindcore-spi/src/knowledge/mod.rs", "admit"),
        // Scoped delete/receipt facade methods delegate to the served write boundary above;
        // receipt_value is projection only and opens no store or transaction. The Memory
        // lifecycle mutations are the adapter's own staged methods: the handle names the
        // transaction they run in and owns none.
        // `write_document` is gate composition, not a new boundary: it shapes the source like the
        // batch item and delegates to `write_document_with_receipt`, which carries the gate's own
        // replay flag beside the entry and opens no store or transaction of its own.
        // The two receipt lookups are reads: the Memory row resolves on a deferred transaction and
        // the document receipt resolves through the retained port's own read. `admit_adoption` is
        // also a read-only live-admission probe; `adopt_with_receipt` keeps the write transaction.
        (
            "mindcore-runtime/src/mind.rs",
            "knowledge_put knowledge_put_carrier knowledge_delete_document knowledge_write_receipt \
             memory_write_receipt document_write_receipt \
             create_record update_record promote_record delete_record write_document \
             write_document_with_receipt adopt_with_receipt admit_adoption",
        ),
        // The Mind profile's one write, approved by the locked task contract: the runtime entry
        // owns the one `BEGIN IMMEDIATE` transaction and the store operation writes the profile
        // row and its primary Subject inside it.
        ("mindcore-runtime/src/minds.rs", "save_profile"),
        ("mindcore-sqlite/src/minds.rs", "save_profile"),
        ("mindcore-runtime/src/scoped_read.rs", "delete write_receipt write_receipt_value"),
        ("mindcore-sqlite/src/cognition.rs", "write_carrier"),
        // The owned connection's own transaction terminus: the lease seam every migrated caller
        // drives. The guard's `commit`/`rollback` are exempt by their own type below.
        ("mindcore-sqlite/src/connection.rs", "commit_transaction"),
        ("mindcore-sqlite/src/derived_views.rs", "write_cache_identity write_cited_shapes write_decision"),
        ("mindcore-sqlite/src/batch.rs", "admit_batch settle_item"),
        (
            "mindcore-sqlite/src/entry.rs",
            "admit_claim_row insert_intent insert_intent_row publish_claim publish_claim_row \
             settle_intent settle_intent_row settle_intent_on settle_intent_with_metadata \
             settle_intent_with_metadata_on",
        ),
        // The scoped put's one boundary, with the caller's guard inside its transaction: the ordinary
        // put is this method with a no-op guard.
        (
            "mindcore-sqlite/src/knowledge.rs",
            "append_cognition document_in_transaction \
             put_scoped_knowledge_entry_guarded served write_carrier_entry write_entry write_entry_in \
             write_served_entry write_document_metadata_row_in fail_document_metadata_write_for",
        ),
        (
            "mindcore-spoke/src/served_knowledge.rs",
            "delete_document put_scoped_knowledge_entry_guarded write_receipt",
        ),
        ("mindcore-sqlite/src/repository.rs", "delete_import_chunks insert_export insert_export_chunk insert_import insert_import_chunk insert_space"),
        ("mindcore-sqlite/src/store.rs", "pool"),
        ("mindcore-sqlite/src/tenants.rs", "commit pool regular_file_leaf"),
        ("mindcore-sqlite/src/vectors.rs", "delete_identity_vectors delete_record_vectors"),
        ("mindcore-knowledge/src/store/batch.rs", "publish_batch"),
        ("mindcore-knowledge/src/store/lineage.rs", "write"),
        ("mindcore-knowledge/src/store/mod.rs", "cas_delete publish_batch_typed publish_batch_typed_sync publish_sync settle_pending"),
        ("mindcore-knowledge/src/store/objects.rs", "record_commit_with_tree write write_document write_document_attributed write_record_document"),
        ("mindcore-knowledge/src/store/publish.rs", "publish"),
        ("mindcore-knowledge/src/store/recovery.rs", "settle settle_pending"),
        ("mindcore-knowledge/src/validator.rs", "validate_write"),
        ("mindcore-spoke/src/content.rs", "delete_record settle_journal update_profile update_record"),
        // The same gate write carrying its replay flag: `write` is this call with the flag dropped.
        ("mindcore-spoke/src/entry/gate.rs", "write write_with_replay"),
        ("mindcore-spoke/src/entry/intent.rs", "admit"),
        // The typed port's one put, answering its replay flag: the trait method is this call with
        // the flag dropped, and the document path is the gate's own boundary.
        ("mindcore-spoke/src/entry/split.rs", "put_document"),
        // The document's metadata row: the one row a published document may gain, written through
        // the shared row writer and touching neither the claim nor the head.
        ("mindcore-spoke/src/entry/review.rs", "write_document_metadata"),
        ("mindcore-binding/src/lib.rs", "mind_knowledge_put mind_knowledge_put_carrier mind_knowledge_delete_document mind_knowledge_write_receipt"),
    ];
    let verbs = [
        "write",
        "insert",
        "put",
        "save",
        "publish",
        "admit",
        "append",
        "update",
        "delete",
        "commit",
        "settle",
        "learn",
        "reinforce",
    ];
    let mut violations = Vec::new();
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&root.join(name).join("src"), &mut files);
        for path in files {
            let relative = path.strip_prefix(root).unwrap().to_str().unwrap();
            let source = fs::read_to_string(&path).unwrap();
            let code = mask_literals(&source);
            let mut tokens = source_tokens(&code);
            // Two empty neighbours keep the last declaration in a five-token window.
            tokens.push(Token {
                text: "",
                name: "",
                at: code.len(),
            });
            tokens.push(Token {
                text: "",
                name: "",
                at: code.len(),
            });
            for window in tokens.windows(5) {
                let texts: Vec<&str> = window.iter().map(|token| token.text).collect();
                let (declaration, at, is_store_type) = match texts.as_slice() {
                    ["pub", "fn", _, ..] => (window[2].name, window[2].at, false),
                    ["pub", "async" | "unsafe" | "const", "fn", _, ..] => {
                        (window[3].name, window[3].at, false)
                    }
                    ["pub", "async" | "const", "unsafe", "fn", _] => {
                        (window[4].name, window[4].at, false)
                    }
                    ["pub", _, "SqlitePool" | "SqliteConnection" | "File", ..] => {
                        (window[1].name, window[1].at, true)
                    }
                    _ => continue,
                };
                if is_store_type {
                    // A field names no transaction: no function allowlist and no guard terminal
                    // exemption reaches it, whatever its name and whatever type holds it.
                    violations.push(format!("{relative}: {declaration}"));
                    continue;
                }
                if !declaration.split('_').any(|part| verbs.contains(&part)) {
                    continue;
                }
                let permitted = allowed.iter().any(|(file, names)| {
                    *file == relative && names.split_whitespace().any(|name| name == declaration)
                }) || sanctioned_guard_terminal(relative, &code, at, declaration);
                if !permitted {
                    violations.push(format!("{relative}: {declaration}"));
                }
            }
            for declaration in code.split("pub ").skip(1) {
                let signature = declaration.split(['{', ';']).next().unwrap();
                let Some((function, result)) = signature.split_once("->") else {
                    continue;
                };
                let function_tokens = source_tokens(function);
                let name = match function_tokens.as_slice() {
                    [function, ..] if function.text == "fn" => function_tokens[1].name,
                    [modifier, function, ..]
                        if modifier.text == "async" && function.text == "fn" =>
                    {
                        function_tokens[2].name
                    }
                    _ => continue,
                };
                if source_tokens(result)
                    .iter()
                    .any(|token| ["SqlitePool", "SqliteConnection", "File"].contains(&token.name))
                    && !allowed.iter().any(|(file, names)| {
                        *file == relative
                            && names
                                .split_whitespace()
                                .any(|allowed_name| allowed_name == name)
                    })
                {
                    violations.push(format!("{relative}: {name}"));
                }
            }
            for declaration in code.split("pub trait ").skip(1) {
                let Some((_, body)) = declaration.split_once('{') else {
                    continue;
                };
                let mut depth = 1;
                let end = body
                    .char_indices()
                    .find_map(|(index, ch)| {
                        match ch {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                        (depth == 0).then_some(index)
                    })
                    .unwrap_or(body.len());
                let tokens = source_tokens(&body[..end]);
                for pair in tokens.windows(2) {
                    let name = pair[1].name;
                    if pair[0].text == "fn"
                        && name.split('_').any(|part| verbs.contains(&part))
                        && !allowed.iter().any(|(file, names)| {
                            *file == relative
                                && names
                                    .split_whitespace()
                                    .any(|allowed_name| allowed_name == name)
                        })
                    {
                        violations.push(format!("{relative}: {name}"));
                    }
                }
            }
        }
    }
    violations
}

#[test]
fn all_kernel_sources_reject_new_write_declarations() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    assert_eq!(unexpected_write_declarations(root), Vec::<String>::new());

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(temp.path().join("mindcore-base/src/other.rs"), "pub async fn publish_secret() {}\npub unsafe fn delete_secret() {}\npub fn database() -> SqlitePool { todo!() }\npub struct Storage { pub file: File }\npub trait Extra { fn write_extra(&self); }").unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        [
            "mindcore-base/src/other.rs: publish_secret",
            "mindcore-base/src/other.rs: delete_secret",
            "mindcore-base/src/other.rs: file",
            "mindcore-base/src/other.rs: database",
            "mindcore-base/src/other.rs: write_extra",
        ]
    );
}

#[test]
fn seeded_violation_is_detected() {
    assert!(
        !unexpected_public_functions("pub async fn forbidden_write() {}", &["write"]).is_empty()
    );
    assert_eq!(
        forbidden("struct ActiveRecallRouter;", &["ActiveRecallRouter"]),
        ["ActiveRecallRouter"]
    );
}

/// A real `impl StrayWriter` nested in one of the guard's own method bodies is still another
/// type: only the innermost `impl` decides, so the outer guard never lends it its exemption.
#[test]
fn a_terminal_nested_in_a_guard_method_is_a_seeded_violation() {
    let source = "impl<'a> TransactionGuard<'a> {\n    pub async fn commit(self) -> Result<(), Error> {}\n\n    fn helper(&self) {\n        impl StrayWriter {\n            pub async fn commit(self) -> Result<(), Error> {}\n        }\n    }\n}\n";
    let guard = source.find("pub async fn commit").unwrap();
    let stray = source.rfind("pub async fn commit").unwrap();
    let relative = "mindcore-sqlite/src/connection.rs";
    assert_eq!(
        enclosing_type(source, guard),
        Some("TransactionGuard"),
        "the guard's own terminal is attributed to it"
    );
    assert_eq!(
        enclosing_type(source, stray),
        Some("StrayWriter"),
        "the method body's nested type wins over the outer guard"
    );
    assert!(sanctioned_guard_terminal(relative, source, guard, "commit"));
    assert!(!sanctioned_guard_terminal(
        relative, source, stray, "commit"
    ));

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(
        temp.path().join("mindcore-sqlite/src/connection.rs"),
        source,
    )
    .unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        ["mindcore-sqlite/src/connection.rs: commit"],
        "only the nested stray terminal is reported"
    );
}

/// A field names no transaction, so no file/name allowlist and no guard exemption reaches it: a
/// `commit_transaction` field is reported even where that name is allowed as a function, and so is
/// a `commit` field inside the guard's own `impl`. Fixtures are source text, because the rule is
/// about the declaration the scan sees.
#[test]
fn a_field_is_rejected_before_any_allowlist() {
    let relative = "mindcore-sqlite/src/connection.rs";
    let lease_seed = "impl ConnectionLease {\n    pub commit_transaction: File,\n}\n";
    let guard_seed = "impl<'a> TransactionGuard<'a> {\n    pub commit: SqliteConnection,\n}\n";
    assert_eq!(
        enclosing_type(guard_seed, guard_seed.find("pub commit").unwrap()),
        Some("TransactionGuard"),
        "the field sits in the guard's own impl"
    );

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    let file = temp.path().join(relative);
    for (seed, reported) in [(lease_seed, "commit_transaction"), (guard_seed, "commit")] {
        fs::write(&file, seed).unwrap();
        assert_eq!(
            unexpected_write_declarations(temp.path()),
            [format!("{relative}: {reported}")],
            "the field is reported: {seed:?}"
        );
    }
}

/// An `impl` that only a literal spells is not an `impl`: the masked scan leaves no block open, so
/// the free terminal after it is reported instead of inheriting a phantom guard exemption.
#[test]
fn a_literal_that_spells_an_impl_is_not_an_impl() {
    let source = "const TEXT: &str = \"impl TransactionGuard {\";\nconst RAW: &str = r#\"impl TransactionGuard { pub async fn commit(self) {} }\"#;\nconst BYTE: &[u8] = b\"impl TransactionGuard {\";\nconst QUOTE: char = '\"';\n// impl TransactionGuard {\n/* impl TransactionGuard { /* nested */ */\npub async fn commit() -> Result<(), Error> { Ok(()) }\n";
    let masked = mask_literals(source);
    let stray = masked.find("pub async fn commit").unwrap();
    assert_eq!(masked.len(), source.len(), "masking keeps every offset");
    assert_eq!(
        masked.matches('\n').count(),
        source.matches('\n').count(),
        "masking keeps every line"
    );
    assert!(
        masked.contains("const TEXT: &str ="),
        "declarations outside the literals survive"
    );
    assert_eq!(
        mask_literals("fn f<'a>(x: &'a str) -> &'a str { \"lit\" }"),
        "fn f<'a>(x: &'a str) -> &'a str {       }",
        "a lifetime is not a character literal"
    );
    assert_eq!(
        enclosing_type(&masked, stray),
        None,
        "no literal opens an impl block"
    );

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(
        temp.path().join("mindcore-sqlite/src/connection.rs"),
        source,
    )
    .unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        ["mindcore-sqlite/src/connection.rs: commit"],
        "the free terminal is reported"
    );
}

/// A raw identifier is code and keeps its bytes: one token, whose logical name is what it declares
/// (`r#impl` declares `impl`), so no keyword appears to the scan. The free terminal after it is
/// still reported.
#[test]
fn a_raw_identifier_is_not_a_raw_string() {
    let source = "fn shadow(r#impl: usize) -> usize {\n    r#impl\n}\n\npub async fn commit() -> Result<(), Error> { Ok(()) }\n";
    let masked = mask_literals(source);
    assert_eq!(masked, source, "masking keeps a raw identifier's bytes");
    assert_eq!(masked.len(), source.len(), "masking keeps every offset");

    let tokens = source_tokens(&masked);
    let raw: Vec<&Token<'_>> = tokens
        .iter()
        .filter(|token| token.text == "r#impl")
        .collect();
    assert_eq!(raw.len(), 2, "each spelling is one token");
    assert_eq!(raw[0].name, "impl", "its logical name is what it declares");
    assert!(
        tokens.iter().all(|token| token.text != "impl"),
        "no token is the keyword"
    );
    let stray = masked.find("pub async fn commit").unwrap();
    assert_eq!(enclosing_type(&masked, stray), None, "no block was opened");

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(
        temp.path().join("mindcore-sqlite/src/connection.rs"),
        source,
    )
    .unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        ["mindcore-sqlite/src/connection.rs: commit"],
        "the free terminal is reported"
    );
}

/// A raw lifetime keeps its bytes and stays one non-keyword token, so the scan reaches the source
/// and reports the free terminal rather than a phantom `impl` block.
#[test]
fn a_raw_lifetime_is_one_token() {
    let source = "fn borrow<'r#impl>(value: &'r#impl str) -> &'r#impl str {\n    value\n}\n\npub async fn commit() -> Result<(), Error> { Ok(()) }\n";
    assert_eq!(
        mask_literals("fn f<'r#a>(x: &'r#a str) -> &'r#a str { \"lit\" }"),
        "fn f<'r#a>(x: &'r#a str) -> &'r#a str {       }",
        "a raw lifetime is code and stays verbatim"
    );
    let masked = mask_literals(source);
    assert_eq!(masked, source, "masking keeps a raw lifetime's bytes");
    let tokens = source_tokens(&masked);
    assert_eq!(
        tokens
            .iter()
            .filter(|token| token.name == "'r#impl")
            .count(),
        3,
        "each raw lifetime is one token"
    );
    assert!(
        tokens.iter().all(|token| token.text != "impl"),
        "the lifetime's keyword suffix is never a token"
    );

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(
        temp.path().join("mindcore-sqlite/src/connection.rs"),
        source,
    )
    .unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        ["mindcore-sqlite/src/connection.rs: commit"],
        "the free terminal is reported, and no lifetime opened a block"
    );
}

/// A raw identifier declares its logical name: `r#commit` is the guard's own terminal, and
/// `r#commit_transaction` is the lease's allowed terminus. A name allowlist or a guard exemption
/// therefore matches them, while a different type's raw terminal would not.
#[test]
fn a_raw_terminal_keeps_its_logical_name() {
    let source = "impl<'a> TransactionGuard<'a> {\n    pub async fn r#commit(self) -> Result<(), Error> {}\n}\n\nimpl ConnectionLease {\n    pub fn r#commit_transaction(&self) -> Result<(), Error> {}\n}\n";
    let masked = mask_literals(source);
    assert_eq!(masked, source, "masking keeps raw identifiers' bytes");
    let tokens = source_tokens(&masked);
    let names: Vec<&str> = tokens.iter().map(|token| token.name).collect();
    assert!(names.contains(&"commit"), "the guard's terminal's name");
    assert!(
        names.contains(&"commit_transaction"),
        "the lease's terminus's name"
    );

    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(
        temp.path().join("mindcore-sqlite/src/connection.rs"),
        source,
    )
    .unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        Vec::<String>::new(),
        "both are the declarations their logical names say"
    );
}

/// A trait method's raw identifier declares its logical name, so `fn r#commit` is still a write
/// declaration the scan reports.
#[test]
fn a_raw_trait_terminal_is_a_write_declaration() {
    let source = "pub trait Guarded {\n    fn r#commit(&self);\n}\n";
    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(
        temp.path().join("mindcore-sqlite/src/connection.rs"),
        source,
    )
    .unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        ["mindcore-sqlite/src/connection.rs: commit"],
        "the trait method is reported under its logical name"
    );
}

/// A store-typed return is matched against the logical name: `pub fn r#pool(…) -> SqlitePool` in
/// `store.rs` is the allowlisted `pool`, so the return-type scan does not report it.
#[test]
fn a_raw_allowed_store_function_is_not_a_violation() {
    let source = "impl MindStore {\n    pub fn r#pool(&self) -> SqlitePool {\n        self.pool.clone()\n    }\n}\n";
    let temp = tempfile::tempdir().unwrap();
    for name in CRATES {
        fs::create_dir_all(temp.path().join(name).join("src")).unwrap();
    }
    fs::write(temp.path().join("mindcore-sqlite/src/store.rs"), source).unwrap();
    assert_eq!(
        unexpected_write_declarations(temp.path()),
        Vec::<String>::new(),
        "the allowlist matches the function's logical name"
    );
}

#[test]
fn kernel_identifiers_and_phase_1a_exclusions() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let banned = [
        "work_order",
        "workorder",
        "workorder_id",
        "MERGED_ACCEPTED",
        "HUMAN_ACCEPTED",
        "ACCEPTANCE_REVOKED",
        "ROLLED_BACK",
        "acceptance_settlement_id",
        "WAITING_HUMAN",
        "OUTCOME_UNKNOWN",
        "state_pin",
        "action_guard",
        "terminal_ledger",
        "PreExecutionGuard",
        "egress_policy",
        "QuarantinedRestore",
        "external_forgetting_list",
        // The active-recall router landed after the Stage 1 gate (M29): the
        // trait, `route_recall` and its request type are served now.
        "dual_speed",
        "trajectory_sink",
        "linked_evidence",
        "CognitiveMod",
        "DistillationMod",
        "LearningRuleMod",
        "mod_state",
        "egress_rev",
        "DeltaSensor",
        // The layer vocabulary is S6's authorized scope (`2026-11-27-layered-knowledge-retrieval.md`,
        // delivered by M19): L0 cards, L1 outlines, hydration handles, container views and the
        // admitted read set are served now. The collection-qualified read stays S8 work.
        "CollectionQualifiedRead",
        "EgressPolicy",
        "QuarantineRestore",
        "CompositeWatermarkCache",
        "ExternalForgettingList",
        "LongContextEngine",
        "BatchFallback",
        "ShadowBus",
        "SoftProcedure",
        "ModLoader",
        "SemanticConflictDetector",
        "MultiRoundRework",
        "HostProfile",
        "ShortIdCodec",
        "DecisionValidator",
        "LinkedEvidenceResolver",
        "ReverseEdge",
        "DualSpeedTrigger",
        "RoutingTrajectorySink",
        "ActionOrientedRenderer",
        "RouterModelSelection",
        "RouterBenchmark",
    ];
    // Seeded: only the sanctioned accounting lines are exempt, in that one file. The same term on
    // another line of that file, or in another file, stays a violation.
    let connection = Path::new("mindcore-sqlite/src/connection.rs");
    assert!(retired_settlement_terms(
        connection,
        "let rolled_back = catch_unwind(AssertUnwindSafe(|| {\n\
         if !matches!(rolled_back, Ok(Ok(()))) {",
        &banned
    )
    .is_empty());
    assert_eq!(
        retired_settlement_terms(connection, "let settled = ROLLED_BACK;", &banned),
        ["ROLLED_BACK"],
        "that file may not name the retired term outside the sanctioned lines"
    );
    assert_eq!(
        retired_settlement_terms(
            Path::new("mindcore-base/src/other.rs"),
            "let rolled_back = catch_unwind(AssertUnwindSafe(|| {",
            &banned
        ),
        ["rolled_back"],
        "the sanctioned spelling outside that file is a violation"
    );
    for name in CRATES {
        let mut files = Vec::new();
        rust_files(&root.join(name).join("src"), &mut files);
        for path in files {
            let source = fs::read_to_string(&path).unwrap();
            let violations = retired_settlement_terms(&path, &source, &banned);
            assert!(violations.is_empty(), "{}: {violations:?}", path.display());
            let code = source
                .lines()
                .map(|line| line.split("//").next().unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            let tokens: Vec<_> = identifiers(&code).collect();
            for pair in tokens.windows(2) {
                let normalized = pair[1].to_ascii_lowercase().replace('_', "");
                assert!(
                    pair[0] != "fn"
                        || !(normalized.starts_with("learn") || normalized.contains("reinforce")),
                    "{}: {}",
                    path.display(),
                    pair[1]
                );
            }
            for token in tokens {
                let normalized = token.to_ascii_lowercase().replace('_', "");
                assert!(
                    !(normalized.contains("frame") && normalized.contains("cache"))
                        && !(normalized.contains("watermark") && normalized.contains("cache")),
                    "{}: {token}",
                    path.display()
                );
            }
            if ["mindcore-spoke", "mindcore-binding", "mindcore-daemon"].contains(name) {
                // Wire feature names ride in string literals; the guard bans code identifiers, not
                // the manifest's declared capability spelling.
                let without_strings: String = {
                    let mut out = String::with_capacity(code.len());
                    let mut in_string = false;
                    let mut escaped = false;
                    for character in code.chars() {
                        if in_string {
                            if escaped {
                                escaped = false;
                            } else if character == '\\' {
                                escaped = true;
                            } else if character == '"' {
                                in_string = false;
                            }
                        } else if character == '"' {
                            in_string = true;
                        } else {
                            out.push(character);
                        }
                    }
                    out
                };
                let violations = forbidden(
                    &without_strings,
                    &["MindFrame", "FrameRequest", "assemble_mind_frame"],
                );
                assert!(violations.is_empty(), "{}: {violations:?}", path.display());
            }
        }
    }
}

#[test]
fn workflow_signature_has_one_mod_and_no_capability_bundle() {
    let source = include_str!("../../mindcore-spi/src/lib.rs");
    let signature = source
        .split("async fn assemble_mind_frame(")
        .nth(1)
        .unwrap()
        .split(';')
        .next()
        .unwrap();
    let mods: Vec<_> = identifiers(signature)
        .filter(|name| name.ends_with("Mod"))
        .collect();
    assert_eq!(mods, ["RetrievalMod"]);
    assert!(!identifiers(signature).any(|name| name == "MindCapabilities"));
}

#[test]
fn ranking_does_not_read_outcomes() {
    let workflows = include_str!("../../mindcore-spi/src/workflows.rs");
    let ranking = workflows
        .split("async fn rank(")
        .nth(1)
        .unwrap()
        .split("#[cfg(test)]")
        .next()
        .unwrap();
    let frame = include_str!("../../mindcore-spi/src/frame.rs");
    for source in [ranking, frame] {
        assert!(!identifiers(source).any(|name| name.to_ascii_lowercase().contains("outcome")));
    }
}

#[test]
fn four_write_boundaries_are_present() {
    let modules: &[(&str, &str, &[&str])] = &[
        (
            "documents",
            include_str!("../src/entry/gate.rs"),
            &[
                "write",
                // The same write carrying whether this call replayed the stored receipt; `write`
                // drops the flag and crosses the same one boundary.
                "write_with_replay",
                // The fence's remaining window is a pure computation over the handle's budget: no
                // store, no transaction, `doc(hidden)` for the fence-window regressions.
                "remaining_fence_window",
                // The interruption seam arms one in-process fault; it writes nothing and exists
                // only in a build that opts into the gate's test seams.
                "skip_step_eight_for",
            ],
        ),
        (
            "memory",
            include_str!("../src/content.rs"),
            &[
                "capture",
                "capture_with_replay",
                "list_candidates",
                "get_candidate",
                "review_candidate",
                "dismiss_candidate",
                "create_record",
                "get_record",
                "list_records",
                "update_record",
                "promote_record",
                "delete_record",
                "recall",
                "get_profile",
                "update_profile",
                "get_receipt",
                "settle_journal",
            ],
        ),
        (
            "knowledge and cognition",
            include_str!("../../mindcore-sqlite/src/knowledge.rs"),
            &[
                "bind_caller",
                "bound_caller",
                "bound_tenant",
                "principal_tenant",
                "validate_admission_scope",
                "new",
                "scope",
                "list_entries",
                "get_entry_at_revision",
                "supersede_entry",
                "write_carrier_entry",
                "revoke_entry",
                "prune_history",
                "get_entry_including_superseded",
                "resolve_adoption_anchor",
                "list_entries_in",
                "knowledge",
                "read_entry",
                "retirement_successors_of",
                "load_retirement_entry",
                "prune_entry_history",
                "read_entry_at_revision",
                "read_carrier_header",
                "write_entry",
                // The same row writer on a connection already inside its transaction: I2 writes
                // the declaration's metadata row with the receipt, and crosses no new boundary.
                "write_entry_in",
                // I2's metadata row itself: create-or-fill on the same transaction, and the
                // test-only failure arm. Neither opens a boundary the receipt does not already
                // hold.
                "write_document_metadata_row_in",
                "fail_document_metadata_write_for",
                "write_served_entry",
                "put_scoped_knowledge_entry_guarded",
                "document_in_transaction",
                "served",
                "append_cognition",
                // The S6 admitted read set: the served read's candidate boundary and the frame
                // release checkpoint derive these on one transaction.
                "admitted_collections_in",
                "candidate_versions_in",
                "candidate_versions_in_container",
                "disclosed_head_in",
                // Streams live document metadata in the caller's transaction, counting only disclosed rows.
                "document_count_in",
                // The batched form of the same disclosed read: one statement over the requested
                // ids, writing nothing and revealing only the ids the caller's disclosure admits.
                "disclosed_entries_in",
                // M23 wp1 cold-path admission helper.
                "history_document_admitted_in",
                // The page continues the admitted-set read: it decodes the same live/non-`spec`
                // rows the caller's disclosure covers and writes nothing.
                "knowledge_entry_page",
                // The recall's two-phase read: the pin folds the admitted sequence's snapshot
                // digest and retains nothing; the release streams that sequence into the pack's
                // remaining bytes inside the caller's release transaction. Both decode the same
                // live/non-`spec` admitted rows and write nothing themselves.
                "knowledge_pin",
                "knowledge_release",
            ],
        ),
        (
            "workflows",
            include_str!("../../mindcore-spi/src/workflows.rs"),
            &[
                "new",
                "with_frame_session",
                "retire_identity",
                "recall_context",
                // The bounded-plan entry point the facade and the nshm call: the same read as
                // `recall_context`, with the caller's page size and opaque cursor.
                "recall_context_with_plan",
                "absorb",
                // The raw-body variant of `absorb`: a caller that already rendered the capture
                // body keeps the same receipt identity and crosses no new boundary.
                "absorb_with_body",
                // The same run answering the capture receipt it holds: the receipt its own
                // transaction read, never a post-write lookup, so it crosses no boundary either.
                "absorb_with_body_and_receipt",
                "deliberate",
                "route_recall",
                "page_fact",
                "snapshot_fact",
                // The Knowledge pack rule the release mirrors: whole entries only, in sequence
                // order, one token per serialized byte. A pure function over its arguments.
                "pack_knowledge",
            ],
        ),
    ];
    for (name, source, allowed) in modules {
        let unexpected = unexpected_public_functions(source, allowed);
        assert!(unexpected.is_empty(), "{name}: {unexpected:?}");
    }
}
