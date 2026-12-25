//! Write-gate validator fixtures: one refusal per rule, the acceptance cases,
//! and the nine classification-table cases.

use mindcore_runtime::knowledge::compiler;
use mindcore_runtime::knowledge::lineage::{
    AcceptedLineage, AcceptedWrite, IdHistory, LineageManifest, ManifestEntry, NamedDocument,
    ParentCompilation, SectionEvent, SplitTarget, Successor, ValidatedEntry, Validation,
    WriteCandidate,
};
use mindcore_runtime::knowledge::validator::{
    classify, validate_write, LINEAGE_FROM_NOT_OLD_ONLY, LINEAGE_ID_REUSED,
    LINEAGE_MOVE_FINGERPRINT, LINEAGE_OPERATION_ID_INVALID, LINEAGE_SECTION_NAMED_TWICE,
    LINEAGE_SPLIT_OUT_OF_BOUNDS, LINEAGE_TARGET_NOT_NEW_ONLY, LINEAGE_TARGET_UNNAMED_DOCUMENT,
    PATH_ENTRY_ID_MISMATCH, PATH_MISMATCH,
};
use mindcore_spi::knowledge::{Compilation, DocumentRef, DocumentVersion};

fn document() -> DocumentRef {
    DocumentRef {
        collection: "mind:test".to_string(),
        entry_id: "test-doc".to_string(),
    }
}

fn other_document() -> DocumentRef {
    DocumentRef {
        collection: "mind:test".to_string(),
        entry_id: "other-doc".to_string(),
    }
}

/// One section of a test document: `{id, heading, level, body}`.
type SectionSpec<'a> = (&'a str, &'a str, u8, &'a str);

/// A well-formed canonical document at `path` with the given sections, in
/// order. Every body is one plain paragraph, so two sections with the same
/// body bytes share a fingerprint whatever their heading, level or position.
fn bytes(path: &str, sections: &[SectionSpec<'_>]) -> Vec<u8> {
    let mut out =
        format!("---\ncanonical_path: {path}\nsummary: Test document\n---\n\n# Test Document\n\n");
    for (id, heading, level, body) in sections {
        out.push_str(&format!(
            "{} {heading} {{#{id} kind=note}}\n\n{body}\n\n",
            "#".repeat(usize::from(*level))
        ));
    }
    out.into_bytes()
}

fn compiled(path: &str, sections: &[SectionSpec<'_>]) -> Compilation {
    let compilation = compiler::compile(&bytes(path, sections));
    assert_eq!(
        compilation.violations,
        Vec::new(),
        "test documents must compile clean"
    );
    compilation
}

const PATH: &str = "docs/test-doc";
const OTHER_PATH: &str = "docs/other-doc";

fn parent(version: u64, sections: &[SectionSpec<'_>]) -> ParentCompilation {
    ParentCompilation {
        version: DocumentVersion {
            document: document(),
            version,
        },
        compilation: compiled(PATH, sections),
    }
}

fn other_parent(version: u64, sections: &[SectionSpec<'_>]) -> ParentCompilation {
    ParentCompilation {
        version: DocumentVersion {
            document: other_document(),
            version,
        },
        compilation: compiled(OTHER_PATH, sections),
    }
}

struct Fixture<'a> {
    expected_path: Option<&'a str>,
    parent: Option<&'a ParentCompilation>,
    manifest: Option<&'a LineageManifest>,
    /// Additional documents the operation names beyond the write's own, each
    /// with its own parent compilation (when it exists) and candidate
    /// compilation.
    others: Vec<(DocumentRef, Option<ParentCompilation>, Compilation)>,
    id_history: IdHistory,
}

impl Default for Fixture<'_> {
    fn default() -> Self {
        Fixture {
            expected_path: None,
            parent: None,
            manifest: None,
            others: Vec::new(),
            id_history: IdHistory {
                carried: Vec::new(),
                targeted: Vec::new(),
            },
        }
    }
}

fn validate<'a>(compilation: &'a Compilation, fixture: &'a Fixture<'a>) -> Validation {
    let document = document();
    let mut named = vec![NamedDocument {
        document: &document,
        parent: fixture.parent,
        candidate: compilation,
    }];
    for (other_document, other_parent, other_candidate) in &fixture.others {
        named.push(NamedDocument {
            document: other_document,
            parent: other_parent.as_ref(),
            candidate: other_candidate,
        });
    }
    validate_write(&WriteCandidate {
        document: &document,
        expected_path: fixture.expected_path,
        compilation,
        parent: fixture.parent,
        manifest: fixture.manifest,
        named_documents: &named,
        id_history: &fixture.id_history,
    })
}

fn manifest_of(entries: Vec<ManifestEntry>) -> LineageManifest {
    LineageManifest {
        operation_id: "op-1".to_string(),
        entries,
    }
}

fn rules(validation: &Validation) -> Vec<&'static str> {
    validation
        .violations
        .iter()
        .map(|violation| violation.rule)
        .chain(validation.lineage.iter().map(|violation| violation.rule))
        .collect()
}

