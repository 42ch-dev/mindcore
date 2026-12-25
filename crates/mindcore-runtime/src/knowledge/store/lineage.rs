//! The retained lineage record at `lineage/<op>`.
//!
//! One JSON blob in one record commit: the seam's `LineageRecord`, serialised as
//! `{"operation_id", "bindings": [{"document": {"collection", "entry_id"}, "from_section",
//! "to_section", "kind", "target"?}]}`. `kind` is required and `target` is written only for a move
//! or a split: §3.4 forbids a reader to recover the kind from the binding's shape, so a record
//! without one is refused rather than guessed. The record commit uses the fixed identity and
//! timestamp zero, so the same record content yields the same object id and a retried write is
//! idempotent.
//!
//! The ref is deleted never. A record written for an operation that never decides
//! is retained too: it is one small object, and no attempt is recorded on it to
//! make collection possible. Such a record declares nothing, because it never
//! described a publication: the declaration a reader honours is the one whose
//! operation settled (`settled_outcome`), which is the filter `evidence_for` applies.
//!
//! Task 3 adds the guard that a decided operation id may not acquire a record
//! afterwards; nothing here can decide a batch yet.

use mindcore_spi::knowledge::{
    DocumentRef, KnowledgeError, LineageBinding, LineageKind, LineageRecord,
};
use serde::{Deserialize, Serialize};

use super::objects;
use super::{refs, Cas, Precondition, Repo};

#[derive(Serialize, Deserialize)]
struct StoredRecord {
    operation_id: String,
    bindings: Vec<StoredBinding>,
}

#[derive(Serialize, Deserialize)]
struct StoredBinding {
    document: StoredDocument,
    from_section: String,
    to_section: String,
    /// Required: a record written before this member existed cannot be classified, and §3.4 forbids
    /// inferring a kind from the binding's shape.
    kind: String,
    /// Present only for a move or a split.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    target: Option<StoredDocument>,
}

#[derive(Serialize, Deserialize)]
struct StoredDocument {
    collection: String,
    entry_id: String,
}

impl StoredRecord {
    fn of(record: &LineageRecord) -> Self {
        Self {
            operation_id: record.operation_id.clone(),
            bindings: record
                .bindings
                .iter()
                .map(|binding| StoredBinding {
                    document: StoredDocument {
                        collection: binding.document.collection.clone(),
                        entry_id: binding.document.entry_id.clone(),
                    },
                    from_section: binding.from_section.clone(),
                    to_section: binding.to_section.clone(),
                    kind: binding.kind.as_str().to_string(),
                    target: binding.target.as_ref().map(|target| StoredDocument {
                        collection: target.collection.clone(),
                        entry_id: target.entry_id.clone(),
                    }),
                })
                .collect(),
        }
    }

    fn into_record(self) -> Result<LineageRecord, KnowledgeError> {
        let mut bindings = Vec::with_capacity(self.bindings.len());
        for binding in self.bindings {
            let Some(kind) = LineageKind::parse(&binding.kind) else {
                return Err(KnowledgeError::ProviderFailed(format!(
                    "lineage record {} names the kind {:?}, which this build does not write",
                    self.operation_id, binding.kind
                )));
            };
            bindings.push(LineageBinding {
                document: DocumentRef {
                    collection: binding.document.collection,
                    entry_id: binding.document.entry_id,
                },
                from_section: binding.from_section,
                to_section: binding.to_section,
                kind,
                target: binding.target.map(|target| DocumentRef {
                    collection: target.collection,
                    entry_id: target.entry_id,
                }),
            });
        }
        Ok(LineageRecord {
            operation_id: self.operation_id,
            bindings,
        })
    }
}

