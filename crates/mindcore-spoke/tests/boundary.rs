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

fn identifiers(source: &str) -> impl Iterator<Item = &str> {
    source
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .filter(|token| !token.is_empty())
}

/// Every identifier beside the byte offset it starts at, so a declaration can be traced to the
/// `impl` block that holds it.
fn located_identifiers(source: &str) -> Vec<(&str, usize)> {
    let mut located = Vec::new();
    let mut start = None;
    for (index, character) in source.char_indices() {
        if character.is_ascii_alphanumeric() || character == '_' {
            start.get_or_insert(index);
        } else if let Some(from) = start.take() {
            located.push((&source[from..index], from));
        }
    }
    if let Some(from) = start {
        located.push((&source[from..], from));
    }
    located
}

/// The type of the innermost `impl` block that encloses the declaration at `offset`.
///
/// Tracked through brace depth, so an `impl` nested in a `mod` counts and one that merely shares a
/// line range with a declaration never does.
fn enclosing_type(code: &str, offset: usize) -> Option<&str> {
    // The type of each open block: `Some` for an `impl` block, `None` for anything else.
    let mut blocks: Vec<Option<&str>> = Vec::new();
    let mut header = None;
    let mut token = None;
    for (index, character) in code[..offset].char_indices() {
        if character.is_ascii_alphanumeric() || character == '_' {
            token.get_or_insert(index);
            continue;
        }
        if let Some(from) = token.take() {
            if &code[from..index] == "impl" {
                header = Some(from + "impl".len());
            }
        }
        match character {
            '{' => blocks.push(header.take().and_then(|from| impl_type(&code[from..index]))),
            '}' => {
                blocks.pop();
            }
            ';' => header = None,
            _ => {}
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
    target
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .find(|token| token.starts_with(|c: char| c.is_ascii_uppercase()))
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
/// `rollback` *functions* in `impl TransactionGuard` are exempt. A same-named declaration on any
/// other type — the same file included — stays a violation, and so does any field, whatever type
/// it sits in.
fn sanctioned_guard_terminal(
    relative: &str,
    code: &str,
    offset: usize,
    declaration: &str,
    is_function: bool,
) -> bool {
    is_function
        && relative.ends_with("mindcore-sqlite/src/connection.rs")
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
        // batch item and delegates to `entry::batch::document`, opening no store or transaction.
        (
            "mindcore-runtime/src/mind.rs",
            "knowledge_put knowledge_put_carrier knowledge_delete_document knowledge_write_receipt \
             create_record update_record promote_record delete_record write_document",
        ),
        ("mindcore-runtime/src/scoped_read.rs", "delete write_receipt write_receipt_value"),
        ("mindcore-sqlite/src/cognition.rs", "write_carrier"),
        // The owned connection's own transaction terminus: the lease seam every migrated caller
        // drives. The guard's `commit`/`rollback` are exempt by their own type below.
        ("mindcore-sqlite/src/connection.rs", "commit_transaction"),
        ("mindcore-sqlite/src/derived_views.rs", "write_cache_identity write_cited_shapes write_decision"),
        ("mindcore-sqlite/src/batch.rs", "admit_batch settle_item"),
        ("mindcore-sqlite/src/entry.rs", "admit_claim_row insert_intent insert_intent_row publish_claim publish_claim_row settle_intent settle_intent_row settle_intent_on"),
        // The scoped put's one boundary, with the caller's guard inside its transaction: the ordinary
        // put is this method with a no-op guard.
        (
            "mindcore-sqlite/src/knowledge.rs",
            "append_cognition document_in_transaction put_scoped_knowledge_entry_guarded served write_carrier_entry write_entry write_served_entry",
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
        ("mindcore-spoke/src/entry/gate.rs", "write"),
        ("mindcore-spoke/src/entry/intent.rs", "admit"),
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
            let code = source
                .lines()
                .map(|line| line.split("//").next().unwrap())
                .collect::<Vec<_>>()
                .join("\n");
            let mut located = located_identifiers(&code);
            // Two empty neighbours keep the last declaration in a five-token window.
            located.push(("", code.len()));
            located.push(("", code.len()));
            for window in located.windows(5) {
                let tokens: Vec<&str> = window.iter().map(|(token, _)| *token).collect();
                let (declaration, at, is_store_type) = match tokens.as_slice() {
                    ["pub", "fn", name, ..] => (*name, window[2].1, false),
                    ["pub", "async" | "unsafe" | "const", "fn", name, ..] => {
                        (*name, window[3].1, false)
                    }
                    ["pub", "async" | "const", "unsafe", "fn", name] => (*name, window[4].1, false),
                    ["pub", name, "SqlitePool" | "SqliteConnection" | "File", ..] => {
                        (*name, window[1].1, true)
                    }
                    _ => continue,
                };
                if !is_store_type && !declaration.split('_').any(|part| verbs.contains(&part)) {
                    continue;
                }
                if !allowed.iter().any(|(file, names)| {
                    *file == relative && names.split_whitespace().any(|name| name == declaration)
                }) && !sanctioned_guard_terminal(
                    relative,
                    &code,
                    at,
                    declaration,
                    !is_store_type,
                ) {
                    violations.push(format!("{relative}: {declaration}"));
                }
            }
            for declaration in code.split("pub ").skip(1) {
                let signature = declaration.split(['{', ';']).next().unwrap();
                let Some((function, result)) = signature.split_once("->") else {
                    continue;
                };
                let function_tokens: Vec<_> = identifiers(function).collect();
                let name = match function_tokens.as_slice() {
                    ["fn", name, ..] | ["async", "fn", name, ..] => *name,
                    _ => continue,
                };
                if identifiers(result)
                    .any(|token| ["SqlitePool", "SqliteConnection", "File"].contains(&token))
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
                let tokens: Vec<_> = identifiers(&body[..end]).collect();
                for pair in tokens.windows(2) {
                    let name = pair[1];
                    if pair[0] == "fn"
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

/// The exemption follows the innermost `impl`, so a stray type nested beside the guard in one
/// module is still a write declaration while the guard's own terminal stays exempt.
#[test]
fn a_nested_terminal_outside_the_guard_is_a_seeded_violation() {
    let source = "mod nested {\n    impl<'a> TransactionGuard<'a> {\n        \
                  pub async fn commit(self) -> Result<(), Error> {}\n    }\n\n    \
                  impl StrayWriter {\n        pub async fn commit(self) -> Result<(), Error> {}\n    }\n}\n";
    let guard = source.find("pub async fn commit").unwrap();
    let stray = source.rfind("pub async fn commit").unwrap();
    let relative = "mindcore-sqlite/src/connection.rs";
    assert_eq!(
        enclosing_type(source, guard),
        Some("TransactionGuard"),
        "the guard's own nested terminal is attributed to it"
    );
    assert_eq!(
        enclosing_type(source, stray),
        Some("StrayWriter"),
        "the nested stray terminal is attributed to its own type"
    );
    assert!(sanctioned_guard_terminal(
        relative, source, guard, "commit", true
    ));
    assert!(!sanctioned_guard_terminal(
        relative, source, stray, "commit", true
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
        "only the stray terminal is reported"
    );
}

/// A field is never a transaction terminal, wherever it sits: a `commit` field that the store-type
/// scan finds inside `impl TransactionGuard` is still a violation. The fixture is source text, not
/// a compiling impl, because the rule is about the declaration the scan sees.
#[test]
fn a_field_named_like_the_terminal_is_never_exempt() {
    let source = "impl<'a> TransactionGuard<'a> {\n    pub commit: SqliteConnection,\n}\n";
    let field = source.find("pub commit").unwrap();
    let relative = "mindcore-sqlite/src/connection.rs";
    assert_eq!(
        enclosing_type(source, field),
        Some("TransactionGuard"),
        "the field sits in the guard's own impl"
    );
    assert!(
        !sanctioned_guard_terminal(relative, source, field, "commit", false),
        "a field is never the guard's terminal"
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
        "the field is reported"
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
                // The fence's remaining window is a pure computation over the handle's budget: no
                // store, no transaction, `doc(hidden)` for the fence-window regressions.
                "remaining_fence_window",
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
                // M23 wp1 cold-path admission helper.
                "history_document_admitted_in",
                // The page continues the admitted-set read: it decodes the same live/non-`spec`
                // rows the caller's disclosure covers and writes nothing.
                "knowledge_entry_page",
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
                "absorb",
                // The raw-body variant of `absorb`: a caller that already rendered the capture
                // body keeps the same receipt identity and crosses no new boundary.
                "absorb_with_body",
                "deliberate",
                "route_recall",
                "page_fact",
                "snapshot_fact",
            ],
        ),
    ];
    for (name, source, allowed) in modules {
        let unexpected = unexpected_public_functions(source, allowed);
        assert!(unexpected.is_empty(), "{name}: {unexpected:?}");
    }
}