fn fingerprint(compilation: &Compilation, id: &str) -> String {
    compilation
        .sections
        .iter()
        .find(|section| section.id == id)
        .unwrap_or_else(|| panic!("{id} compiled"))
        .fingerprint
        .clone()
}

const ALPHA: SectionSpec = ("alpha", "Alpha", 2, "Body of alpha.");
const BETA: SectionSpec = ("beta", "Beta", 2, "Body of beta.");

// ---------------------------------------------------------------------------
// Candidate-anchored rules
// ---------------------------------------------------------------------------

#[test]
fn lineage_id_reused_refuses_a_carried_id() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[ALPHA, ("gamma", "Gamma", 2, "Body of gamma.")]);
    let mut fixture = Fixture {
        parent: Some(&parent),
        ..Fixture::default()
    };
    fixture.id_history.carried = vec!["gamma".to_string()];
    let validation = validate(&compilation, &fixture);
    let gamma = compilation
        .sections
        .iter()
        .find(|section| section.id == "gamma")
        .expect("gamma compiled");
    assert_eq!(rules(&validation), vec![LINEAGE_ID_REUSED]);
    // The span is the id token itself, the bytes that equal `Section.id`.
    assert_eq!(validation.violations[0].span, gamma.id_span);
    assert!(validation.accepted.is_none());

    // The `targeted` half refuses the same way.
    fixture.id_history.carried = Vec::new();
    fixture.id_history.targeted = vec!["gamma".to_string()];
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_ID_REUSED]);

    // An id the parent still carries is never reuse.
    fixture.id_history.carried = vec!["alpha".to_string()];
    fixture.id_history.targeted = Vec::new();
    let validation = validate(&compilation, &fixture);
    assert!(validation.violations.is_empty());
}

#[test]
fn path_entry_id_mismatch_refuses_a_foreign_tail() {
    // The candidate document is `other-doc`, but the canonical path ends in
    // `test-doc`.
    let compilation = compiled(PATH, &[ALPHA]);
    let document = other_document();
    let fixture = Fixture::default();
    let named = [NamedDocument {
        document: &document,
        parent: None,
        candidate: &compilation,
    }];
    let validation = validate_write(&WriteCandidate {
        document: &document,
        expected_path: None,
        compilation: &compilation,
        parent: None,
        manifest: None,
        named_documents: &named,
        id_history: &fixture.id_history,
    });
    assert_eq!(rules(&validation), vec![PATH_ENTRY_ID_MISMATCH]);
    // The span is the canonical_path value range.
    let metadata = compilation.metadata.as_ref().expect("metadata card");
    assert_eq!(validation.violations[0].span, metadata.canonical_path_span);
    assert!(validation.accepted.is_none());
}