/// Refuses a record whose bindings do not satisfy their kind's rules (§3.5).
///
/// The rules are the writer's to enforce: a reader may not infer a kind from the binding's shape, and a
/// stored record is permanent — it is never deleted, so a wrong binding persisted now is wrong for
/// the store's life and a decided operation cannot be corrected. Every violation is `InvalidDocument`
/// naming the section, so the refusal is a caller error rather than a store fault.
pub(crate) fn validate_shape(record: &LineageRecord) -> Result<(), KnowledgeError> {
    let invalid = |detail: String| KnowledgeError::InvalidDocument(detail);
    let context =
        |detail: String| invalid(format!("lineage record {} {detail}", record.operation_id));
    // One kind per source section, so a section carries one declaration and the classification is
    // unambiguous. `Rename + Delete` on one section is the case a reader would otherwise refuse.
    let mut kinds: std::collections::BTreeMap<(&str, &str, &str), LineageKind> =
        std::collections::BTreeMap::new();
    // A split's successors: one successor per (target document, target section), so two same-named
    // sections in different targets are legal and one target repeated is not.
    let mut successors: std::collections::BTreeSet<(&str, &str, &str, &str, &str, &str)> =
        std::collections::BTreeSet::new();
    // How many bindings each source section contributes, which fixes each kind's arity.
    let mut counts: std::collections::BTreeMap<(&str, &str, &str), usize> =
        std::collections::BTreeMap::new();

    for binding in &record.bindings {
        if binding.from_section.is_empty() {
            return Err(context(
                "has a binding with an empty from_section".to_string(),
            ));
        }
        match (binding.kind, &binding.target) {
            (LineageKind::Move | LineageKind::Split, None) => {
                return Err(context(format!(
                    "declares {} of section {} with no target document",
                    binding.kind.as_str(),
                    binding.from_section
                )))
            }
            (LineageKind::Rename | LineageKind::Delete, Some(_)) => {
                return Err(context(format!(
                    "declares {} of section {} with a target document; only a move and a split \
                     name one",
                    binding.kind.as_str(),
                    binding.from_section
                )))
            }
            (LineageKind::Delete, None) if !binding.to_section.is_empty() => {
                return Err(context(format!(
                    "declares a delete of section {} with a successor",
                    binding.from_section
                )))
            }
            (LineageKind::Supersedes, _) if binding.to_section.is_empty() => {
                return Err(context(format!(
                    "declares a supersede of section {} with no successor section",
                    binding.from_section
                )))
            }
            _ => {}
        }

        let section = (
            binding.document.collection.as_str(),
            binding.document.entry_id.as_str(),
            binding.from_section.as_str(),
        );
        match kinds.get(&section) {
            Some(kind) if *kind != binding.kind => {
                return Err(context(format!(
                    "declares section {} as both {} and {}; one section carries one kind",
                    binding.from_section,
                    kind.as_str(),
                    binding.kind.as_str()
                )))
            }
            Some(_) => {}
            None => {
                kinds.insert(section, binding.kind);
            }
        }
        *counts.entry(section).or_insert(0) += 1;

        if binding.kind == LineageKind::Split {
            let target = binding
                .target
                .as_ref()
                .expect("the shape check above admitted only a target-carrying kind");
            if !successors.insert((
                binding.document.collection.as_str(),
                binding.document.entry_id.as_str(),
                binding.from_section.as_str(),
                target.collection.as_str(),
                target.entry_id.as_str(),
                binding.to_section.as_str(),
            )) {
                return Err(context(format!(
                    "declares section {} split twice into {}/{}",
                    binding.from_section, target.entry_id, binding.to_section
                )));
            }
        }
    }

    // A rename, a move and a delete replace one section with one successor; a split names two or
    // more, and one is not a split.
    for (section, kind) in &kinds {
        let count = counts.get(section).copied().unwrap_or(0);
        let legal = match kind {
            LineageKind::Split => count >= 2,
            LineageKind::Rename
            | LineageKind::Move
            | LineageKind::Delete
            | LineageKind::Supersedes => count == 1,
        };
        if !legal {
            let expected = if *kind == LineageKind::Split {
                "two or more successors".to_string()
            } else {
                "exactly one binding".to_string()
            };
            return Err(context(format!(
                "declares {} of section {} with {count} bindings; a {} takes {expected}",
                kind.as_str(),
                section.2,
                kind.as_str()
            )));
        }
    }
    Ok(())
}

/// `write_lineage`: an identical record is idempotent, a different one conflicts.
pub fn write(repo: &Repo, record: &LineageRecord) -> Result<(), KnowledgeError> {
    // The decision check and the record's own ref create must be one step. A batch
    // decides under this same operation fence, so a writer that observed "no
    // decision" cannot pause and create `lineage/<op>` after a batch decided.
    // The seam carries no shape: a lineage record's `operation_id` is a bare 018 id, never a
    // principal-qualified one. Parsing it would silently redirect a digest-shaped bare id.
    let operation = refs::OperationId::bare(&record.operation_id)?;
    let _fence = super::stage::OperationFence::acquire(repo, &operation)?;
    write_fenced(repo, record, &operation)
}

