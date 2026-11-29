//! The write-gate validator and classifier: the pure functions that enforce
//! the rules a single compilation cannot see — a document's id history, its
//! identity against its address, and an operation's declared lineage manifest.
//!
//! Neither function reads a store, a file, a clock or a network, and neither
//! takes a trait object. Every rule is evaluated; nothing short-circuits, so
//! one call reports every refusal it can prove.
//!
//! Two span readings the spec names but the inputs cannot pin exactly, both
//! documented in the task report: `Compilation` carries no byte positions for
//! section attribute tokens or metadata values, so `lineage_id_reused` reports
//! a zero-width span at the heading line's first byte (deterministically
//! derived from `Section.span.start`) and the two path rules report `0..0`
//! (the document head, where the metadata block must start). Neither span is
//! fabricated information: both are derivable from the inputs alone.

use mindcore_spi::knowledge::{Compilation, DocumentRef, Violation};

use crate::lineage::{
    AcceptedLineage, LineageViolation, ManifestEntry, SectionEvent, Successor, ValidatedEntry,
    WriteCandidate,
};

pub const LINEAGE_ID_REUSED: &str = "lineage_id_reused";
pub const PATH_ENTRY_ID_MISMATCH: &str = "path_entry_id_mismatch";
pub const PATH_MISMATCH: &str = "path_mismatch";
pub const LINEAGE_OPERATION_ID_INVALID: &str = "lineage_operation_id_invalid";
pub const LINEAGE_FROM_NOT_OLD_ONLY: &str = "lineage_from_not_old_only";
pub const LINEAGE_TARGET_NOT_NEW_ONLY: &str = "lineage_target_not_new_only";
pub const LINEAGE_SECTION_NAMED_TWICE: &str = "lineage_section_named_twice";
pub const LINEAGE_SPLIT_OUT_OF_BOUNDS: &str = "lineage_split_out_of_bounds";
pub const LINEAGE_MOVE_FINGERPRINT: &str = "lineage_move_fingerprint";
pub const LINEAGE_TARGET_UNNAMED_DOCUMENT: &str = "lineage_target_unnamed_document";

fn violation(rule: &'static str, span: std::ops::Range<usize>) -> Violation {
    Violation {
        rule,
        span,
        message: format!("write violates `{rule}`"),
    }
}

fn lineage_violation(rule: &'static str, entry: Option<usize>) -> LineageViolation {
    LineageViolation {
        rule,
        entry,
        message: format!("write violates `{rule}`"),
    }
}

/// Validate one write against its history, its address and its declared
/// lineage. Pure: same inputs, same outputs, no I/O, no clock, no entropy.
pub fn validate_write(candidate: &WriteCandidate<'_>) -> crate::lineage::Validation {
    let mut violations = Vec::new();

    // `lineage_id_reused`: a section id absent from the parent's sections is
    // present in the id history. A create has no parent, so every id is
    // "absent from the parent" and any carried or targeted id refuses it.
    let parent_ids: Vec<&str> = candidate.parent.map_or(Vec::new(), |parent| {
        parent
            .compilation
            .sections
            .iter()
            .map(|section| section.id.as_str())
            .collect()
    });
    for section in &candidate.compilation.sections {
        if parent_ids.contains(&section.id.as_str()) {
            continue;
        }
        if candidate.id_history.carried.contains(&section.id)
            || candidate.id_history.targeted.contains(&section.id)
        {
            // The spec points at the heading's id token; `Compilation` carries
            // no token span, so this is the zero-width span at the heading
            // line's first byte, derivable from `Section.span` alone.
            violations.push(violation(
                LINEAGE_ID_REUSED,
                section.span.start..section.span.start,
            ));
        }
    }

    // The path rules read the declared canonical path. `Compilation` carries
    // no metadata byte span, so both point at the document head (`0..0`),
    // where the grammar fixes the metadata block's start.
    if let Some(metadata) = &candidate.compilation.metadata {
        if metadata.canonical_path.rsplit('/').next() != Some(candidate.document.entry_id.as_str())
        {
            violations.push(violation(PATH_ENTRY_ID_MISMATCH, 0..0));
        }
        if let Some(expected) = candidate.expected_path {
            if expected != metadata.canonical_path {
                violations.push(violation(PATH_MISMATCH, 0..0));
            }
        }
    }
    violations
        .sort_by(|left, right| (left.span.start, left.rule).cmp(&(right.span.start, right.rule)));

    let lineage = check_manifest(candidate, &parent_ids);
    violations.shrink_to_fit();
    let accepted = if violations.is_empty() && lineage.is_empty() {
        Some(accept(candidate.manifest, candidate.document))
    } else {
        None
    };
    crate::lineage::Validation {
        violations,
        lineage,
        accepted,
    }
}