#[test]
fn path_mismatch_compares_tenant_relative_paths() {
    let compilation = compiled(PATH, &[ALPHA]);
    let metadata = compilation.metadata.as_ref().expect("metadata card");

    // A genuinely different tenant-relative path refuses at the value range.
    let fixture = Fixture {
        expected_path: Some("docs/other-place"),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![PATH_MISMATCH]);
    assert_eq!(validation.violations[0].span, metadata.canonical_path_span);

    // The tenant-relative path equal to the declared canonical path passes.
    let fixture = Fixture {
        expected_path: Some(PATH),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert!(validation.violations.is_empty());
}

// ---------------------------------------------------------------------------
// Manifest-anchored rules
// ---------------------------------------------------------------------------

#[test]
fn lineage_operation_id_invalid_refuses_bad_ids() {
    for bad in ["", "op id", "-op", "op/id", &"x".repeat(65)] {
        let mut manifest = manifest_of(vec![]);
        manifest.operation_id = bad.to_string();
        let compilation = compiled(PATH, &[ALPHA]);
        let fixture = Fixture {
            manifest: Some(&manifest),
            ..Fixture::default()
        };
        let validation = validate(&compilation, &fixture);
        assert_eq!(
            rules(&validation),
            vec![LINEAGE_OPERATION_ID_INVALID],
            "operation id {bad:?} must be refused"
        );
        assert_eq!(validation.lineage[0].entry, None);
    }
    // The longest legal id passes.
    let mut manifest = manifest_of(vec![]);
    manifest.operation_id = "x".repeat(64);
    let compilation = compiled(PATH, &[ALPHA]);
    let fixture = Fixture {
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    assert!(validate(&compilation, &fixture).lineage.is_empty());
}

#[test]
fn lineage_from_not_old_only_refuses_missing_or_retained_from() {
    // `from` absent from the parent.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let manifest = manifest_of(vec![ManifestEntry::Rename {
        from: "beta".to_string(),
        to: "gamma".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_FROM_NOT_OLD_ONLY]);
    assert_eq!(validation.lineage[0].entry, Some(0));

    // `from` still present in the candidate.
    let compilation = compiled(PATH, &[ALPHA, ("gamma", "Gamma", 2, "Body of gamma.")]);
    let manifest = manifest_of(vec![ManifestEntry::Rename {
        from: "alpha".to_string(),
        to: "gamma".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_FROM_NOT_OLD_ONLY]);
}

#[test]
fn lineage_target_not_new_only_refuses_old_or_missing_targets() {
    let parent = parent(1, &[ALPHA, BETA]);
    // Target `beta` is present in the parent, so it is not new-only.
    let compilation = compiled(PATH, &[BETA]);
    let manifest = manifest_of(vec![ManifestEntry::Rename {
        from: "alpha".to_string(),
        to: "beta".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_TARGET_NOT_NEW_ONLY]);

    // Target absent from the candidate entirely.
    let compilation = compiled(PATH, &[]);
    let manifest = manifest_of(vec![ManifestEntry::Rename {
        from: "alpha".to_string(),
        to: "gamma".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_TARGET_NOT_NEW_ONLY]);
}

#[test]
fn lineage_target_not_new_only_checks_the_targets_own_document() {
    // A cross-document move validates against the target document's own
    // pair: `gamma` absent from the target's candidate refuses, `gamma`
    // present in the target's parent refuses, and a fresh target passes.
    let parent = parent(1, &[ALPHA]);
    let regression_candidate = compiled(PATH, &[BETA, ("gamma", "Gamma", 2, "Body of alpha.")]);
    let source_candidate = compiled(PATH, &[BETA]);
    let from_fingerprint = fingerprint(&parent.compilation, "alpha");

    // Target document B's candidate does not carry `gamma` — while the
    // source document itself carries it with a body equal to alpha's, so an
    // implementation that fell back to the source's pair would see a
    // new-only target and wrongly accept.
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: other_document(),
        to: "gamma".to_string(),
        to_fingerprint: from_fingerprint.clone(),
    }]);
    let other_candidate = compiled(OTHER_PATH, &[BETA]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        others: vec![(other_document(), None, other_candidate)],
        ..Fixture::default()
    };
    let validation = validate(&regression_candidate, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_TARGET_NOT_NEW_ONLY]);

    // Target document B's parent already carried `gamma`.
    let other_parent = other_parent(3, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let other_candidate = compiled(OTHER_PATH, &[BETA, ("gamma", "Gamma", 2, "Body of gamma.")]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        others: vec![(other_document(), Some(other_parent), other_candidate)],
        ..Fixture::default()
    };
    let validation = validate(&source_candidate, &fixture);
    assert!(rules(&validation).contains(&LINEAGE_TARGET_NOT_NEW_ONLY));

    // B freshly carries `gamma` with a body equal to alpha's: the move is
    // valid end to end.
    let other_candidate = compiled(OTHER_PATH, &[BETA, ("gamma", "Gamma", 2, "Body of alpha.")]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        others: vec![(other_document(), None, other_candidate)],
        ..Fixture::default()
    };
    let validation = validate(&source_candidate, &fixture);
    assert_eq!(rules(&validation), Vec::<&str>::new());
    assert!(validation.accepted.is_some());
}

#[test]
fn lineage_section_named_twice_refuses_repeated_ids() {
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let manifest = manifest_of(vec![
        ManifestEntry::Rename {
            from: "alpha".to_string(),
            to: "gamma".to_string(),
        },
        ManifestEntry::Rename {
            from: "beta".to_string(),
            to: "gamma".to_string(),
        },
    ]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_SECTION_NAMED_TWICE]);
    // The second entry is the one that repeats the id.
    assert_eq!(validation.lineage[0].entry, Some(1));

    // A `from` equal to one of its own targets is the same violation.
    let manifest = manifest_of(vec![ManifestEntry::Split {
        from: "alpha".to_string(),
        targets: vec![
            SplitTarget {
                document: document(),
                section: "alpha".to_string(),
            },
            SplitTarget {
                document: document(),
                section: "gamma".to_string(),
            },
        ],
    }]);
    let compilation = compiled(PATH, &[ALPHA, ("gamma", "Gamma", 2, "Body of gamma.")]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert!(rules(&validation).contains(&LINEAGE_SECTION_NAMED_TWICE));
}