/// The body of [`write`] with the caller already holding the operation's fence.
///
/// [`require_stored`] is called from inside a batch, which holds the fence itself, so
/// it must not try to take it again: the lock is not re-entrant and the second
/// acquire would block on the first.
fn write_fenced(
    repo: &Repo,
    record: &LineageRecord,
    operation: &refs::OperationId,
) -> Result<(), KnowledgeError> {
    // The shape is proved here, before the blob exists and before a batch can consume
    // the record: a record is never deleted, so a wrong binding persisted now is wrong
    // for the store's life and a decided operation cannot be corrected.
    validate_shape(record)?;
    // The point a race test needs: after the decision read, before the record's ref
    // is created. It sits outside the fence, so removing the fence does not remove the
    // hook a test synchronises on — the hook stays reachable and the failure becomes
    // the late record. The read below is the one the fence makes conclusive.
    #[cfg(test)]
    if !decided_of(repo, operation)? {
        // Parks: the test holds the writer here, inside its operation fence, until the
        // contender has been seen contending. Signalling without waiting would let the
        // writer finish before the batch ever tried the lock, which is scheduling
        // dependent and can pass without the fence.
        super::stage::gate::wait(&super::stage::decision_gate_key(&record.operation_id));
    }
    // A decided operation id may not acquire a record afterwards: the record must be
    // stored before the decision, so attaching one late would describe a decision that
    // never saw it. Re-read after the gate, which is what the fence protects.
    if decided_of(repo, operation)? {
        return Err(KnowledgeError::AlreadyExists(record.operation_id.clone()));
    }
    if let Some(existing) = read_of(repo, operation)? {
        return if existing == *record {
            Ok(())
        } else {
            Err(KnowledgeError::AlreadyExists(record.operation_id.clone()))
        };
    }
    let bytes = serde_json::to_vec(&StoredRecord::of(record)).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("serialising lineage record: {error}"))
    })?;
    let blob = repo
        .local()
        .write_blob(&bytes)
        .map_err(|error| KnowledgeError::ProviderFailed(error.to_string()))?
        .detach();
    // One blob at the leaf `lineage.json`, so the record commit's tree carries the
    // record and nothing else.
    let tree = objects::single_entry_tree(&repo.local(), "lineage.json", blob)?;
    let commit = objects::record_commit_with_tree(&repo.local(), "mindcore lineage\n", tree)?;
    match repo.cas_create(&refs::lineage_of(operation)?, commit)? {
        Cas::Applied => Ok(()),
        // A concurrent writer of the same id: an identical record is still the
        // idempotent answer, a different one is the conflict.
        Cas::Refused(Precondition::Exists) => match read_of(repo, operation)? {
            Some(existing) if existing == *record => Ok(()),
            _ => Err(KnowledgeError::AlreadyExists(record.operation_id.clone())),
        },
        Cas::Refused(other) => Err(super::stage::busy(other)),
    }
}

/// Whether `operation` already decided a batch or settled one.
pub(crate) fn decided(repo: &Repo, operation: &refs::OperationId) -> Result<bool, KnowledgeError> {
    decided_of(repo, operation)
}

/// [`decided`] for a shape-carrying id.
fn decided_of(repo: &Repo, operation: &refs::OperationId) -> Result<bool, KnowledgeError> {
    Ok(repo.read_ref(&refs::batch_of(operation)?)?.is_some()
        || repo.read_ref(&refs::settled_of(operation)?)?.is_some())
}

/// The precondition a batch's step 9 states: the record must be stored, and it must
/// be exactly the one the caller named.
///
/// The seam's `write_lineage` already refuses a conflicting record and is idempotent
/// for an identical one, so writing through it is that check plus persistence. A
/// record that names an already-decided operation id is refused there for the same
/// reason a direct call is: the decision never used it.
///
/// `operation` is the batch's own typed id: the record's `operation_id` field is the caller's
/// spelling of it (checked equal by the batch) and is never parsed for shape.
pub fn require_stored(
    repo: &Repo,
    record: &LineageRecord,
    operation: &refs::OperationId,
) -> Result<(), KnowledgeError> {
    write_fenced(repo, record, operation)
}