/// The accepted lineage of a clean write: the manifest re-stated in validated
/// form, or the empty lineage when nothing was declared.
fn accept(
    manifest: Option<&crate::lineage::LineageManifest>,
    document: &DocumentRef,
) -> AcceptedLineage {
    let Some(manifest) = manifest else {
        return AcceptedLineage {
            operation_id: String::new(),
            cross_document: false,
            entries: Vec::new(),
        };
    };
    let entries = manifest
        .entries
        .iter()
        .map(|entry| match entry {
            ManifestEntry::Rename { from, to } => ValidatedEntry::Rename {
                from: from.clone(),
                to: to.clone(),
            },
            ManifestEntry::Move {
                from,
                target_document,
                to,
                ..
            } => ValidatedEntry::Move {
                from: from.clone(),
                target_document: target_document.clone(),
                to: to.clone(),
            },
            ManifestEntry::Split { from, targets } => ValidatedEntry::Split {
                from: from.clone(),
                targets: targets.clone(),
            },
            ManifestEntry::Delete { from } => ValidatedEntry::Delete { from: from.clone() },
        })
        .collect::<Vec<_>>();
    // True when any entry targets another document than the candidate.
    let cross_document = entries.iter().any(|entry| match entry {
        ValidatedEntry::Move {
            target_document, ..
        } => target_document != document,
        ValidatedEntry::Split { targets, .. } => {
            targets.iter().any(|target| target.document != *document)
        }
        _ => false,
    });
    AcceptedLineage {
        operation_id: manifest.operation_id.clone(),
        cross_document,
        entries,
    }
}

/// Evaluate the seven manifest rules. Every rule is evaluated; the output is
/// ordered by `(entry, rule)` with `entry: None` first.
fn check_manifest(candidate: &WriteCandidate<'_>, parent_ids: &[&str]) -> Vec<LineageViolation> {
    let Some(manifest) = candidate.manifest else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let id = manifest.operation_id.as_bytes();
    let valid_id = !id.is_empty()
        && id.len() <= 64
        && id[0].is_ascii_alphanumeric()
        && id
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_id {
        out.push(lineage_violation(LINEAGE_OPERATION_ID_INVALID, None));
    }

    let candidate_ids: Vec<&str> = candidate
        .compilation
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect();

    // `lineage_section_named_twice`: one pass over every id any entry names,
    // `from` first then targets, reporting each repeated occurrence.
    let mut seen: Vec<&str> = Vec::new();

    for (index, entry) in manifest.entries.iter().enumerate() {
        let (from, targets): (&str, Vec<&str>) = match entry {
            ManifestEntry::Rename { from, to } => (from, vec![to]),
            ManifestEntry::Move { from, to, .. } => (from, vec![to]),
            ManifestEntry::Split { from, targets } => (
                from,
                targets
                    .iter()
                    .map(|target| target.section.as_str())
                    .collect(),
            ),
            ManifestEntry::Delete { from } => (from, Vec::new()),
        };

        if !parent_ids.contains(&from) || candidate_ids.contains(&from) {
            out.push(lineage_violation(LINEAGE_FROM_NOT_OLD_ONLY, Some(index)));
        }
        for target in &targets {
            if !candidate_ids.contains(target) || parent_ids.contains(target) {
                out.push(lineage_violation(LINEAGE_TARGET_NOT_NEW_ONLY, Some(index)));
            }
        }
        if seen.contains(&from) {
            out.push(lineage_violation(LINEAGE_SECTION_NAMED_TWICE, Some(index)));
        } else {
            seen.push(from);
        }
        for target in &targets {
            if seen.contains(target) {
                out.push(lineage_violation(LINEAGE_SECTION_NAMED_TWICE, Some(index)));
            } else {
                seen.push(*target);
            }
        }

        match entry {
            ManifestEntry::Split { targets, .. } => {
                if targets.len() < 2 || targets.len() > 8 {
                    out.push(lineage_violation(LINEAGE_SPLIT_OUT_OF_BOUNDS, Some(index)));
                }
                for target in targets {
                    if !candidate.named_documents.contains(&target.document) {
                        out.push(lineage_violation(
                            LINEAGE_TARGET_UNNAMED_DOCUMENT,
                            Some(index),
                        ));
                    }
                }
            }
            ManifestEntry::Move {
                target_document,
                to,
                to_fingerprint,
                ..
            } => {
                if !candidate.named_documents.contains(target_document) {
                    out.push(lineage_violation(
                        LINEAGE_TARGET_UNNAMED_DOCUMENT,
                        Some(index),
                    ));
                }
                // The declared fingerprint must match the `to` section's
                // fingerprint in the candidate — the section the move
                // creates. When that section is absent the target rule has
                // already refused the entry, so this rule does not pile on.
                if let Some(section) = candidate
                    .compilation
                    .sections
                    .iter()
                    .find(|section| section.id == *to)
                {
                    if section.fingerprint != *to_fingerprint {
                        out.push(lineage_violation(LINEAGE_MOVE_FINGERPRINT, Some(index)));
                    }
                }
            }
            _ => {}
        }
    }

    out.sort_by(|left, right| {
        let key = |violation: &LineageViolation| {
            (
                violation.entry.map_or((0, 0), |index| (1, index)),
                violation.rule,
            )
        };
        key(left).cmp(&key(right))
    });
    out
}