#[test]
fn lineage_section_named_twice_pins_the_split_and_document_boundary() {
    // One split naming the same target id twice in the same document is
    // refused: two equal (document, id) successors cannot both exist.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let twice = || SplitTarget {
        document: document(),
        section: "gamma".to_string(),
    };
    let manifest = manifest_of(vec![ManifestEntry::Split {
        from: "alpha".to_string(),
        targets: vec![twice(), twice()],
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_SECTION_NAMED_TWICE]);
    assert_eq!(validation.lineage[0].entry, Some(0));

    // The same id targeted in two *different* documents is legal: section
    // ids are document-scoped, so (A, gamma) and (B, gamma) are distinct.
    let other_candidate = compiled(OTHER_PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let manifest = manifest_of(vec![ManifestEntry::Split {
        from: "alpha".to_string(),
        targets: vec![
            SplitTarget {
                document: document(),
                section: "gamma".to_string(),
            },
            SplitTarget {
                document: other_document(),
                section: "gamma".to_string(),
            },
        ],
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        others: vec![(other_document(), None, other_candidate)],
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert!(!rules(&validation).contains(&LINEAGE_SECTION_NAMED_TWICE));
}

#[test]
fn lineage_split_out_of_bounds_refuses_wrong_target_counts() {
    let parent = parent(1, &[ALPHA]);
    // One target is not a split.
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let manifest = manifest_of(vec![ManifestEntry::Split {
        from: "alpha".to_string(),
        targets: vec![SplitTarget {
            document: document(),
            section: "gamma".to_string(),
        }],
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_SPLIT_OUT_OF_BOUNDS]);
    assert_eq!(validation.lineage[0].entry, Some(0));
}

#[test]
fn lineage_move_fingerprint_proves_source_target_equality() {
    // A counterexample: parent alpha has fingerprint A, the
    // candidate drops alpha and introduces gamma with a *different* body, and
    // the declaration honestly names gamma's own fingerprint. Under the old
    // reading this was accepted; the amended rule compares the parent's
    // `from` section against both the declaration and the `to` section.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let gamma_fingerprint = fingerprint(&compilation, "gamma");
    let alpha_fingerprint = fingerprint(&parent.compilation, "alpha");
    assert_ne!(gamma_fingerprint, alpha_fingerprint);
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: document(),
        to: "gamma".to_string(),
        to_fingerprint: gamma_fingerprint.clone(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_MOVE_FINGERPRINT]);
    assert!(validation.accepted.is_none());

    // Declaration lies while the bodies agree: only the declaration
    // comparison can refuse this, so dropping it would silently accept.
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: document(),
        to: "gamma".to_string(),
        to_fingerprint: "0".repeat(32),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_MOVE_FINGERPRINT]);
    assert!(validation.accepted.is_none());

    // Bodies equal and declaration honest: accepted.
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: document(),
        to: "gamma".to_string(),
        to_fingerprint: alpha_fingerprint.clone(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), Vec::<&str>::new());
    assert!(validation.accepted.is_some());
}

#[test]
fn lineage_target_unnamed_document_refuses_foreign_targets() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[]);
    let foreign = DocumentRef {
        collection: "mind:test".to_string(),
        entry_id: "foreign".to_string(),
    };
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: foreign.clone(),
        to: "gamma".to_string(),
        to_fingerprint: fingerprint(&parent.compilation, "alpha"),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert!(rules(&validation).contains(&LINEAGE_TARGET_UNNAMED_DOCUMENT));
    let violation = validation
        .lineage
        .iter()
        .find(|violation| violation.rule == LINEAGE_TARGET_UNNAMED_DOCUMENT)
        .expect("the rule fired");
    assert_eq!(violation.entry, Some(0));
}

// ---------------------------------------------------------------------------
// Ordering: one compact multi-refusal fixture asserts both whole lists
// ---------------------------------------------------------------------------