/// `lineage`: the retained record, or `None` when the operation has none.
pub fn read(repo: &Repo, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
    // The seam string is a bare id (018 layout); it is never parsed as a qualified one.
    let operation = refs::OperationId::bare(operation_id)?;
    read_of(repo, &operation)
}

/// Reads a retained bare lineage record directly from a read-only `gix::Repository`.
pub(crate) fn read_local(
    local: &gix::Repository,
    operation_id: &str,
) -> Result<Option<LineageRecord>, KnowledgeError> {
    let operation = refs::OperationId::bare(operation_id)?;
    let name = refs::lineage_of(&operation)?;
    let Some(commit) = super::read_ref(local, &name)? else {
        return Ok(None);
    };
    let bytes = objects::read_record_bytes(local, &name, commit)?;
    let stored: StoredRecord = serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("lineage record {name}: {error}"))
    })?;
    Ok(Some(stored.into_record()?))
}

/// [`read`] for a shape-carrying id: the concrete qualified path's idempotent read.
///
/// The batch uses this under its operation fence to read the declaration a `record: None`
/// publication would activate; it must never rebuild the id from a string, because a qualified
/// key contains `/` and `OperationId::bare` would name a different operation.
pub(crate) fn read_of(
    repo: &Repo,
    operation: &refs::OperationId,
) -> Result<Option<LineageRecord>, KnowledgeError> {
    Ok(read_of_ref(repo, &refs::lineage_of(operation)?)?.map(|(_, record)| record))
}

/// The record one already-enumerated ref holds, with the name it was found at.
///
/// The name comes from a listing and is never rebuilt from the record's string: a bare and a
/// qualified operation spell one and two ref segments, and `OperationId::bare` on a qualified
/// record's `operation_id` names a different operation — one that never settled.
fn read_of_ref(repo: &Repo, name: &str) -> Result<Option<(String, LineageRecord)>, KnowledgeError> {
    let Some(commit) = repo.read_ref(name)? else {
        return Ok(None);
    };
    let bytes = objects::read_record_bytes(&repo.local(), name, commit)?;
    let stored: StoredRecord = serde_json::from_slice(&bytes).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("lineage record {name}: {error}"))
    })?;
    Ok(Some((name.to_string(), stored.into_record()?)))
}

