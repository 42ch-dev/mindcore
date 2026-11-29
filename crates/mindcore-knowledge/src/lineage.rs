//! The write-gate lineage DTOs.
//!
//! Every shape mirrors `specs/architecture/lineage-validator.md` § Input/Output
//! DTOs verbatim: `WriteCandidate` borrows everything, no input is owned by the
//! validator and no input is invented. `Violation` itself is the seam's
//! existing type (`mindcore_spi::knowledge::Violation`); it is not repeated
//! here.

use mindcore_spi::knowledge::{Compilation, DocumentRef, DocumentVersion};

/// One write as the gate hands it to the validator.
pub struct WriteCandidate<'a> {
    /// The document being written.
    pub document: &'a DocumentRef,
    /// The caller-composed path relative to the admitted root: the validator
    /// compares tenant-relative paths on both sides, never absolute tree
    /// paths — root composition belongs to S4.
    pub expected_path: Option<&'a str>,
    /// The candidate's compilation at the compiler version in use.
    pub compilation: &'a Compilation,
    /// The previous version's compilation, or `None` for a create.
    pub parent: Option<&'a ParentCompilation>,
    /// The operation's declared lineage, when the write changes an identity.
    pub manifest: Option<&'a LineageManifest>,
    /// Every document this operation names, each with its parent compilation (when it
    /// exists) and its submitted candidate compilation. The write's own document is
    /// always present; cross-document move/split targets are validated against the
    /// target document's own parent/candidate pair, never the source document's.
    pub named_documents: &'a [NamedDocument<'a>],
    /// What the document has ever carried.
    pub id_history: &'a IdHistory,
}

/// The previous version of the candidate document, compiled at the same
/// compiler version.
pub struct ParentCompilation {
    pub version: DocumentVersion,
    pub compilation: Compilation,
}

/// One document an operation names, with the evidence validation needs for it.
pub struct NamedDocument<'a> {
    pub document: &'a DocumentRef,
    /// The target document's previous compilation, or `None` for a create.
    pub parent: Option<&'a ParentCompilation>,
    /// The target document's submitted candidate compilation.
    pub candidate: &'a Compilation,
}

/// Section ids this document has already used. Both lists are deduplicated and
/// carry no order.
pub struct IdHistory {
    /// Every section id any ancestor version of this document carried.
    pub carried: Vec<String>,
    /// Every section id a retained lineage record names as a target in this document.
    pub targeted: Vec<String>,
}

/// The operation's declared lineage, as the request states it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineageManifest {
    pub operation_id: String,
    pub entries: Vec<ManifestEntry>,
}

/// One declared identity change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ManifestEntry {
    Rename {
        from: String,
        to: String,
    },
    Move {
        from: String,
        target_document: DocumentRef,
        to: String,
        to_fingerprint: String,
    },
    Split {
        from: String,
        targets: Vec<SplitTarget>,
    },
    Delete {
        from: String,
    },
}

/// One document/section pair a split produces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitTarget {
    pub document: DocumentRef,
    pub section: String,
}

/// The validator's verdict: two disjoint refusal lists, plus the validated
/// lineage only when both lists are empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Validation {
    /// Refusals anchored in the candidate's bytes.
    pub violations: Vec<mindcore_spi::knowledge::Violation>,
    /// Refusals anchored in the manifest, which has no bytes in the candidate.
    pub lineage: Vec<LineageViolation>,
    /// Present only when both refusal lists are empty.
    pub accepted: Option<AcceptedLineage>,
}

/// A manifest-anchored refusal. It carries no byte range because the manifest
/// has no bytes in the candidate, and a fabricated `0..0` span would be a lie
/// a caller cannot distinguish from a real one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineageViolation {
    pub rule: &'static str,
    /// Index into `LineageManifest.entries`, or `None` for a manifest-level refusal.
    pub entry: Option<usize>,
    pub message: String,
}

/// The validated lineage of an accepted write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedLineage {
    pub operation_id: String,
    /// True when any entry targets another document.
    pub cross_document: bool,
    pub entries: Vec<ValidatedEntry>,
}

/// One write's accepted lineage plus the document that declared it. Entries
/// are document-scoped: their `from` ids name sections of `document`, never
/// bare ids. `classify` receives one of these per write in the operation, so
/// an inbound cross-document target is visible to the destination write's
/// classification and a foreign entry can never capture an unrelated same-id
/// deletion.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcceptedWrite<'a> {
    pub document: &'a DocumentRef,
    pub lineage: &'a AcceptedLineage,
}

/// One validated identity change. `Move` drops the declared fingerprint:
/// validation has already proven it, so the accepted form carries the fact,
/// not the evidence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidatedEntry {
    Rename {
        from: String,
        to: String,
    },
    Move {
        from: String,
        target_document: DocumentRef,
        to: String,
    },
    Split {
        from: String,
        targets: Vec<SplitTarget>,
    },
    Delete {
        from: String,
    },
}

/// One classification event over a parent/candidate pair.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SectionEvent {
    SectionAdded {
        id: String,
    },
    SectionModified {
        id: String,
    },
    SectionDeleted {
        id: String,
        /// A declared delete, not an inferred removal.
        intentional: bool,
        /// True when every successor has an equal fingerprint, so the anchor can
        /// be repaired without a human decision.
        auto_repairable: bool,
        successors: Vec<Successor>,
    },
    SectionSplit {
        from: String,
        successors: Vec<Successor>,
    },
}

/// One successor of a deleted or split section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Successor {
    pub document: DocumentRef,
    pub section: String,
}