#[test]
fn refusals_order_by_span_then_rule_and_entry_then_rule() {
    // Two manifest entries, three manifest refusals plus two candidate
    // refusals at different positions: the whole ordered output is the
    // contract. Entry-level violations come after the manifest-level one,
    // ordered by entry index; candidate violations order by span start.
    let parent = parent(1, &[ALPHA, BETA]);
    // gamma reuses a carried id; the canonical path's tail matches the
    // document's entry id here, so only the reuse fires on the candidate side.
    let compilation = compiled(
        PATH,
        &[
            ("beta", "Beta", 2, "Body of beta."),
            ("gamma", "Gamma", 2, "Body of gamma."),
        ],
    );
    let mut manifest = manifest_of(vec![
        ManifestEntry::Rename {
            from: "alpha".to_string(),
            to: "beta".to_string(),
        },
        ManifestEntry::Rename {
            from: "missing".to_string(),
            to: "beta".to_string(),
        },
    ]);
    manifest.operation_id = "bad id".to_string();
    let mut fixture = Fixture {
        expected_path: Some("docs/elsewhere"),
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    fixture.id_history.carried = vec!["gamma".to_string()];
    let validation = validate(&compilation, &fixture);

    // Candidate side: two violations at two real positions, ordered by span
    // start — the canonical_path value (inside the metadata block, the
    // document's head) before gamma's id token (much later in the body).
    let gamma = compilation
        .sections
        .iter()
        .find(|section| section.id == "gamma")
        .expect("gamma compiled");
    let metadata = compilation.metadata.as_ref().expect("metadata card");
    assert!(metadata.canonical_path_span.start < gamma.id_span.start);
    let candidate_rules: Vec<(&str, std::ops::Range<usize>)> = validation
        .violations
        .iter()
        .map(|violation| (violation.rule, violation.span.clone()))
        .collect();
    assert_eq!(
        candidate_rules,
        vec![
            (PATH_MISMATCH, metadata.canonical_path_span.clone()),
            (LINEAGE_ID_REUSED, gamma.id_span.clone()),
        ]
    );

    // Manifest side: manifest-level invalid id first, then per entry in
    // index order, rules ordered by name within one entry. Entry 0 targets
    // `beta`, which the parent already carries — not new-only. Entry 1's
    // `from` is absent from the parent, its target repeats entry 0's, and
    // `beta` is not new-only either.
    let lineage_rules: Vec<(&str, Option<usize>)> = validation
        .lineage
        .iter()
        .map(|violation| (violation.rule, violation.entry))
        .collect();
    assert_eq!(
        lineage_rules,
        vec![
            (LINEAGE_OPERATION_ID_INVALID, None),
            (LINEAGE_TARGET_NOT_NEW_ONLY, Some(0)),
            (LINEAGE_FROM_NOT_OLD_ONLY, Some(1)),
            (LINEAGE_SECTION_NAMED_TWICE, Some(1)),
            (LINEAGE_TARGET_NOT_NEW_ONLY, Some(1)),
        ]
    );
    assert!(validation.accepted.is_none());
}

// ---------------------------------------------------------------------------
// Acceptance
// ---------------------------------------------------------------------------

#[test]
fn clean_create_is_accepted_with_empty_lineage() {
    let compilation = compiled(PATH, &[ALPHA, BETA]);
    let fixture = Fixture::default();
    let validation = validate(&compilation, &fixture);
    assert_eq!(validation.violations, Vec::new());
    assert_eq!(validation.lineage, Vec::new());
    let accepted = validation.accepted.expect("a clean write is accepted");
    assert_eq!(
        accepted,
        AcceptedLineage {
            operation_id: String::new(),
            cross_document: false,
            entries: Vec::new(),
        }
    );
}

#[test]
fn retained_id_heading_level_position_change_is_accepted_silently() {
    // The parent carries alpha and beta; the candidate reorders them, renames
    // both headings and drops alpha a level deeper. The bodies are untouched,
    // so every fingerprint is equal: acceptance with no manifest and not one
    // classification event.
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = compiled(
        PATH,
        &[
            ("beta", "Beta renamed", 2, "Body of beta."),
            ("alpha", "Alpha renamed", 3, "Body of alpha."),
        ],
    );
    let fixture = Fixture {
        parent: Some(&parent),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert!(rules(&validation).is_empty());
    assert!(validation.accepted.is_some());

    let events = classify_doc(Some(&parent), &compilation, validation.accepted.as_ref());
    assert_eq!(events, Vec::new());
}

#[test]
fn valid_rename_is_accepted_and_cross_document_is_computed() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);

    // Same-document rename: not cross-document.
    let manifest = manifest_of(vec![ManifestEntry::Rename {
        from: "alpha".to_string(),
        to: "gamma".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    let accepted = validation.accepted.expect("a valid rename is accepted");
    assert_eq!(accepted.operation_id, "op-1");
    assert!(!accepted.cross_document);
    assert_eq!(
        accepted.entries,
        vec![ValidatedEntry::Rename {
            from: "alpha".to_string(),
            to: "gamma".to_string(),
        }]
    );

    // A move to another named document is cross-document. The target
    // document's own candidate carries `gamma` with alpha's body.
    let other_candidate = compiled(OTHER_PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: other_document(),
        to: "gamma".to_string(),
        to_fingerprint: fingerprint(&parent.compilation, "alpha"),
    }]);
    // The source document's own candidate no longer carries alpha or gamma.
    let compilation = compiled(PATH, &[BETA]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        others: vec![(other_document(), None, other_candidate)],
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    let accepted = validation.accepted.expect("a valid move is accepted");
    assert!(accepted.cross_document);
}

// ---------------------------------------------------------------------------
// Classification: the nine table cases
// ---------------------------------------------------------------------------

fn accepted_of(entries: Vec<ValidatedEntry>) -> AcceptedLineage {
    AcceptedLineage {
        operation_id: "op-1".to_string(),
        cross_document: false,
        entries,
    }
}

/// The write-scope helper every classification fixture needs: one accepted
/// lineage declared by `document`.
fn write_of<'a>(document: &'a DocumentRef, lineage: &'a AcceptedLineage) -> AcceptedWrite<'a> {
    AcceptedWrite { document, lineage }
}

/// The per-document classification view the table fixtures need: every
/// existing fixture classifies the write document `document()` with either no
/// operation context or its own single accepted lineage.
fn classify_doc(
    parent: Option<&ParentCompilation>,
    candidate: &Compilation,
    accepted: Option<&AcceptedLineage>,
) -> Vec<SectionEvent> {
    let document = document();
    let writes: Vec<_> = accepted
        .map(|lineage| write_of(&document, lineage))
        .into_iter()
        .collect();
    classify(&document, parent, candidate, &writes)
}

#[test]
fn classify_case_retained_equal_fingerprint_emits_nothing() {
    // Covered end to end in `retained_id_heading_level_position_change_is_accepted_silently`;
    // this pins the table row directly.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("alpha", "Alpha edited", 3, "Body of alpha.")]);
    assert_eq!(classify_doc(Some(&parent), &compilation, None), Vec::new());
}

#[test]
fn classify_case_retained_body_changed_is_modified() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("alpha", "Alpha", 2, "Body of alpha, edited.")]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, None),
        vec![SectionEvent::SectionModified {
            id: "alpha".to_string()
        }]
    );
}