/// Every retained lineage record, each with the ref name the enumeration found it at.
///
/// Discovery is this listing and not a commit trailer (compass D20): the write gate composes no
/// `Lineage-Op` line, and the record is the copy that survives reference surgery and garbage
/// collection. The name travels with the record because the operation's shape — bare or
/// principal-qualified — is the ref's segment count, which the record's `operation_id` string no
/// longer carries.
pub fn retained(repo: &Repo) -> Result<Vec<(String, LineageRecord)>, KnowledgeError> {
    let mut found = Vec::new();
    for (name, _) in repo.list_refs(&format!("{}/lineage/", refs::ROOT))? {
        // A name this build cannot shape is not a record it can classify, and skipping it silently
        // would drop a qualified operation's declarations. The namespace holds only records this
        // store wrote, so a name it cannot shape is a desync.
        if refs::operation_of(&name, "lineage").is_none() {
            return Err(KnowledgeError::ProviderFailed(format!(
                "{name} is not a lineage record this store writes"
            )));
        }
        if let Some(record) = read_of_ref(repo, &name)? {
            found.push(record);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(kind: LineageKind, target: Option<DocumentRef>) -> LineageBinding {
        LineageBinding {
            document: DocumentRef {
                collection: "mind_wren".to_owned(),
                entry_id: "spec.source".to_owned(),
            },
            from_section: "alpha".to_owned(),
            to_section: "beta".to_owned(),
            kind,
            target,
        }
    }

    fn document(entry_id: &str) -> DocumentRef {
        DocumentRef {
            collection: "mind_wren".to_owned(),
            entry_id: entry_id.to_owned(),
        }
    }

    /// Every kind and both `target` shapes survive the stored form, because the reader may not
    /// recover either from `(from_section, to_section)`.
    ///
    /// Mutation: drop `kind` from `StoredBinding` and the deserialised record carries no declaration
    /// at all; drop `target` and the move above resolves against the wrong document.
    #[test]
    fn the_stored_form_keeps_the_kind_and_the_target() {
        let record = LineageRecord {
            operation_id: "op-round-trip".to_owned(),
            bindings: vec![
                binding(LineageKind::Rename, None),
                binding(LineageKind::Move, Some(document("spec.target"))),
                binding(LineageKind::Split, Some(document("spec.split"))),
                binding(LineageKind::Delete, None),
            ],
        };
        let stored = StoredRecord::of(&record);
        let json = serde_json::to_value(&stored).expect("the record serialises");
        assert_eq!(json["bindings"][0]["kind"], "rename");
        assert!(
            json["bindings"][0].get("target").is_none(),
            "a rename names no target"
        );
        assert_eq!(json["bindings"][1]["kind"], "move");
        assert_eq!(json["bindings"][1]["target"]["entry_id"], "spec.target");
        let decoded: StoredRecord = serde_json::from_value(json).expect("the record decodes");
        assert_eq!(decoded.into_record().expect("a stored kind"), record);
    }

    /// A record written before this member existed is a desync, not a cue to guess a kind.
    ///
    /// Mutation: add `#[serde(default)]` to `StoredBinding::kind` and this decode succeeds with a
    /// fabricated classification.
    #[test]
    fn a_record_without_a_kind_is_refused_rather_than_guessed() {
        let legacy = serde_json::json!({
            "operation_id": "op-legacy",
            "bindings": [{
                "document": {"collection": "mind_wren", "entry_id": "spec.source"},
                "from_section": "alpha",
                "to_section": "beta",
            }],
        });
        let error = match serde_json::from_value::<StoredRecord>(legacy) {
            Ok(_) => panic!("a binding without a kind is refused"),
            Err(error) => error,
        };
        assert!(
            error.to_string().contains("kind"),
            "the refusal names the missing member, got {error}"
        );
    }

    /// A kind this build does not write refuses the whole record instead of dropping the binding,
    /// which would silently erase the declaration the classification depends on.
    ///
    /// Mutation: skip an unparsable binding and the record reads back with fewer declarations.
    #[test]
    fn an_unknown_kind_refuses_the_record() {
        let future = serde_json::json!({
            "operation_id": "op-future",
            "bindings": [{
                "document": {"collection": "mind_wren", "entry_id": "spec.source"},
                "from_section": "alpha",
                "to_section": "beta",
                "kind": "merge",
            }],
        });
        let stored: StoredRecord = serde_json::from_value(future).expect("the shape decodes");
        match stored.into_record() {
            Ok(record) => panic!("an unknown kind must refuse, got {record:?}"),
            Err(error) => assert!(
                error.to_string().contains("merge"),
                "the refusal names the kind, got {error}"
            ),
        }
    }

    /// The enumeration lists every retained record with the ref it lives at, and a
    /// principal-qualified operation keeps its two-segment name — the record's own string cannot
    /// recover it.
    ///
    /// Mutation: rebuild the name from `record.operation_id` and the qualified row reads as a
    /// one-segment ref naming an operation that never settled.
    #[tokio::test]
    async fn the_enumeration_names_each_record_by_its_own_ref() {
        let dir = tempfile::tempdir().expect("a private temporary root");
        let repo = Repo::init(dir.path()).expect("a bare repository");
        let mut deletion = binding(LineageKind::Delete, None);
        deletion.to_section = String::new();
        let bare = LineageRecord {
            operation_id: "op-bare".to_owned(),
            bindings: vec![deletion],
        };
        write(&repo, &bare).expect("the bare record");

        // The qualified record is placed through the typed path: its ref is the two-segment one the
        // batch composes, which `write`'s bare spelling cannot produce.
        let operation = refs::operation_id("peer.acme", "request-7").expect("a qualified id");
        let qualified = LineageRecord {
            operation_id: operation.key(),
            bindings: vec![binding(LineageKind::Move, Some(document("spec.target")))],
        };
        write_fenced(&repo, &qualified, &operation).expect("the qualified record");

        let bare_ref =
            refs::lineage_of(&refs::OperationId::bare("op-bare").expect("a bare id")).expect("ref");
        let qualified_ref = refs::lineage_of(&operation).expect("ref");
        assert_eq!(
            qualified_ref.matches('/').count(),
            "refs/mindcore/lineage/".matches('/').count() + 1,
            "the qualified ref carries two operation segments"
        );

        let found = retained(&repo).expect("the enumeration");
        assert_eq!(
            found,
            vec![(bare_ref, bare), (qualified_ref.clone(), qualified.clone()),],
            "each record is named by the ref the enumeration found it at"
        );
        for (name, _) in &found {
            assert!(
                refs::operation_of(name, "lineage").is_some(),
                "{name} is a lineage ref"
            );
        }
        assert!(
            found.iter().any(|(name, record)| name == &qualified_ref
                && record.operation_id == qualified.operation_id),
            "the qualified record is in the enumeration under its own ref"
        );
    }
}

#[cfg(test)]
mod shape_tests {
    use mindcore_spi::knowledge::{DocumentStore, StageRequest};

    use super::super::GitDocumentStore;
    use super::*;

    fn binding(kind: LineageKind, from: &str, to: &str, target: Option<&str>) -> LineageBinding {
        LineageBinding {
            document: DocumentRef {
                collection: "mind_wren".to_owned(),
                entry_id: "spec.source".to_owned(),
            },
            from_section: from.to_owned(),
            to_section: to.to_owned(),
            kind,
            target: target.map(|entry_id| DocumentRef {
                collection: "mind_wren".to_owned(),
                entry_id: entry_id.to_owned(),
            }),
        }
    }

    fn record(bindings: Vec<LineageBinding>) -> LineageRecord {
        LineageRecord {
            operation_id: "op-shape".to_owned(),
            bindings,
        }
    }

    fn refusal(bindings: Vec<LineageBinding>) -> String {
        match validate_shape(&record(bindings)) {
            Ok(()) => panic!("the shape must be refused"),
            Err(KnowledgeError::InvalidDocument(message)) => message,
            Err(other) => panic!("an illegal shape is a caller error, got {other}"),
        }
    }

    /// A `Supersedes` binding names exactly one successor. The write refuses a missing or a
    /// second successor before the record exists, so nothing is published for the parser to undo.
    #[test]
    fn a_supersede_needs_exactly_one_successor() {
        let missing = refusal(vec![binding(LineageKind::Supersedes, "alpha", "", None)]);
        assert!(missing.contains("with no successor section"), "{missing}");

        let multiple = refusal(vec![
            binding(LineageKind::Supersedes, "alpha", "beta", None),
            binding(LineageKind::Supersedes, "alpha", "gamma", None),
        ]);
        assert!(multiple.contains("exactly one binding"), "{multiple}");
    }

    /// A same-document supersede settles with no target: the source-first index names the source
    /// document itself as the successor's document, so the write admits the binding targetless.
    #[test]
    fn a_same_document_supersede_settles_without_a_target() {
        assert_eq!(
            validate_shape(&record(vec![binding(
                LineageKind::Supersedes,
                "alpha",
                "beta",
                None
            )])),
            Ok(())
        );
    }

    /// Every legal shape passes and every illegal one is refused, at the write and not at the read.
    ///
    /// Mutation: drop the `Move | Split, None` arm and a move with no target is persisted, where no
    /// later correction is possible because a record is never deleted.
    #[test]
    fn the_writer_refuses_a_binding_that_contradicts_its_kind() {
        assert_eq!(
            validate_shape(&record(vec![
                binding(LineageKind::Rename, "alpha", "beta", None),
                binding(LineageKind::Move, "moved", "beta", Some("spec.target")),
                binding(LineageKind::Split, "split", "one", Some("spec.north")),
                binding(LineageKind::Split, "split", "two", Some("spec.south")),
                binding(LineageKind::Delete, "gone", "", None),
            ])),
            Ok(()),
            "every legal shape of the four kinds passes"
        );

        let no_target = refusal(vec![binding(LineageKind::Move, "alpha", "beta", None)]);
        assert!(no_target.contains("with no target document"), "{no_target}");
        let split_targetless = refusal(vec![binding(LineageKind::Split, "alpha", "one", None)]);
        assert!(
            split_targetless.contains("with no target document"),
            "{split_targetless}"
        );
        let rename_with_target = refusal(vec![binding(
            LineageKind::Rename,
            "alpha",
            "beta",
            Some("spec.x"),
        )]);
        assert!(
            rename_with_target.contains("only a"),
            "{rename_with_target}"
        );
        let delete_with_target = refusal(vec![binding(
            LineageKind::Delete,
            "alpha",
            "beta",
            Some("spec.x"),
        )]);
        assert!(
            delete_with_target.contains("only a"),
            "{delete_with_target}"
        );
        let delete_with_successor =
            refusal(vec![binding(LineageKind::Delete, "alpha", "beta", None)]);
        assert!(
            delete_with_successor.contains("with a successor"),
            "{delete_with_successor}"
        );
        let empty_from = refusal(vec![binding(LineageKind::Rename, "", "beta", None)]);
        assert!(empty_from.contains("empty from_section"), "{empty_from}");
        let rename_arity = refusal(vec![
            binding(LineageKind::Rename, "alpha", "beta", None),
            binding(LineageKind::Rename, "alpha", "gamma", None),
        ]);
        assert!(
            rename_arity.contains("exactly one binding"),
            "{rename_arity}"
        );
        let repeated_split_successor = refusal(vec![
            binding(LineageKind::Split, "alpha", "one", Some("spec.north")),
            binding(LineageKind::Split, "alpha", "one", Some("spec.north")),
        ]);
        assert!(
            repeated_split_successor.contains("twice into"),
            "{repeated_split_successor}"
        );
    }

    /// One section carries one kind: a rename and a delete for `alpha` is one section with two
    /// declarations, which no reader could classify.
    ///
    /// Mutation: key the kind map on `(section, to_section)` as before. The record is then refused by
    /// the **arity** rule instead — `alpha` carries two bindings for a rename, which a rename may not —
    /// so this case still fails, but on the message: the "one section carries one kind" clause is
    /// what the assertion names, and that is what disappears.
    #[test]
    fn two_kinds_for_one_section_are_refused() {
        let mixed = refusal(vec![
            binding(LineageKind::Rename, "alpha", "beta", None),
            binding(LineageKind::Delete, "alpha", "", None),
        ]);
        assert!(mixed.contains("one section carries one kind"), "{mixed}");
        assert!(mixed.contains("rename"), "{mixed}");
        assert!(mixed.contains("delete"), "{mixed}");
    }

    /// A split's successor is identified by `(target document, target section)`: the same section id
    /// in two targets is two successors, one target may hold two different successors, and the same
    /// pair declared twice is the duplicate.
    ///
    /// Mutation: leave the target out of the successor key and the cross-document case below is
    /// refused as a duplicate.
    #[test]
    fn a_split_is_unique_within_its_target_document() {
        assert_eq!(
            validate_shape(&record(vec![
                binding(LineageKind::Split, "alpha", "shared", Some("spec.north")),
                binding(LineageKind::Split, "alpha", "shared", Some("spec.south")),
            ])),
            Ok(()),
            "the same section id in two targets is two successors"
        );
        assert_eq!(
            validate_shape(&record(vec![
                binding(LineageKind::Split, "alpha", "one", Some("spec.north")),
                binding(LineageKind::Split, "alpha", "two", Some("spec.north")),
            ])),
            Ok(()),
            "one target may hold two different successors"
        );

        let repeated = refusal(vec![
            binding(LineageKind::Split, "alpha", "one", Some("spec.north")),
            binding(LineageKind::Split, "alpha", "one", Some("spec.north")),
        ]);
        assert!(
            repeated.contains("split twice into spec.north"),
            "{repeated}"
        );
    }

    /// A one-successor split is not a split, and a successor-less rename is not a rename.
    ///
    /// Mutation: accept a one-binding split and `section_split` claims a fan-out that never happened.
    #[test]
    fn each_kind_has_its_own_arity() {
        let single_split = refusal(vec![binding(
            LineageKind::Split,
            "alpha",
            "one",
            Some("spec.north"),
        )]);
        assert!(
            single_split.contains("two or more successors"),
            "{single_split}"
        );
        for (kind, target) in [
            (LineageKind::Rename, None),
            (LineageKind::Move, Some("spec.target")),
        ] {
            let doubled = refusal(vec![
                binding(kind, "alpha", "one", target),
                binding(kind, "alpha", "two", target),
            ]);
            assert!(
                doubled.contains("exactly one binding"),
                "{kind:?}: {doubled}"
            );
        }
        assert_eq!(
            validate_shape(&record(vec![
                binding(LineageKind::Rename, "alpha", "beta", None),
                binding(LineageKind::Move, "moved", "beta", Some("spec.target")),
                binding(LineageKind::Split, "split", "one", Some("spec.north")),
                binding(LineageKind::Split, "split", "two", Some("spec.south")),
                binding(LineageKind::Delete, "gone", "", None),
            ])),
            Ok(()),
            "one binding per non-split kind and two for the split"
        );
    }

    /// The refusal happens before anything is stored: no blob, no ref, and a batch that names the
    /// record never decides.
    ///
    /// Mutation: validate in `read_of` only and this write succeeds, leaving a permanent wrong
    /// record that a decided operation can never correct.
    #[tokio::test]
    async fn an_illegal_record_is_refused_before_the_blob_is_written() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = DocumentRef {
            collection: "mind_wren".to_owned(),
            entry_id: "spec.source".to_owned(),
        };
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.source",
                bytes: b"# S\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");

        let illegal = record(vec![binding(LineageKind::Move, "alpha", "beta", None)]);
        match store.write_lineage(&illegal).await {
            Err(KnowledgeError::InvalidDocument(message)) => {
                assert!(message.contains("no target document"), "{message}")
            }
            other => panic!("the write must refuse the shape, got {other:?}"),
        }
        assert_eq!(
            store.lineage("op-shape").await.expect("lineage read"),
            None,
            "nothing was stored"
        );

        match store
            .publish_batch(
                "op-shape",
                &attempt,
                std::slice::from_ref(&candidate),
                Some(&illegal),
                false,
            )
            .await
        {
            Err(KnowledgeError::InvalidDocument(message)) => {
                assert!(message.contains("no target document"), "{message}")
            }
            other => panic!("the batch must refuse the shape, got {other:?}"),
        }
        assert!(
            !store
                .has_batch(&refs::OperationId::bare("op-shape").expect("a bare id"))
                .expect("decision"),
            "no decision ref was created"
        );
        assert!(
            store.head(&document).await.expect("head").is_none(),
            "no head moved"
        );
    }

    /// A `Supersedes` binding with no successor or with two successor sections is refused by both
    /// the record write and the batch, and nothing is stored: no lineage record, no batch decision,
    /// no head move. The same shape check the record write runs is the one the batch runs, so a
    /// refused record can never ride a batch that decides.
    #[tokio::test]
    async fn a_refused_supersede_publishes_nothing_through_the_record_or_the_batch() {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = DocumentRef {
            collection: "mind_wren".to_owned(),
            entry_id: "spec.source".to_owned(),
        };
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.source",
                bytes: b"# S\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");

        for (context, illegal) in [
            (
                "a supersede with no successor section",
                record(vec![binding(LineageKind::Supersedes, "alpha", "", None)]),
            ),
            (
                "a supersede with two successor sections",
                record(vec![
                    binding(LineageKind::Supersedes, "alpha", "beta", None),
                    binding(LineageKind::Supersedes, "alpha", "gamma", None),
                ]),
            ),
        ] {
            match store.write_lineage(&illegal).await {
                Err(KnowledgeError::InvalidDocument(message)) => {
                    assert!(
                        message.contains("no successor section")
                            || message.contains("exactly one binding"),
                        "{context}: {message}"
                    )
                }
                other => panic!("{context}: the write must refuse the shape, got {other:?}"),
            }
            assert_eq!(
                store.lineage("op-shape").await.expect("lineage read"),
                None,
                "{context}: no lineage record was stored"
            );

            match store
                .publish_batch(
                    "op-shape",
                    &attempt,
                    std::slice::from_ref(&candidate),
                    Some(&illegal),
                    false,
                )
                .await
            {
                Err(KnowledgeError::InvalidDocument(message)) => {
                    assert!(
                        message.contains("no successor section")
                            || message.contains("exactly one binding"),
                        "{context}: {message}"
                    )
                }
                other => panic!("{context}: the batch must refuse the shape, got {other:?}"),
            }
            assert!(
                !store
                    .has_batch(&refs::OperationId::bare("op-shape").expect("a bare id"))
                    .expect("decision"),
                "{context}: no decision ref was created"
            );
            assert!(
                store.head(&document).await.expect("head").is_none(),
                "{context}: no head moved"
            );
        }
    }
}
