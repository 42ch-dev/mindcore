//! Write-gate validator fixtures: one refusal per rule, the acceptance cases,
//! and the nine classification-table cases.

use mindcore_knowledge::lineage::{
    AcceptedLineage, IdHistory, LineageManifest, ManifestEntry, ParentCompilation, SectionEvent,
    SplitTarget, Successor, ValidatedEntry, WriteCandidate,
};
use mindcore_knowledge::validator::{
    classify, validate_write, LINEAGE_FROM_NOT_OLD_ONLY, LINEAGE_ID_REUSED,
    LINEAGE_MOVE_FINGERPRINT, LINEAGE_OPERATION_ID_INVALID, LINEAGE_SECTION_NAMED_TWICE,
    LINEAGE_SPLIT_OUT_OF_BOUNDS, LINEAGE_TARGET_NOT_NEW_ONLY, LINEAGE_TARGET_UNNAMED_DOCUMENT,
    PATH_ENTRY_ID_MISMATCH, PATH_MISMATCH,
};
use mindcore_knowledge::{compiler, lineage};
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

fn parent(version: u64, sections: &[SectionSpec<'_>]) -> ParentCompilation {
    ParentCompilation {
        version: DocumentVersion {
            document: document(),
            version,
        },
        compilation: compiled(PATH, sections),
    }
}

struct Fixture<'a> {
    expected_path: Option<&'a str>,
    parent: Option<&'a ParentCompilation>,
    manifest: Option<&'a LineageManifest>,
    named_documents: Vec<DocumentRef>,
    id_history: IdHistory,
}

impl Default for Fixture<'_> {
    fn default() -> Self {
        Fixture {
            expected_path: None,
            parent: None,
            manifest: None,
            named_documents: vec![document()],
            id_history: IdHistory {
                carried: Vec::new(),
                targeted: Vec::new(),
            },
        }
    }
}

fn validate<'a>(compilation: &'a Compilation, fixture: &'a Fixture<'a>) -> lineage::Validation {
    let document = document();
    validate_write(&WriteCandidate {
        document: &document,
        expected_path: fixture.expected_path,
        compilation,
        parent: fixture.parent,
        manifest: fixture.manifest,
        named_documents: &fixture.named_documents,
        id_history: &fixture.id_history,
    })
}

fn manifest_of(entries: Vec<ManifestEntry>) -> LineageManifest {
    LineageManifest {
        operation_id: "op-1".to_string(),
        entries,
    }
}

fn rules(validation: &lineage::Validation) -> Vec<&'static str> {
    validation
        .violations
        .iter()
        .map(|violation| violation.rule)
        .chain(validation.lineage.iter().map(|violation| violation.rule))
        .collect()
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
    assert_eq!(
        validation.violations[0].span,
        gamma.span.start..gamma.span.start
    );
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
    let validation = validate_write(&WriteCandidate {
        document: &document,
        expected_path: None,
        compilation: &compilation,
        parent: None,
        manifest: None,
        named_documents: &[other_document()],
        id_history: &fixture.id_history,
    });
    assert_eq!(rules(&validation), vec![PATH_ENTRY_ID_MISMATCH]);
    assert!(validation.accepted.is_none());
}

#[test]
fn path_mismatch_refuses_a_diverging_expected_path() {
    let compilation = compiled(PATH, &[ALPHA]);
    let fixture = Fixture {
        expected_path: Some("tenant/mind/docs/test-doc"),
        ..Fixture::default()
    };
    let validation = validate(&compilation, &fixture);
    assert_eq!(rules(&validation), vec![PATH_MISMATCH]);

    // An expected path equal to the declared canonical path passes.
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
fn lineage_move_fingerprint_refuses_a_diverging_declaration() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("gamma", "Gamma", 2, "Body of alpha.")]);
    let right = compilation
        .sections
        .iter()
        .find(|section| section.id == "gamma")
        .expect("gamma compiled")
        .fingerprint
        .clone();
    for (declared, expect_refusal) in [("0".repeat(32), true), (right, false)] {
        let manifest = manifest_of(vec![ManifestEntry::Move {
            from: "alpha".to_string(),
            target_document: document(),
            to: "gamma".to_string(),
            to_fingerprint: declared.clone(),
        }]);
        let fixture = Fixture {
            parent: Some(&parent),
            manifest: Some(&manifest),
            ..Fixture::default()
        };
        let validation = validate(&compilation, &fixture);
        assert_eq!(
            rules(&validation).contains(&LINEAGE_MOVE_FINGERPRINT),
            expect_refusal,
            "fingerprint {declared:?}"
        );
    }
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
        to_fingerprint: "0".repeat(32),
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

    let events = classify(Some(&parent), &compilation, validation.accepted.as_ref());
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

    // A move to another named document is cross-document.
    let manifest = manifest_of(vec![ManifestEntry::Move {
        from: "alpha".to_string(),
        target_document: other_document(),
        to: "gamma".to_string(),
        to_fingerprint: compilation
            .sections
            .iter()
            .find(|section| section.id == "gamma")
            .expect("gamma compiled")
            .fingerprint
            .clone(),
    }]);
    let mut fixture = Fixture {
        parent: Some(&parent),
        manifest: Some(&manifest),
        ..Fixture::default()
    };
    fixture.named_documents.push(other_document());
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

#[test]
fn classify_case_retained_equal_fingerprint_emits_nothing() {
    // Covered end to end in `retained_id_heading_level_position_change_is_accepted_silently`;
    // this pins the table row directly.
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("alpha", "Alpha edited", 3, "Body of alpha.")]);
    assert_eq!(classify(Some(&parent), &compilation, None), Vec::new());
}

#[test]
fn classify_case_retained_body_changed_is_modified() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(PATH, &[("alpha", "Alpha", 2, "Body of alpha, edited.")]);
    assert_eq!(
        classify(Some(&parent), &compilation, None),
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
        classify(Some(&parent), &compilation, Some(&accepted)),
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
        classify(Some(&parent), &compilation, Some(&accepted)),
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
        classify(Some(&parent), &compilation, Some(&accepted)),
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
fn classify_case_split_reports_every_target() {
    let parent = parent(1, &[ALPHA]);
    let compilation = compiled(
        PATH,
        &[
            ("gamma", "Gamma", 2, "Body of gamma."),
            ("delta", "Delta", 2, "Body of delta."),
        ],
    );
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
        classify(Some(&parent), &compilation, Some(&accepted)),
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
    // Neither target is an addition.
    assert!(!classify(Some(&parent), &compilation, Some(&accepted))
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
        classify(Some(&parent), &compilation, Some(&accepted)),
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
        classify(Some(&parent), &compilation, None),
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
        classify(Some(&parent), &compilation, None),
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