#[test]
fn classify_case_rename_body_equal_is_auto_repairable() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);
    let accepted = accepted_of(vec![ValidatedEntry::Rename {
        from: "alpha".to_string(),
        to: "gamma".to_string(),
    }]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, Some(&accepted)),
        vec![SectionEvent::SectionDeleted {
            id: "alpha".to_string(),
            intentional: false,
            auto_repairable: true,
            successors: vec![Successor {
                document: document(),
                section: "gamma".to_string(),
            }],
        }]
    );
}

#[test]
fn classify_case_rename_body_changed_is_not_auto_repairable() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let accepted = accepted_of(vec![ValidatedEntry::Rename {
        from: "alpha".to_string(),
        to: "gamma".to_string(),
    }]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, Some(&accepted)),
        vec![SectionEvent::SectionDeleted {
            id: "alpha".to_string(),
            intentional: false,
            auto_repairable: false,
            successors: vec![Successor {
                document: document(),
                section: "gamma".to_string(),
            }],
        }]
    );
}

#[test]
fn classify_case_move_reports_the_target_document() {
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = compiled(PATH, &[BETA]);
    let accepted = accepted_of(vec![ValidatedEntry::Move {
        from: "alpha".to_string(),
        target_document: other_document(),
        to: "gamma".to_string(),
    }]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, Some(&accepted)),
        vec![SectionEvent::SectionDeleted {
            id: "alpha".to_string(),
            intentional: false,
            auto_repairable: true,
            successors: vec![Successor {
                document: other_document(),
                section: "gamma".to_string(),
            }],
        }]
    );
}

#[test]
fn classify_case_foreign_target_does_not_suppress_a_local_addition() {
    // The move targets `gamma` in the *other* document. The candidate itself
    // carries a new section that happens to share the id `gamma`: section ids
    // are document-scoped, so this is a genuine addition, not the move's
    // succession.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let accepted = accepted_of(vec![ValidatedEntry::Move {
        from: "alpha".to_string(),
        target_document: other_document(),
        to: "gamma".to_string(),
    }]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, Some(&accepted)),
        vec![
            SectionEvent::SectionAdded {
                id: "gamma".to_string()
            },
            SectionEvent::SectionDeleted {
                id: "alpha".to_string(),
                intentional: false,
                auto_repairable: true,
                successors: vec![Successor {
                    document: other_document(),
                    section: "gamma".to_string(),
                }],
            },
        ]
    );
}

#[test]
fn classify_case_split_reports_every_target() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let accepted = accepted_of(vec![ValidatedEntry::Split {
        from: "alpha".to_string(),
        targets: vec![
            SplitTarget {
                document: document(),
                section: "gamma".to_string(),
            },
            SplitTarget {
                document: other_document(),
                section: "delta".to_string(),
            },
        ],
    }]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, Some(&accepted)),
        vec![SectionEvent::SectionSplit {
            from: "alpha".to_string(),
            successors: vec![
                Successor {
                    document: document(),
                    section: "gamma".to_string(),
                },
                Successor {
                    document: other_document(),
                    section: "delta".to_string(),
                },
            ],
        }]
    );
    // Neither same-document target is an addition; the foreign target is not
    // this document's concern at all.
    assert!(!classify_doc(Some(&parent), &compilation, Some(&accepted))
        .iter()
        .any(|event| matches!(event, SectionEvent::SectionAdded { .. })));
}

#[test]
fn classify_case_declared_delete_is_intentional() {
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = compiled(PATH, &[BETA]);
    let accepted = accepted_of(vec![ValidatedEntry::Delete {
        from: "alpha".to_string(),
    }]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, Some(&accepted)),
        vec![SectionEvent::SectionDeleted {
            id: "alpha".to_string(),
            intentional: true,
            auto_repairable: false,
            successors: Vec::new(),
        }]
    );
}

#[test]
fn classify_case_undeclared_removal_is_not_intentional() {
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = compiled(PATH, &[BETA]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, None),
        vec![SectionEvent::SectionDeleted {
            id: "alpha".to_string(),
            intentional: false,
            auto_repairable: false,
            successors: Vec::new(),
        }]
    );
}

