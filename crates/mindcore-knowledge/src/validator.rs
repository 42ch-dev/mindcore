//! The write-gate validator and classifier: the pure functions that enforce
//! the rules a single compilation cannot see — a document's id history, its
//! identity against its address, and an operation's declared lineage manifest.
//!
//! Neither function reads a store, a file, a clock or a network, and neither
//! takes a trait object. Every rule is evaluated; nothing short-circuits, so
//! one call reports every refusal it can prove.
//!
//! The candidate-anchored rules point at real byte ranges the revised DTOs
//! carry: `Section.id_span` (the id token without its `#`) and
//! `MetadataCard.canonical_path_span` (the value, key and separator excluded).
//! Cross-document move and split targets are validated against the target
//! document's own parent/candidate pair from `named_documents`, never against
//! the source document's.

use std::collections::HashSet;

use mindcore_spi::knowledge::{Compilation, DocumentRef, Violation};

use crate::lineage::{
    AcceptedLineage, AcceptedWrite, LineageViolation, ManifestEntry, SectionEvent, Successor,
    ValidatedEntry, WriteCandidate,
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
///
/// Precondition: `candidate.compilation.violations` is empty. The compiler's
/// document-local rule set must be empty before the validator runs — a dirty
/// compilation is refused by the caller with those violations, and this
/// function does not re-run document-local rules.
///
/// A tombstone (a zero-byte candidate) is never byte-compiled, but its
/// manifest IS validated: the gate constructs the canonical empty compilation
/// and calls this function normally. Every document-local rule is then vacuous
/// (no sections, no spans), declared `Delete` entries are checked against the
/// parent compilation exactly as for a normal write, and a tombstone may
/// declare `Delete` only — `Move`/`Split`/`Rename` require surviving byte
/// content and are refused with `lineage_target_not_new_only`.
pub fn validate_write(candidate: &WriteCandidate<'_>) -> crate::lineage::Validation {
    let mut violations = Vec::new();

    // `lineage_id_reused`: a section id absent from the parent's sections is
    // present in the id history. A create has no parent, so every id is
    // "absent from the parent" and any carried or targeted id refuses it.
    let parent_ids: HashSet<&str> = candidate.parent.map_or_else(HashSet::new, |parent| {
        parent
            .compilation
            .sections
            .iter()
            .map(|section| section.id.as_str())
            .collect()
    });
    // The history halves are membership inputs too: indexed once per call,
    // lookup only.
    let carried: HashSet<&str> = candidate
        .id_history
        .carried
        .iter()
        .map(String::as_str)
        .collect();
    let targeted: HashSet<&str> = candidate
        .id_history
        .targeted
        .iter()
        .map(String::as_str)
        .collect();
    for section in &candidate.compilation.sections {
        if parent_ids.contains(section.id.as_str()) {
            continue;
        }
        if carried.contains(section.id.as_str()) || targeted.contains(section.id.as_str()) {
            violations.push(violation(LINEAGE_ID_REUSED, section.id_span.clone()));
        }
    }

    // The path rules compare tenant-relative paths on both sides (S4 owns root
    // composition) and point at the `canonical_path` value range the revised
    // `MetadataCard` carries.
    if let Some(metadata) = &candidate.compilation.metadata {
        if metadata.canonical_path.rsplit('/').next() != Some(candidate.document.entry_id.as_str())
        {
            violations.push(violation(
                PATH_ENTRY_ID_MISMATCH,
                metadata.canonical_path_span.clone(),
            ));
        }
        if let Some(expected) = candidate.expected_path {
            if expected != metadata.canonical_path {
                violations.push(violation(
                    PATH_MISMATCH,
                    metadata.canonical_path_span.clone(),
                ));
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
fn check_manifest(
    candidate: &WriteCandidate<'_>,
    parent_ids: &HashSet<&str>,
) -> Vec<LineageViolation> {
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

    // Id sets are indexed once per document and used for lookup only — never
    // iterated for output — so validation stays linear in the section count
    // however many entries one operation declares.
    fn id_set(compilation: &Compilation) -> HashSet<&str> {
        compilation
            .sections
            .iter()
            .map(|section| section.id.as_str())
            .collect()
    }
    let candidate_ids = id_set(candidate.compilation);
    let candidate_parent_ids: HashSet<&str> = candidate
        .parent
        .map_or_else(HashSet::new, |parent| id_set(&parent.compilation));
    // Named documents indexed once; every lookup below goes through this map
    // rather than scanning the input slice per entry.
    let named_index: std::collections::HashMap<&DocumentRef, usize> = candidate
        .named_documents
        .iter()
        .enumerate()
        .map(|(index, named)| (named.document, index))
        .collect();
    let named = |document: &DocumentRef| {
        named_index
            .get(document)
            .map(|index| &candidate.named_documents[*index])
    };
    // One `(candidate ids, parent ids)` pair per named document, built once
    // and indexed by document.
    let document_sets: std::collections::HashMap<&DocumentRef, (HashSet<&str>, HashSet<&str>)> =
        candidate
            .named_documents
            .iter()
            .map(|named| {
                (
                    named.document,
                    (
                        id_set(named.candidate),
                        named
                            .parent
                            .map_or_else(HashSet::new, |parent| id_set(&parent.compilation)),
                    ),
                )
            })
            .collect();
    // Fingerprint lookups for the fingerprint comparisons: the write's own
    // parent and candidate indexed once, plus one lazily-built index per
    // cross-document target compilation. Move fingerprints never scan a
    // section vector.
    fn fingerprint_index<'c>(
        compilation: &'c Compilation,
    ) -> std::collections::HashMap<&'c str, &'c str> {
        compilation
            .sections
            .iter()
            .map(|section| (section.id.as_str(), section.fingerprint.as_str()))
            .collect()
    }
    let own_parent_fingerprints = candidate
        .parent
        .map(|parent| fingerprint_index(&parent.compilation));
    let own_candidate_fingerprints = fingerprint_index(candidate.compilation);
    let mut foreign_fingerprints: std::collections::HashMap<
        &DocumentRef,
        std::collections::HashMap<&str, &str>,
    > = std::collections::HashMap::new();

    // The compilation pair a target is validated against: same-document
    // targets check the write's own candidate/parent, cross-document targets
    // check the target document's pair from `named_documents` — never the
    // source document's. The lookup is inlined at the use site rather than
    // closed over, so the references keep the vector's own lifetime.

    // A tombstone is the canonical empty compilation: no sections and no
    // metadata card. It may declare `Delete` only — every other entry kind
    // requires surviving byte content and refuses with
    // `lineage_target_not_new_only`.
    let tombstone =
        candidate.compilation.sections.is_empty() && candidate.compilation.metadata.is_none();

    // `lineage_section_named_twice`: one pass over every (document, id) pair
    // any entry names — `from` first then targets — reporting each repeated
    // occurrence. Section ids are document-scoped, so the same id targeted in
    // two different documents is legal; a `from` names the candidate document.
    let mut seen: HashSet<(&DocumentRef, &str)> = HashSet::new();

    for (index, entry) in manifest.entries.iter().enumerate() {
        let (from, targets): (&str, Vec<(&DocumentRef, &str)>) = match entry {
            ManifestEntry::Rename { from, to } => (from, vec![(candidate.document, to)]),
            ManifestEntry::Move {
                from,
                target_document,
                to,
                ..
            } => (from, vec![(target_document, to)]),
            ManifestEntry::Split { from, targets } => (
                from,
                targets
                    .iter()
                    .map(|target| (&target.document, target.section.as_str()))
                    .collect(),
            ),
            ManifestEntry::Delete { from } => (from, Vec::new()),
        };

        if !parent_ids.contains(from) || candidate_ids.contains(from) {
            out.push(lineage_violation(LINEAGE_FROM_NOT_OLD_ONLY, Some(index)));
        }
        if tombstone && !matches!(entry, ManifestEntry::Delete { .. }) {
            // A tombstone may declare `Delete` only: the entry's target can
            // never be new-only in a document that carries nothing.
            out.push(lineage_violation(LINEAGE_TARGET_NOT_NEW_ONLY, Some(index)));
        } else {
            for (document, target) in &targets {
                // Absent from the target document's own candidate, or present in
                // its parent. An unnamed target document is refused on its own
                // rule below; this rule does not pile on a guess.
                let target_pair = if *document == candidate.document {
                    Some((&candidate_ids, &candidate_parent_ids))
                } else {
                    document_sets
                        .get(document)
                        .map(|(candidate_ids, parent_ids)| (candidate_ids, parent_ids))
                };
                if let Some((target_candidate_ids, target_parent_ids)) = target_pair {
                    if !target_candidate_ids.contains(target) || target_parent_ids.contains(target)
                    {
                        out.push(lineage_violation(LINEAGE_TARGET_NOT_NEW_ONLY, Some(index)));
                    }
                }
            }
        }
        let from_pair = (candidate.document, from);
        if !seen.insert(from_pair) {
            out.push(lineage_violation(LINEAGE_SECTION_NAMED_TWICE, Some(index)));
        }
        for pair in &targets {
            if !seen.insert(*pair) {
                out.push(lineage_violation(LINEAGE_SECTION_NAMED_TWICE, Some(index)));
            }
        }

        match entry {
            ManifestEntry::Split { targets, .. } => {
                if targets.len() < 2 || targets.len() > 8 {
                    out.push(lineage_violation(LINEAGE_SPLIT_OUT_OF_BOUNDS, Some(index)));
                }
                for target in targets {
                    if named(&target.document).is_none() {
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
                if named(target_document).is_none() {
                    out.push(lineage_violation(
                        LINEAGE_TARGET_UNNAMED_DOCUMENT,
                        Some(index),
                    ));
                }
                // The declared fingerprint, the parent compilation's `from`
                // section and the target document candidate's `to` section
                // must all agree: both directions prove the same equality.
                // A missing side is already refused by its own rule, so this
                // rule compares only what exists; either mismatch is one
                // violation of the one rule.
                let from_fingerprint = own_parent_fingerprints
                    .as_ref()
                    .and_then(|index| index.get(from).copied());
                if let Some(from_fingerprint) = from_fingerprint {
                    let declared_differs = to_fingerprint != from_fingerprint;
                    let target_fingerprints = if target_document == candidate.document {
                        Some(&own_candidate_fingerprints)
                    } else if let Some(named) = named(target_document) {
                        Some(
                            &*foreign_fingerprints
                                .entry(target_document)
                                .or_insert_with(|| fingerprint_index(named.candidate)),
                        )
                    } else {
                        None
                    };
                    let target_differs = target_fingerprints
                        .and_then(|index| index.get(to.as_str()))
                        .is_some_and(|fingerprint| *fingerprint != from_fingerprint);
                    if declared_differs || target_differs {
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
/// intent comes from `accepted` — the accepted lineage of **every write in
/// the same operation**, each tagged with the document that declared it.
///
/// Entries are document-scoped, so the addition row's "not a target"
/// condition spans documents: when document A moves `alpha` to `gamma` in
/// document B and both writes belong to one operation, B's classification
/// treats `gamma` as inbound and emits no `SectionAdded`, while A's
/// classification emits the source deletion. Matching on the `(document,
/// id)` pair is what keeps this sound: an entry declared by A can never
/// suppress or capture an unrelated same-id deletion in B. Pure.
///
pub fn classify(
    document: &DocumentRef,
    parent: Option<&crate::lineage::ParentCompilation>,
    candidate: &Compilation,
    accepted: &[AcceptedWrite<'_>],
) -> Vec<SectionEvent> {
    let mut events = Vec::new();
    // Sections and target pairs indexed once per call, lookup only — never
    // iterated for output, so event order is document/parent order alone.
    let candidate_ids: HashSet<&str> = candidate
        .sections
        .iter()
        .map(|section| section.id.as_str())
        .collect();
    let parent_index: std::collections::HashMap<&str, usize> =
        parent.map_or_else(std::collections::HashMap::new, |parent| {
            parent
                .compilation
                .sections
                .iter()
                .enumerate()
                .map(|(index, section)| (section.id.as_str(), index))
                .collect()
        });
    let candidate_index: std::collections::HashMap<&str, usize> = candidate
        .sections
        .iter()
        .enumerate()
        .map(|(index, section)| (section.id.as_str(), index))
        .collect();
    // Every (document, id) pair any accepted entry targets, built once. A
    // rename targets its declaring write's own document.
    let target_pairs: HashSet<(&DocumentRef, &str)> = accepted
        .iter()
        .flat_map(|write| {
            write
                .lineage
                .entries
                .iter()
                .flat_map(move |entry| match entry {
                    ValidatedEntry::Rename { to, .. } => {
                        vec![(write.document, to.as_str())]
                    }
                    ValidatedEntry::Move {
                        target_document,
                        to,
                        ..
                    } => vec![(target_document, to.as_str())],
                    ValidatedEntry::Split { targets, .. } => targets
                        .iter()
                        .map(|target| (&target.document, target.section.as_str()))
                        .collect(),
                    ValidatedEntry::Delete { .. } => Vec::new(),
                })
        })
        .collect();
    let parent_compilation = parent.map(|parent| &parent.compilation);

    let parent_section = |id: &str| {
        parent_compilation.and_then(|compilation| {
            parent_index
                .get(id)
                .map(|index| &compilation.sections[*index])
        })
    };
    let candidate_section = |id: &str| {
        candidate_index
            .get(id)
            .map(|index| &candidate.sections[*index])
    };
    // The candidate document's own accepted entries indexed by `from` once:
    // entries are document-scoped, so an entry some other document declared
    // never appears here at all.
    let own_entries: std::collections::HashMap<&str, &ValidatedEntry> = accepted
        .iter()
        .filter(|write| write.document == document)
        .flat_map(|write| {
            write.lineage.entries.iter().map(|entry| {
                let from = match entry {
                    ValidatedEntry::Rename { from, .. }
                    | ValidatedEntry::Move { from, .. }
                    | ValidatedEntry::Split { from, .. }
                    | ValidatedEntry::Delete { from } => from.as_str(),
                };
                (from, entry)
            })
        })
        .collect();
    let entry_for = |from: &str| own_entries.get(from).copied();
    // True when the id is a target of some accepted entry *for this
    // document* — from any write in the operation, the document's own or
    // another's. A target is an identity succession, never an addition.
    let is_target = |id: &str| target_pairs.contains(&(document, id));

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
            if candidate_ids.contains(section.id.as_str()) {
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