/// Implement the stable-section-identity table as events, in order: candidate
/// sections in document order, then parent sections the candidate does not
/// carry, in parent order. Fingerprints come from the two compilations;
/// intent comes from `accepted`. Pure.
pub fn classify(
    parent: Option<&crate::lineage::ParentCompilation>,
    candidate: &Compilation,
    accepted: Option<&AcceptedLineage>,
) -> Vec<SectionEvent> {
    let mut events = Vec::new();
    let parent_compilation = parent.map(|parent| &parent.compilation);
    let candidate_ids: Vec<&str> = candidate
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect();

    let parent_section = |id: &str| {
        parent_compilation
            .and_then(|compilation| compilation.sections.iter().find(|section| section.id == id))
    };
    let candidate_section = |id: &str| candidate.sections.iter().find(|section| section.id == id);
    let entry_for = |from: &str| {
        accepted.and_then(|lineage| {
            lineage.entries.iter().find(|entry| match entry {
                ValidatedEntry::Rename { from: f, .. }
                | ValidatedEntry::Move { from: f, .. }
                | ValidatedEntry::Split { from: f, .. }
                | ValidatedEntry::Delete { from: f } => f == from,
            })
        })
    };
    // True when the id is the target of some accepted entry; a target is an
    // identity succession, never an addition.
    let is_target = |id: &str| {
        accepted.is_some_and(|lineage| {
            lineage.entries.iter().any(|entry| match entry {
                ValidatedEntry::Rename { to, .. } | ValidatedEntry::Move { to, .. } => to == id,
                ValidatedEntry::Split { targets, .. } => {
                    targets.iter().any(|target| target.section == id)
                }
                ValidatedEntry::Delete { .. } => false,
            })
        })
    };

    for section in &candidate.sections {
        match parent_section(&section.id) {
            Some(parent_section) => {
                if parent_section.fingerprint != section.fingerprint {
                    events.push(SectionEvent::SectionModified {
                        id: section.id.clone(),
                    });
                }
                // Equal fingerprint: no event, whatever changed in heading,
                // level or position.
            }
            None => {
                if !is_target(&section.id) {
                    events.push(SectionEvent::SectionAdded {
                        id: section.id.clone(),
                    });
                }
            }
        }
    }

    if let Some(parent) = parent {
        for section in &parent.compilation.sections {
            if candidate_ids.contains(&section.id.as_str()) {
                continue;
            }
            let parent_fingerprint = section.fingerprint.as_str();
            match entry_for(&section.id) {
                Some(ValidatedEntry::Rename { to, .. }) => {
                    // A rename lives in the candidate document itself: the
                    // successor's document is the document being written,
                    // which `parent.version.document` names.
                    let target = candidate_section(to);
                    events.push(SectionEvent::SectionDeleted {
                        id: section.id.clone(),
                        intentional: false,
                        auto_repairable: target
                            .is_some_and(|target| target.fingerprint == parent_fingerprint),
                        successors: vec![Successor {
                            document: parent.version.document.clone(),
                            section: to.clone(),
                        }],
                    });
                }
                Some(ValidatedEntry::Move {
                    target_document,
                    to,
                    ..
                }) => {
                    // A move is only accepted with an equal fingerprint, so
                    // its `auto_repairable` is always true.
                    events.push(SectionEvent::SectionDeleted {
                        id: section.id.clone(),
                        intentional: false,
                        auto_repairable: true,
                        successors: vec![Successor {
                            document: target_document.clone(),
                            section: to.clone(),
                        }],
                    });
                }
                Some(ValidatedEntry::Split { targets, .. }) => {
                    events.push(SectionEvent::SectionSplit {
                        from: section.id.clone(),
                        successors: targets
                            .iter()
                            .map(|target| Successor {
                                document: target.document.clone(),
                                section: target.section.clone(),
                            })
                            .collect(),
                    });
                }
                Some(ValidatedEntry::Delete { .. }) => {
                    events.push(SectionEvent::SectionDeleted {
                        id: section.id.clone(),
                        intentional: true,
                        auto_repairable: false,
                        successors: Vec::new(),
                    });
                }
                None => {
                    events.push(SectionEvent::SectionDeleted {
                        id: section.id.clone(),
                        intentional: false,
                        auto_repairable: false,
                        successors: Vec::new(),
                    });
                }
            }
        }
    }
    events
}