#[test]
fn classify_case_addition_in_document_order_before_removals() {
    // One retained section, one addition, one undeclared removal: the event
    // list is candidate sections in document order first, then parent
    // sections the candidate dropped, in parent order.
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = compiled(PATH, &[ALPHA, ("gamma", "Gamma", 2, "Body of gamma.")]);
    assert_eq!(
        classify_doc(Some(&parent), &compilation, None),
        vec![
            SectionEvent::SectionAdded {
                id: "gamma".to_string()
            },
            SectionEvent::SectionDeleted {
                id: "beta".to_string(),
                intentional: false,
                auto_repairable: false,
                successors: Vec::new(),
            },
        ]
    );
}

// ---------------------------------------------------------------------------
// D25: tombstone validation and inbound classification
// ---------------------------------------------------------------------------

/// The canonical empty compilation a tombstone write validates against: no
/// sections, no metadata, no violations.
fn empty_compilation() -> Compilation {
    Compilation {
        metadata: None,
        sections: Vec::new(),
        outline: Vec::new(),
        digest: "0".repeat(32),
        violations: Vec::new(),
    }
}

#[test]
fn tombstone_validates_delete_against_the_parent() {
    // A tombstone is never byte-compiled, but its manifest is validated: a
    // declared delete whose `from` the parent carries is accepted, and the
    // classification reports one intentional deletion per declared `Delete`.
    let parent = parent(1, &[ALPHA, BETA]);
    let compilation = empty_compilation();
    let manifest = manifest_of(vec![ManifestEntry::Delete {
        from: "alpha".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), Vec::<&str>::new());
    let accepted = validation.accepted.expect("a valid tombstone delete");
    assert_eq!(accepted.entries.len(), 1);

    let document = document();
    let writes = [write_of(&document, &accepted)];
    assert_eq!(
        classify(&document, Some(&parent), &compilation, &writes),
        vec![
            SectionEvent::SectionDeleted {
                id: "alpha".to_string(),
                intentional: true,
                auto_repairable: false,
                successors: Vec::new(),
            },
            // Beta is undeclared: an inferred removal, never silent.
            SectionEvent::SectionDeleted {
                id: "beta".to_string(),
                intentional: false,
                auto_repairable: false,
                successors: Vec::new(),
            },
        ]
    );

    // A `Delete` whose `from` the parent does not carry is refused.
    let manifest = manifest_of(vec![ManifestEntry::Delete {
        from: "missing".to_string(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_FROM_NOT_OLD_ONLY]);
}

#[test]
fn tombstone_refuses_move_split_and_rename() {
    // A tombstone may declare `Delete` only. Every target below is genuinely
    // new-only in its own document's candidate — B carries `gamma`, `zeta` and `theta`
    // fresh — so the per-document target rule alone would accept all three
    // entries. Only the tombstone refusal branch can reject them, which is
    // what makes this fixture discriminate: dropping the branch flips it red.
    let parent = parent(
        1,
        &[ALPHA, BETA, ("epsilon", "Epsilon", 2, "Body of epsilon.")],
    );
    let compilation = empty_compilation();
    let other_candidate = compiled(
        OTHER_PATH,
        &[
            ("gamma", "Gamma", 2, "Body of alpha."),
            ("zeta", "Zeta", 2, "Body of zeta."),
            ("theta", "Theta", 2, "Body of theta."),
        ],
    );
    let manifest = manifest_of(vec![
        ManifestEntry::Move {
            from: "alpha".to_string(),
            target_document: other_document(),
            to: "gamma".to_string(),
            to_fingerprint: fingerprint(&parent.compilation, "alpha"),
        },
        ManifestEntry::Rename {
            from: "beta".to_string(),
            to: "delta".to_string(),
        },
        ManifestEntry::Split {
            from: "epsilon".to_string(),
            targets: vec![
                SplitTarget {
                    document: other_document(),
                    section: "zeta".to_string(),
                },
                SplitTarget {
                    document: other_document(),
                    section: "theta".to_string(),
                },
            ],
        },
    ]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        others: vec![(other_document(), None, other_candidate)],
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    // Exactly one refusal per entry, in entry order — no rule piles on, so
    // each entry's refusal must come from the tombstone branch alone.
    let lineage_rules: Vec<(&str, Option<usize>)> = validation
        .lineage
        .iter()
        .map(|violation| (violation.rule, violation.entry))
        .collect();
    assert_eq!(
        lineage_rules,
        vec![
            (LINEAGE_TARGET_NOT_NEW_ONLY, Some(0)),
            (LINEAGE_TARGET_NOT_NEW_ONLY, Some(1)),
            (LINEAGE_TARGET_NOT_NEW_ONLY, Some(2)),
        ]
    );
    assert!(validation.accepted.is_none());
}

#[test]
fn classify_inbound_move_suppresses_the_destination_addition() {
    // One operation, two writes: A moves `alpha` to `gamma` in newly created
    // B. B's classification sees the target as inbound and emits nothing for
    // `gamma`; A's classification emits the source deletion with `gamma` in B
    // as its successor.
    let a = document();
    let b = other_document();
    let parent_a = parent(1, &[ALPHA]);
    let accepted = accepted_of(vec![ValidatedEntry::Move {
        from: "alpha".to_string(),
        target_document: b.clone(),
        to: "gamma".to_string(),
    }]);

    // B is a create (no parent) whose candidate carries gamma.
    let b_candidate = compiled(OTHER_PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);
    let writes = [write_of(&a, &accepted)];
    assert_eq!(
        classify(&b, None, &b_candidate, &writes),
        Vec::new(),
        "the inbound target is a succession, never an addition"
    );

    // A drops alpha; the source side reports the deletion with its successor.
    let a_candidate = compiled(PATH, &[BETA]);
    assert_eq!(
        classify(&a, Some(&parent_a), &a_candidate, &writes),
        vec![
            SectionEvent::SectionAdded {
                id: "beta".to_string()
            },
            SectionEvent::SectionDeleted {
                id: "alpha".to_string(),
                intentional: false,
                auto_repairable: true,
                successors: vec![Successor {
                    document: b.clone(),
                    section: "gamma".to_string(),
                }],
            },
        ]
    );
}

#[test]
fn classify_foreign_entry_never_captures_a_same_id_deletion() {
    // Capture-proof: document A declares a rename alpha→beta *in A*. Document
    // B's write drops its own `alpha` undeclared. Entries are document-scoped,
    // so A's entry must not interpret B's deletion: the classification of B
    // reports one undeclared, unintentional deletion with no successors.
    let a = document();
    let b = other_document();
    let parent_b = other_parent(2, &[ALPHA]);
    let accepted = accepted_of(vec![ValidatedEntry::Rename {
        from: "alpha".to_string(),
        to: "beta".to_string(),
    }]);
    let writes = [write_of(&a, &accepted)];

    // B dropped alpha and declared nothing.
    let b_candidate = compiled(OTHER_PATH, &[]);
    assert_eq!(
        classify(&b, Some(&parent_b), &b_candidate, &writes),
        vec![SectionEvent::SectionDeleted {
            id: "alpha".to_string(),
            intentional: false,
            auto_repairable: false,
            successors: Vec::new(),
        }]
    );

    // Nor may A's rename suppress a same-id addition in B.
    let b_candidate = compiled(OTHER_PATH, &[("beta", "Beta", 2, "Body of beta.")]);
    assert!(
        classify(&b, Some(&parent_b), &b_candidate, &writes)
            .iter()
            .any(|event| matches!(
                event,
                SectionEvent::SectionAdded { id } if id == "beta"
            )),
        "B's unrelated beta is an addition in B whatever A renamed"
    );
}

// ---------------------------------------------------------------------------
// Target-side move negative and the upper-bound split witness
// ---------------------------------------------------------------------------

#[test]
fn lineage_move_fingerprint_refuses_a_diverging_target_body() {
    // Declaration correct (names the parent fingerprint), but the target
    // section's body in the candidate differs: the target-side comparison is
    // the only thing that can refuse this.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of gamma.")]);
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: document(),
        to: "gamma".to_string(),
        to_fingerprint: fingerprint(&parent.compilation, "alpha"),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_MOVE_FINGERPRINT]);
    assert_eq!(validation.lineage[0].entry, Some(0));
    assert!(validation.accepted.is_none());
}

#[test]
fn lineage_split_refuses_nine_targets() {
    // The other side of the bound: nine targets is out of bounds even when
    // every target is distinct and otherwise valid, so the refusal cannot be
    // a target-rule artifact.
    let parent = parent(1, &[ALPHA]);
    let ids: Vec<String> = (0..9).map(|index| format!("part{index}")).collect();
    let sections: Vec<SectionSpec> = ids
        .iter()
        .map(|id| (id.as_str(), "Part", 2u8, "Body of a part."))
        .collect();
    let compilation = compiled(PATH, &sections);
    let manifest = manifest_of(vec![ManifestEntry::Split {
        from: "alpha".to_string(),
        targets: ids
            .iter()
            .map(|id| SplitTarget {
                document: document(),
                section: id.clone(),
            })
            .collect(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![LINEAGE_SPLIT_OUT_OF_BOUNDS]);
    assert_eq!(validation.lineage[0].entry, Some(0));
    assert!(validation.accepted.is_none());
}

#[test]
fn lineage_split_accepts_eight_distinct_targets() {
    // The inclusive upper bound: exactly 8 distinct targets is a valid split.
    let parent = parent(1, &[ALPHA]);
    let ids: Vec<String> = (0..8).map(|index| format!("part{index}")).collect();
    let sections: Vec<SectionSpec> = ids
        .iter()
        .map(|id| (id.as_str(), "Part", 2u8, "Body of a part."))
        .collect();
    let compilation = compiled(PATH, &sections);
    let manifest = manifest_of(vec![ManifestEntry::Split {
        from: "alpha".to_string(),
        targets: ids
            .iter()
            .map(|id| SplitTarget {
                document: document(),
                section: id.clone(),
            })
            .collect(),
    }]);
    let fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), Vec::<&str>::new());
    assert!(validation.accepted.is_some());
}
