//! Finding evidence for one document: the drift classification of every owner anchored to it
//! (`derived-views-and-review.md` §3).
//!
//! Evidence is a function of three inputs and of nothing else: the document's history at the active
//! compiler version, the retained lineage records, and the anchors the authoritative rows currently
//! carry. An anchor is never copied into the projection — every computation reads it from the owner's
//! own row, so adding, removing or re-anchoring one changes the evidence set while the document
//! history stays fixed (§3.2). An owner whose row is retired yields no evidence at all.
//!
//! **The anchor shape** (§3.1, the shared contract): the object
//! `{"collection", "entry_id", "version", "section"?}` under `extensions.mindcore.document_anchor`,
//! carried at `payload.source_anchor.extensions.mindcore.document_anchor` on a `knowledge_entries`
//! row — the protocol's `SourceAnchor` is closed, so its extension bag is the only place a document
//! version can ride — and, since a cognition record has no `source_anchor`, at
//! `payload.extensions.mindcore.document_anchor` on its own row. An absent `section` anchors the
//! whole document.
//!
//! **Classification is by declared kind** (§3.4), never inferred from the binding's shape. The kind
//! lives on the retained record because `(from_section, to_section)` cannot distinguish a move from a
//! split, nor a declared delete from an undeclared removal. A binding whose shape contradicts its
//! kind is a desync of the record and refuses the whole computation rather than guessing.
//!
//! The answer is exactly what [`mindcore_sqlite::derived_views::replace_evidence`] takes; writing it
//! is the caller's transaction. No database transaction is open while the store is read, and no clock
//! is consulted: evidence is a function of bytes and rows, never of "now".

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;

use crate::knowledge::compiler;
use crate::knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{
    DocumentRef, DocumentStore, DocumentVersion, KnowledgeError, LineageKind, LineageRecord,
};
use mindcore_sqlite::derived_views::{
    read_cited_shapes, read_decisions, read_review_items, replace_evidence, replace_inbound,
    replace_supersedes, write_cited_shapes, Cited, CitedShape, Decision, Evidence, FindingKey,
    Inbound, Owner, ReviewItem, Supersedes,
};
use mindcore_sqlite::projection::{self, clear_refreshes, read_pending_refreshes};
use mindcore_sqlite::{ConnectionHandle, ConnectionLease};
use serde_json::{json, Value};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};
use sqlx::{Row, SqliteConnection};

macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// The drift classification's kind: what a finding names changed.
///
/// The database column stays a string (`as_str`), because the join key is compared as text across
/// tables; the enum is what makes the set exhaustive, so a new variant is a compile error in every
/// `match` that has not handled it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindingKind {
    /// The anchored section's body differs from the version the owner cited.
    SectionModified,
    /// A whole-document anchor's digest differs from the one the owner read.
    ///
    /// The drift table classifies sections; a whole-document anchor has none, and a finding still has
    /// to name what changed (§3.2). This is that name, stored with the empty section id the key
    /// requires.
    DocumentModified,
    /// The anchored section is gone from the head.
    SectionDeleted,
    /// The anchored section was declared split into its successors.
    SectionSplit,
    /// A declared successor the target document cannot show.
    LineageTargetUnpublished,
}

impl FindingKind {
    /// Every variant, so [`FindingKind::parse`] needs no second list of spellings.
    ///
    /// This list is hand-maintained beside the enum, so a variant added without a line here is not
    /// covered by `every_kind_has_one_spelling_and_it_round_trips` — the test iterates this list, not
    /// the enum. What the exhaustive match in [`FindingKind::as_str`] does guarantee is the other
    /// half: no variant can be added without a spelling.
    const ALL: [Self; 5] = [
        Self::SectionModified,
        Self::DocumentModified,
        Self::SectionDeleted,
        Self::SectionSplit,
        Self::LineageTargetUnpublished,
    ];

    /// The `finding_kind` column value.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SectionModified => "section_modified",
            Self::DocumentModified => "document_modified",
            Self::SectionDeleted => "section_deleted",
            Self::SectionSplit => "section_split",
            Self::LineageTargetUnpublished => "lineage_target_unpublished",
        }
    }

    /// The variant a stored `finding_kind` names, or `None` for a spelling this layer never writes.
    ///
    /// A consumer that holds a stored key routes through here instead of matching the text itself:
    /// [`FindingKind::as_str`] is the one table, and this is its inverse.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// One retained lineage record with the ref name its operation lives at.
///
/// The name, not the record's `operation_id` string, is what determines the operation's shape: a bare
/// and a qualified operation encode to one and two ref segments (`refs::operation_of`), and a typed
/// batch retains its record under the two-segment form. A caller that has only the record's string
/// loses that distinction, so the fields are private and [`Retained::new`] is the only way in: it
/// takes a name the enumeration produced and refuses one whose segment count contradicts the
/// record's operation spelling.
#[derive(Clone, Debug)]
pub struct Retained {
    reference: String,
    record: LineageRecord,
}

impl Retained {
    /// The record a lineage ref enumerates, refusing a name that names another operation.
    ///
    /// The shape comes from **the parsed ref** (`refs::operation_of`), never from the record's
    /// string: a legacy bare id may contain `/` — even ending in 32 lowercase hex digits — and its
    /// ref is still one encoded segment, so guessing from the string misclassifies it.
    ///
    /// The comparison is on the operation identity the ref decodes to, not on how either side looks:
    /// two legal qualified refs and two likewise-qualified records can be cross-paired, and a
    /// declaration would then settle against the wrong operation. [`OperationId::key`] is the
    /// canonical spelling of both shapes, so comparing it accepts exactly the pairs that name one
    /// operation.
    pub fn new(reference: String, record: LineageRecord) -> Result<Self, KnowledgeError> {
        let operation =
            crate::knowledge::store::operation_of(&reference, "lineage").ok_or_else(|| {
                KnowledgeError::InvalidDocument(format!("{reference} is not a lineage record ref"))
            })?;
        if operation.key() != record.operation_id {
            return Err(KnowledgeError::InvalidDocument(format!(
                "{reference} names the operation {}, but the record spells {}",
                operation.key(),
                record.operation_id
            )));
        }
        Ok(Self { reference, record })
    }

    /// The ref name the enumeration found this record at.
    pub fn reference(&self) -> &str {
        &self.reference
    }

    /// The retained record.
    pub fn record(&self) -> &LineageRecord {
        &self.record
    }
}

/// Every finding one document's anchors produce at the active compiler version.
///
/// Rows name `document` as the document the finding is about, at the head version it is classified
/// against: a new version is a new key and therefore a new review item, while the version an anchor
/// cites travels in the computed detail. `lineage` carries candidate retained records with the ref
/// their operation lives at; only the ones whose source document is `document` are read.
///
/// **A declaration counts only when its operation settled.** A lineage record is retained even for an
/// operation that never decided (`store/lineage.rs`), so a discarded write's record still exists and
/// says nothing about what was published — honouring it would let an abandoned `Delete(alpha)` mark a
/// later, unrelated removal `intentional`. The filter is the store's settled set, read here rather
/// than by the caller so a caller cannot forget it — and read from the record's **ref name**, because
/// a qualified operation's spelling cannot be recovered from its `operation_id` string. [`Retained`]
/// carries that name and no other spelling is accepted, so the filter can never look up the wrong
/// operation.
///
/// One row per finding: every successor of a declared change is a member of that row's `successors`,
/// and every unpublished target is a member of one `lineage_target_unpublished` row, because the
/// finding kind and its section are the same for all of them and the join key admits one such row.
pub async fn evidence_for(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    document: &DocumentRef,
    lineage: &[Retained],
) -> SpokeResult<Computed> {
    let Some(head) = ok!(head_of(store, document).await) else {
        return SpokeResult::Ok(Computed::default());
    };
    if head.deleted {
        return SpokeResult::Ok(Computed::default());
    }
    let anchors = {
        let mut connection = ok!(acquire(connection).await);
        ok!(anchors_on(&mut connection, document).await)
    };
    computed_of(store, document, head.version, &anchors, lineage).await
}

/// One document's findings at `version`, from the anchors given.
///
/// The full recompute is the one path allowed to compile its own document: it is the projection.
async fn computed_of(
    store: &GitDocumentStore,
    document: &DocumentRef,
    version: u64,
    anchors: &[Anchor],
    lineage: &[Retained],
) -> SpokeResult<Computed> {
    let mut shapes = Shapes::projection(store, document);
    let at_head = ok!(shapes.at(document, version).await);
    let mut unclassifiable = Vec::new();
    let mut classifiable = Vec::new();
    for anchor in anchors {
        match shapes.at(document, anchor.version).await {
            SpokeResult::Ok(_) => classifiable.push(anchor),
            // The cited version is not in the chain: that anchor is reported — owner, section,
            // version — and the rebuild goes on (D25). Any other refusal propagates.
            SpokeResult::Reject(reject) if is_missing_version(&reject) => {
                unclassifiable.push(Unclassifiable {
                    owner_kind: anchor.owner().kind().to_string(),
                    owner_identity: anchor.owner().identity(),
                    section_id: anchor.section_id(),
                    version: anchor.version,
                    gap: Gap::InvalidReference,
                });
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }

    // The declared changes, grouped by the section they replace. A section named by two kinds is a
    // desync of the record, not a cue to pick one.
    let settled: Vec<&Retained> = ok!(settled_records(store, lineage).await);
    let declared = ok!(declarations(&settled, document, &mut shapes, &at_head).await);
    let (rows, mut anchor_unclassifiable, cited) = findings_of(
        document,
        version,
        &classifiable,
        &shapes,
        &at_head,
        &declared,
    );
    unclassifiable.append(&mut anchor_unclassifiable);
    SpokeResult::Ok(Computed {
        rows,
        unclassifiable,
        cited,
    })
}

/// The findings one owner's anchor produces **now**, recomputed as the projection recomputes them.
///
/// A decision is recorded against evidence the document still carries, and the stored rows are only
/// the projection's last pass: an owner that changed its citation to another version, and a Cognition
/// record whose storage row was removed, are visible here and nowhere else. The owner's kind and its
/// complete identity decide which anchor is read — a record names its record id, not only its carrier.
///
/// Empty when the owner holds no anchor to this document, or its cited shape is not in the chain.
pub(crate) async fn findings_of_owner(
    connection: &mut SqliteConnection,
    store: &GitDocumentStore,
    document: &DocumentRef,
    owner_kind: &str,
    owner_identity: &serde_json::Value,
) -> SpokeResult<Vec<Evidence>> {
    let Some(head) = ok!(head_of(store, document).await) else {
        return SpokeResult::Ok(Vec::new());
    };
    if head.deleted {
        return SpokeResult::Ok(Vec::new());
    }
    let anchors: Vec<Anchor> = ok!(anchors_on(connection, document).await)
        .into_iter()
        .filter(|anchor| {
            let owner = anchor.owner();
            owner.kind() == owner_kind && owner.identity() == *owner_identity
        })
        .collect();
    if anchors.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let lineage = ok!(retained(store).await);
    let computed = ok!(computed_of(store, document, head.version, &anchors, &lineage).await);
    SpokeResult::Ok(computed.rows)
}

/// What one full recompute produced, and what it could not classify.
#[derive(Debug, Default)]
pub struct Computed {
    /// The findings the anchors support, before any store write.
    pub rows: Vec<Evidence>,
    /// Anchors whose cited shape the document's history does not carry at the piece they need.
    pub unclassifiable: Vec<Unclassifiable>,
    /// The shape every classifiable anchor cites — the refresh's independent input.
    pub cited: Vec<CitedShape>,
}

/// One rebuild's answer: the recomputed findings with their decisions joined, and the decisions no
/// recomputed finding carries.
pub struct Rebuild {
    /// Every finding the rebuild produced, in key order, each carrying its decision when a reviewer
    /// left one on that exact key.
    pub items: Vec<ReviewItem>,
    /// Decisions whose key no recomputed finding produced. Retained in their own table: the caller
    /// reports them, never deletes them (§4.3).
    pub orphaned: Vec<Decision>,
    /// Anchors whose cited shape no projection holds, and whose findings are therefore not produced.
    /// Reported rather than compiled: a refresh that read the source's bytes would be recompiling the
    /// document §5.2 says it must not.
    pub unclassifiable: Vec<Unclassifiable>,
}

/// One anchor a refresh could not classify, with the shape it would have needed, and whether
/// anything this system does can supply that shape.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unclassifiable {
    pub owner_kind: String,
    pub owner_identity: Value,
    pub section_id: String,
    pub version: u64,
    /// What an operator can do about it — the difference between "recompute and it heals" and
    /// "that citation never existed".
    pub gap: Gap,
}

/// Why an anchor could not be classified: the two answers need different repairs, and promising
/// the wrong one is a lie a retry loop will follow forever.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gap {
    /// The projection or the stored rows lack a shape the cited version does carry — the state a
    /// first pass, a lost cited-shape row or an unprojected source leaves. Reading the source or
    /// rebuilding the tenant restores it.
    Recoverable,
    /// The anchor's citation cannot be satisfied by any read: it names a version the document's
    /// chain does not carry, or a section that version does not have. The reference must be
    /// corrected, or the content restored, before the anchor can classify.
    InvalidReference,
}

/// Rebuilds one document's derived rows and rejoins its decisions on the join key (§4.2).
///
/// The one survival path, so a test and an operator exercise the same call. The document's evidence
/// is recomputed through [`evidence_for`] and replaced — the statement layer's delete-then-insert is
/// the drop — and the decisions are never touched. A decision on a key the recompute still produces
/// comes back joined and unchanged; one on a key it no longer produces — an advanced document
/// version, or an owner that is gone — is reported in [`Rebuild::orphaned`] and left where it is.
///
/// Only this document's rows move: a whole-authority rebuild drops the derived set by name
/// (`projection::drop_derived`) and calls this for each document, so no authority is left with an
/// empty derived set and no evidence to refill it.
pub async fn rebuild(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    document: &DocumentRef,
    lineage: &[Retained],
) -> SpokeResult<Rebuild> {
    let computed = ok!(evidence_for(connection, store, document, lineage).await);
    ok!(replace_evidence(
        connection,
        &document.collection,
        &document.entry_id,
        &computed.rows,
    )
    .await);
    // The shapes the classification used are the refresh's input, stored independently of the
    // rows above: a no-drift pass deletes rows and keeps the shapes — one per anchor it could
    // classify, whether or not any finding survived.
    ok!(write_cited_shapes(
        connection,
        &document.collection,
        &document.entry_id,
        &computed.cited,
    )
    .await);
    let mut rebuild = ok!(join_decisions(connection, document).await);
    rebuild.unclassifiable = computed.unclassifiable;
    SpokeResult::Ok(rebuild)
}

/// Every retained lineage record, each with the ref name the enumeration found it at (§5.1).
///
/// Discovery is the namespace listing, never a commit trailer (compass D20). The name is carried
/// through: `settled_for_ref` recovers the bare/qualified shape from the ref's segment count, so a
/// record passed with `reference: None` loses a principal-qualified operation's declarations.
pub async fn retained(store: &GitDocumentStore) -> SpokeResult<Vec<Retained>> {
    let records = match super::git_job(store, |store| store.retained_lineage()).await {
        Ok(Ok(records)) => records,
        Ok(Err(error)) => {
            return store_refusal("the retained lineage records could not be listed", &error)
        }
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let mut retained = Vec::with_capacity(records.len());
    for (reference, record) in records {
        // The constructor is the one check both entry points share: a record whose ref names
        // another operation is refused here rather than filed under the wrong declaration.
        match Retained::new(reference, record) {
            Ok(found) => retained.push(found),
            Err(error) => return store_refusal("a lineage record does not match its ref", &error),
        }
    }
    SpokeResult::Ok(retained)
}

/// The inbound rows a set of settled records declares: one per move or split binding (§5.1).
///
/// A rename, a delete and a supersede keep their successor out of the target-document index, so
/// only a target-carrying move or split has an inbound row. `binding_id` is the enumerated ref plus
/// the binding's source section: one operation may carry bindings for several source documents,
/// and the primary key names only the target, so the id is what keeps two of them apart.
fn index_of(records: &[&Retained]) -> Vec<Inbound> {
    let mut rows = Vec::new();
    for retained in records {
        for binding in &retained.record.bindings {
            if !matches!(binding.kind, LineageKind::Move | LineageKind::Split) {
                continue;
            }
            let Some(target) = binding.target.as_ref() else {
                continue;
            };
            rows.push(Inbound {
                target_collection: target.collection.clone(),
                target_entry_id: target.entry_id.clone(),
                target_section_id: binding.to_section.clone(),
                binding_id: binding_id(retained, binding),
                source_collection: binding.document.collection.clone(),
                source_entry_id: binding.document.entry_id.clone(),
            });
        }
    }
    rows
}

/// The source-first `Supersedes` rows a set of settled records declares: one per binding, keyed by
/// the section it overturns. A same-document binding (target `None`) names its own document as the
/// successor's document, so the read predicate never has to reconstruct the target.
fn supersedes_of(records: &[&Retained]) -> Vec<Supersedes> {
    let mut rows = Vec::new();
    for retained in records {
        for binding in &retained.record.bindings {
            if binding.kind != LineageKind::Supersedes {
                continue;
            }
            let target = binding.target.as_ref().unwrap_or(&binding.document);
            rows.push(Supersedes {
                source_collection: binding.document.collection.clone(),
                source_entry_id: binding.document.entry_id.clone(),
                source_section_id: binding.from_section.clone(),
                binding_id: binding_id(retained, binding),
                target_collection: target.collection.clone(),
                target_entry_id: target.entry_id.clone(),
                target_section_id: binding.to_section.clone(),
            });
        }
    }
    rows
}

/// The identity of one binding: the enumerated ref plus the binding's source section.
fn binding_id(retained: &Retained, binding: &mindcore_spi::knowledge::LineageBinding) -> String {
    json!([
        retained.reference,
        binding.document.collection,
        binding.document.entry_id,
        binding.from_section,
    ])
    .to_string()
}

/// The derived index rebuilt from the store's retained records.
///
/// shortcut: every refresh and every finding read re-derives the index from the store — one ref
/// listing plus one record read per retained operation — because a rebuild empties
/// `lineage_inbound` and no per-document replay repopulates a global index; an index-only read
/// would answer "no targets" after a rebuild and leave a stale successor. Upgrade to a cursor on the
/// listing when record counts make the listing measurable (S12).
async fn write_index(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    records: &[Retained],
) -> SpokeResult<Vec<Inbound>> {
    let settled = ok!(settled_records(store, records).await);
    let rows = index_of(&settled);
    ok!(replace_inbound(connection, &rows).await);
    ok!(replace_supersedes(connection, &supersedes_of(&settled)).await);
    SpokeResult::Ok(rows)
}

/// The sources bound to each target, per the inbound index rebuilt from the store's records.
///
/// A pending obligation names a **target**; what a refresh does is recompute that target's bound
/// **sources**. So "is this target's debt discharged" is a question about those sources, not about
/// the target's own classification — a caller that asked the target instead would clear the debt
/// of a target whose source still has an unclassifiable anchor.
///
/// Every settled move or split binding contributes one row, so this is the same index the refresh
/// derives; a caller that also needs the rows should pass them rather than rebuilding twice
/// (`write_index` writes the table as a side effect, which a rebuild has just emptied).
pub async fn inbound_index(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    records: &[Retained],
) -> SpokeResult<Vec<Inbound>> {
    write_index(connection, store, records).await
}

/// Refreshes the source findings of every document whose projection advanced (§5.2).
///
/// **The obligation is read from the database, not from the caller.** Every step that advances a
/// cursor records `projection_refresh_pending` in the same transaction as the advance, so the
/// targets this pass owes a refresh are whatever that table names — not whatever a call stack
/// happened to still be holding when it unwound. A walk that refuses on a later step, a caller
/// whose ensure-index read fails, and a refresh that refuses on the first of three sources all
/// leave the row behind, and the next access discharges it.
///
/// `advanced` is the targets *this* call advanced; a row for one of them is recorded by the step
/// that committed it, so it needs no second write here. The union of both is what is refreshed:
/// the rows (durable) and the caller's own advances (the same values, already committed, so the
/// two agreeing is not a race).
///
/// The rows this pass discharged are deleted only after their sources refreshed, so a refusal
/// leaves the row and the retry replays the whole obligation.
///
/// **No source is compiled and no source is rewritten.** Each affected source's stored findings are
/// patched from the successors the moved target's chain now shows, using the cited shape each row
/// already stored. The source's head is read for a tombstone; never its blob. Only
/// `finding_evidence` — and the index, derived from the retained records — is written, and the
/// finding keeps its key, which names the source's version and never the target's, so a joined
/// review decision follows it.
pub async fn refresh<F, Fut>(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    advanced: &[(DocumentRef, u64)],
    shape_of: F,
) -> SpokeResult<Vec<Rebuild>>
where
    F: Fn(&DocumentRef, u64) -> Fut,
    Fut: Future<Output = SpokeResult<ProjectedShape>>,
{
    let pending = ok!(read_pending_refreshes(connection).await);
    // Kept as the exact triples this pass observed, not just as documents: the clear below is
    // conditional on the version too, so an advance that rewrote a row while this pass ran keeps
    // its own obligation.
    let mut owed: BTreeMap<DocumentRef, u64> = BTreeMap::new();
    for (collection, entry_id, version) in &pending {
        owed.insert(
            DocumentRef {
                collection: collection.clone(),
                entry_id: entry_id.clone(),
            },
            *version,
        );
    }
    for (document, version) in advanced {
        owed.insert(document.clone(), *version);
    }
    // A compiler-only rebuild advances no version and owes nothing: the table is empty and the
    // caller's list is empty, so this is the one pass that refreshes nothing.
    if owed.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let records = ok!(retained(store).await);
    let index = ok!(write_index(connection, store, &records).await);
    let moved: BTreeSet<&DocumentRef> = owed.keys().collect();
    let mut sources: BTreeSet<DocumentRef> = BTreeSet::new();
    for row in &index {
        let target = DocumentRef {
            collection: row.target_collection.clone(),
            entry_id: row.target_entry_id.clone(),
        };
        if moved.contains(&target) {
            sources.insert(DocumentRef {
                collection: row.source_collection.clone(),
                entry_id: row.source_entry_id.clone(),
            });
        }
    }
    let mut rebuilt = Vec::with_capacity(sources.len());
    for source in &sources {
        rebuilt.push(ok!(refresh_source(
            connection, store, source, &records, &shape_of
        )
        .await));
    }
    // Only now, and only when every source classified. A source that refused above returned
    // before this point, and a source that reported an anchor it could not classify is the same
    // failure one layer down: either way the row stays, and the next access replays the whole
    // obligation. An obligation whose pass could not classify one source is not discharged.
    if rebuilt
        .iter()
        .all(|source| source.unclassifiable.is_empty())
    {
        let discharged: Vec<(String, String, u64)> = owed
            .into_iter()
            .map(|(document, version)| (document.collection, document.entry_id, version))
            .collect();
        ok!(clear_refreshes(connection, &discharged).await);
    }
    SpokeResult::Ok(rebuilt)
}

/// The refusal a refresh answers when it could not classify an anchor: every anchor it named,
/// with the owner, the section, the version it needed a shape for, and the repair that applies to
/// it (§5.2, D25).
///
/// **The two gaps are reported apart, because only one of them is repaired by this system.** A
/// recoverable gap is a shape the projection or the rows lack for a version the chain does carry —
/// a source read or a tenant rebuild restores it. An invalid reference names a version the chain
/// never carried, or a section that version never had: no read and no rebuild changes that, so the
/// refusal says the anchor must be re-anchored or its content restored. Promising a rebuild for it
/// would send an operator round a loop that cannot terminate.
pub(crate) fn unclassifiable<'a, I>(anchors: I) -> Option<SpokeReject>
where
    I: Iterator<Item = &'a Unclassifiable>,
{
    let named: Vec<_> = anchors.collect();
    if named.is_empty() {
        return None;
    }
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        Value::String("evidence_unclassifiable".to_owned()),
    );
    details.insert(
        "unclassifiable".to_owned(),
        Value::Array(
            named
                .iter()
                .map(|anchor| {
                    json!({
                        "owner_kind": anchor.owner_kind,
                        "owner_identity": anchor.owner_identity,
                        "section_id": anchor.section_id,
                        "version": anchor.version,
                        "gap": match anchor.gap {
                            Gap::Recoverable => "recoverable",
                            Gap::InvalidReference => "invalid_reference",
                        },
                    })
                })
                .collect(),
        ),
    );
    let recoverable = named.iter().filter(|a| a.gap == Gap::Recoverable).count();
    let invalid = named.len() - recoverable;
    let mut repair = String::new();
    if recoverable > 0 {
        repair.push_str("a source read or a rebuild restores the recoverable shape(s)");
    }
    if invalid > 0 {
        if !repair.is_empty() {
            repair.push_str("; ");
        }
        repair.push_str(
            "the invalid reference(s) name a version or a section the history does not carry, \
             which no read or rebuild can supply: re-anchor the owner or restore that content",
        );
    }
    let reject = match spoke_reject::<()>(
        SpokeRejectCode::InternalError,
        format!(
            "{} stored finding{} could not be classified: {repair}",
            named.len(),
            if named.len() == 1 { "" } else { "s" },
        ),
        Some(details),
    ) {
        SpokeResult::Reject(reject) => reject,
        SpokeResult::Ok(()) => unreachable!("spoke_reject always refuses"),
    };
    Some(reject)
}

/// What one source's ensure pass answered.
///
/// The refusal is kept **beside** the records rather than replacing them, because an ensure can
/// refuse after one or more targets already advanced: those advances are committed, and the caller
/// that collected them still owes the union refresh. Only the index read itself rejects the call.
pub struct Ensure {
    /// The retained records the recompute takes as its other input.
    pub records: Vec<Retained>,
    /// The ensure that refused, if one did. The targets after it were not attempted.
    pub refused: Option<SpokeReject>,
}

/// The ensure half of §5.2's second path: rebuild the inbound index from the store's retained
/// records, then run the caller's `ensure` — its call into the core catch-up seam — for every
/// target the source's bindings name.
///
/// Answers the retained records the recompute takes as its other input, so a caller that ensures
/// and then rebuilds reads them once, and the versions each ensure applies land in the caller's
/// own tally (its `ensure` closure sees them) to become one refresh over every source bound to
/// those targets — §5.2's first path, off the advance this read itself caused. A refusal ends the
/// walk and is returned with the records (see [`Ensure`]).
pub async fn ensure_targets<F, Fut>(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    source: &DocumentRef,
    ensure: F,
) -> SpokeResult<Ensure>
where
    F: Fn(&DocumentRef) -> Fut,
    Fut: Future<Output = SpokeResult<()>>,
{
    let records = ok!(retained(store).await);
    let index = ok!(write_index(connection, store, &records).await);
    let mut targets: BTreeSet<DocumentRef> = BTreeSet::new();
    for row in &index {
        if row.source_collection == source.collection && row.source_entry_id == source.entry_id {
            targets.insert(DocumentRef {
                collection: row.target_collection.clone(),
                entry_id: row.target_entry_id.clone(),
            });
        }
    }
    let mut refused = None;
    for target in &targets {
        if let SpokeResult::Reject(reject) = ensure(target).await {
            refused = Some(reject);
            break;
        }
    }
    SpokeResult::Ok(Ensure { records, refused })
}

/// One source document's findings, after ensuring every target its bindings name is at its head.
///
/// The second §5.2 path, and the same computation as [`refresh`]: the target documents are named by
/// the same derived index, each one is handed to `ensure` — the caller's call into the core catch-up
/// seam — before the recompute, and the source's findings are then refreshed from its projection.
/// A read therefore sees the successor a target's own projection would have produced.
///
/// An ensure's refusal is answered **after** the recompute, never instead of it: the targets it
/// walked are committed, and the source's findings are the patch that advance owes. The served
/// face, which also owes every *other* bound source a refresh, collects the same advances itself
/// through its own closure and runs the union refresh before it refuses.
pub async fn read_findings<F, Fut, G, Sh>(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    source: &DocumentRef,
    ensure: F,
    shape_of: G,
) -> SpokeResult<Rebuild>
where
    F: Fn(&DocumentRef) -> Fut,
    Fut: Future<Output = SpokeResult<()>>,
    G: Fn(&DocumentRef, u64) -> Sh,
    Sh: Future<Output = SpokeResult<ProjectedShape>>,
{
    let ensured = ok!(ensure_targets(connection, store, source, ensure).await);
    match refresh_source(connection, store, source, &ensured.records, &shape_of).await {
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        SpokeResult::Ok(rebuilt) => match ensured.refused {
            Some(refused) => SpokeResult::Reject(refused),
            None => SpokeResult::Ok(rebuilt),
        },
    }
}

/// The one recompute both §5.2 paths run: re-resolve a source's declared successors against the
/// targets' current heads and patch its stored findings.
///
/// **Nothing of the source is read or compiled.** Its head is read for a tombstone; every other
/// input is the row `finding_evidence` already holds — the key (which names the source's version,
/// never the target's), the cited shape the row stored, and the declared change the retained
/// records name. What a target's advance changes is exactly what this patches:
///
/// - the published successor list and its fingerprints;
/// - whether the successor is published at all, and so whether `lineage_target_unpublished` is
///   still one of the source's findings.
///
/// The key is updated in place — one kind member may move — so a joined decision follows it. A
/// source the projection holds no rows for has nothing to patch, and a tombstoned head clears them.
async fn refresh_source<F, Fut>(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    source: &DocumentRef,
    records: &[Retained],
    shape_of: &F,
) -> SpokeResult<Rebuild>
where
    F: Fn(&DocumentRef, u64) -> Fut,
    Fut: Future<Output = SpokeResult<ProjectedShape>>,
{
    let head = ok!(head_of(store, source).await);
    // A head that is gone or tombstoned has no shape to classify against, so every finding of it is
    // cleared: the document they described no longer exists.
    let Some(head) = head.filter(|head| !head.deleted) else {
        ok!(replace_evidence(connection, &source.collection, &source.entry_id, &[]).await);
        return join_decisions(connection, source).await;
    };
    // The shapes: the source's head from its projection, which is what makes this a recompute and
    // not a recompile. A target equal to the source is answered from the same projected shape.
    let projected = ok!(shape_of(source, head.version).await);
    let mut shapes = Shapes::refresh(store, source).projected(head.version, projected);
    // Every cited version comes from the rows already classified against it. Nothing is read for
    // one: an anchor whose version has no stored shape is reported, not compiled (§5.2).
    let cited = ok!(cited_shapes(connection, source).await);
    for (version, shape) in cited {
        shapes.cited(version, shape);
    }
    let anchors = {
        let mut connection = ok!(acquire(connection).await);
        ok!(anchors_on(&mut connection, source).await)
    };
    let at_head = shapes
        .source_shape(head.version)
        .expect("the projection supplied the head's shape above");
    let settled: Vec<&Retained> = ok!(settled_records(store, records).await);
    let declared = ok!(declarations(&settled, source, &mut shapes, &at_head).await);
    let anchor_refs: Vec<&Anchor> = anchors.iter().collect();
    let (rows, unclassifiable, cited) = findings_of(
        source,
        head.version,
        &anchor_refs,
        &shapes,
        &at_head,
        &declared,
    );
    ok!(replace_evidence(connection, &source.collection, &source.entry_id, &rows).await);
    // The shapes this pass classified against outlive the rows it wrote — one per anchor it
    // could classify — so a later pass reads them from the shape table, whether or not any
    // finding survived this one.
    ok!(write_cited_shapes(connection, &source.collection, &source.entry_id, &cited).await);
    let mut rebuild = ok!(join_decisions(connection, source).await);
    rebuild.unclassifiable = unclassifiable;
    SpokeResult::Ok(rebuild)
}

/// The findings a source's anchors produce against the shape they are now classified at, and the
/// anchors it could not classify.
///
/// **Admission is here, not at the caller.** A version's existence is not the shape an anchor needs:
/// a section anchor needs that section's fingerprint at its cited version, a whole-document anchor
/// needs that version's digest. An anchor whose piece is absent is returned in the second half —
/// never silently findingless — so no caller (a refresh or a full rebuild) can skip the check.
///
/// This function reads no source bytes: both lookups go through `Shapes`, which serves the source
/// from the projection and the `cited_*` columns and reports rather than compiles.
fn findings_of(
    document: &DocumentRef,
    version: u64,
    anchors: &[&Anchor],
    shapes: &Shapes<'_>,
    at_head: &Compiled,
    declared: &BTreeMap<String, Declaration>,
) -> (Vec<Evidence>, Vec<Unclassifiable>, Vec<CitedShape>) {
    let mut rows = Vec::new();
    let mut unclassifiable = Vec::new();
    // The shape every classifiable anchor cites, collected whether or not the anchor drifts: a
    // no-drift pass writes no finding row, and the shape must outlive the rows.
    let mut cited_shapes = Vec::new();
    for anchor in anchors {
        // The very piece this anchor needs: its section's fingerprint, or the version's digest.
        let cited = match anchor.section.as_deref() {
            Some(section) => Cited {
                version: Some(anchor.version),
                fingerprint: shapes.source_fingerprint(anchor.version, section),
                digest: None,
            },
            None => Cited {
                version: Some(anchor.version),
                fingerprint: None,
                digest: shapes.source_digest(anchor.version),
            },
        };
        let needed = match anchor.section.as_deref() {
            Some(_) => cited.fingerprint.is_some(),
            None => cited.digest.is_some(),
        };
        if needed {
            cited_shapes.push(CitedShape {
                cited_version: anchor.version,
                section_id: anchor.section_id(),
                fingerprint: cited.fingerprint.clone(),
                digest: cited.digest.clone(),
            });
        }
        if !needed {
            // A section this anchor names is provably absent only when the cited version's
            // **complete** compiled shape is in hand: that section set is authoritative, so no
            // recompile produces the missing section. A shape merged from the cited-shape rows is
            // partial — it holds the sections some anchor already cited — and a section missing
            // from it is merely unknown, which one read supplies. A whole-document anchor's
            // missing digest is always recoverable: a stored shape may carry a section's
            // fingerprint and no digest at all.
            let gap = match (anchor.section.is_some(), shapes.complete(anchor.version)) {
                (true, true) => Gap::InvalidReference,
                _ => Gap::Recoverable,
            };
            unclassifiable.push(Unclassifiable {
                owner_kind: anchor.owner().kind().to_string(),
                owner_identity: anchor.owner().identity(),
                section_id: anchor.section_id(),
                version: anchor.version,
                gap,
            });
            continue;
        }
        for finding in classify(anchor, at_head, &cited, declared.get(&anchor.section_id())) {
            let owner = anchor.owner();
            rows.push(Evidence {
                key: FindingKey::new(
                    &owner,
                    &document.collection,
                    &document.entry_id,
                    &finding.section_id,
                    finding.kind.as_str(),
                    version as i64,
                ),
                evidence: finding.detail,
                compiler_version: compiler::VERSION.to_string(),
                cited: cited.clone(),
            });
        }
    }
    (rows, unclassifiable, cited_shapes)
}

/// One document's stored findings with their decisions joined, plus the decisions no finding
/// carries, compared by the key struct rather than a second spelling of its members.
async fn join_decisions(
    connection: &ConnectionHandle,
    document: &DocumentRef,
) -> SpokeResult<Rebuild> {
    let items = ok!(read_review_items(connection, &document.collection, &document.entry_id).await);
    let decisions = ok!(read_decisions(connection, &document.collection, &document.entry_id).await);
    let joined: Vec<&FindingKey> = items.iter().map(|item| &item.evidence.key).collect();
    let orphaned = decisions
        .into_iter()
        .filter(|decision| !joined.contains(&&decision.key))
        .collect();
    SpokeResult::Ok(Rebuild {
        items,
        orphaned,
        unclassifiable: Vec::new(),
    })
}

/// One owner's anchor, as the owner's own row carries it.
struct Anchor {
    kind: AnchorKind,
    collection: String,
    entry_id: String,
    record_id: Option<String>,
    /// The anchored section id; `None` anchors the whole document.
    section: Option<String>,
    /// The document version the owner cited.
    version: u64,
}

impl Anchor {
    /// The section id the finding is keyed on: the empty string for a whole-document anchor.
    fn section_id(&self) -> String {
        self.section.clone().unwrap_or_default()
    }

    fn owner(&self) -> Owner<'_> {
        match self.kind {
            AnchorKind::Fact => Owner::Fact {
                collection: &self.collection,
                entry_id: &self.entry_id,
            },
            AnchorKind::AdoptedCopy => Owner::AdoptedCopy {
                collection: &self.collection,
                entry_id: &self.entry_id,
            },
            AnchorKind::CognitionRecord => Owner::CognitionRecord {
                collection: &self.collection,
                entry_id: &self.entry_id,
                record_id: self.record_id.as_deref().unwrap_or_default(),
            },
        }
    }
}

enum AnchorKind {
    Fact,
    AdoptedCopy,
    CognitionRecord,
}

/// One finding, before it becomes a key.
struct Finding {
    kind: FindingKind,
    section_id: String,
    detail: Value,
}

impl Finding {
    fn new(kind: FindingKind, section_id: &str, detail: Value) -> Self {
        Self {
            kind,
            section_id: section_id.to_string(),
            detail,
        }
    }
}

/// One version's compiled shape: the whole-document digest and each section's drift fingerprint.
#[derive(Clone)]
struct Compiled {
    digest: String,
    fingerprints: BTreeMap<String, String>,
}

/// The shape a document's **projection** already holds at one version (§5.2).
///
/// A refresh classifies a source from the rows its projection stored when it last advanced: the
/// `sections` fingerprints and the `documents` span digest, which are the projection's own copy of
/// what `compiler::compile` wrote. The projection tables are the core plan's, so the read is the
/// caller's and reaches this module as `shape_of`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectedShape {
    /// The whole-document digest the projection stored (`documents.span_digest`).
    pub digest: String,
    /// Each section's drift fingerprint, by section id (`sections.fingerprint`).
    pub fingerprints: BTreeMap<String, String>,
}

/// The projection's stored shape for one document at one version, as the caller of a refresh or a
/// by-id finding read supplies it.
///
/// The projection holds exactly one version — the one its cursor names — so a version other than
/// that one is refused here, exactly as a projection with no row would be: the caller catches the
/// document up before it recomputes, so a stale request names a version the walk never wrote and
/// is refused rather than silently classified at the wrong shape.
pub async fn projected_shape(
    connection: &ConnectionHandle,
    document: &DocumentRef,
    version: u64,
) -> SpokeResult<ProjectedShape> {
    let stored =
        ok!(projection::read_document(connection, &document.collection, &document.entry_id).await);
    let Some(stored) = stored.filter(|stored| stored.document.version == version) else {
        return spoke_reject(
            SpokeRejectCode::InternalError,
            format!(
                "{}:{} has no projected rows at version {version}",
                document.collection, document.entry_id
            ),
            None,
        );
    };
    SpokeResult::Ok(ProjectedShape {
        digest: stored.document.span_digest,
        fingerprints: stored
            .sections
            .into_iter()
            .map(|section| (section.section_id, section.fingerprint))
            .collect(),
    })
}

/// The shapes this computation needs, and where each one comes from.
///
/// **The source's bytes are never read.** A refresh supplies the source's head shape from the
/// projection, and every cited shape comes from the rows that were already classified against it. A
/// shape neither source can supply is *absent*, and the anchors that need it are reported as
/// unclassifiable ([`Unclassifiable`]) rather than compiled: a refresh that fell back to the store
/// would be recompiling the very document §5.2 says it must not.
///
/// A target's shape is read from the store, because a target's projection is not what the
/// classification compares against — and a target that *is* the source is answered from the source's
/// own shapes, so it costs no read either.
struct Shapes<'a> {
    store: &'a GitDocumentStore,
    source: DocumentRef,
    /// The source's head: its version and the shape the caller supplied.
    source_head: Option<(u64, Compiled)>,
    /// The source's other versions, merged per version from every stored row that cited one.
    cited: BTreeMap<u64, Compiled>,
    /// Target shapes, one entry per `(document, version)`.
    cache: BTreeMap<(String, String, u64), Compiled>,
    /// Whether this is the projection itself, which is allowed to compile its own document.
    ///
    /// `true` only for [`evidence_for`] / [`rebuild`]: producing a document's evidence for the first
    /// time *is* the projection. A refresh and a by-id read set it `false`, so a source shape they do
    /// not already hold is reported, never compiled (§5.2).
    projection: bool,
}

impl<'a> Shapes<'a> {
    /// The projection's own view: the one caller allowed to compile the document it is projecting.
    fn projection(store: &'a GitDocumentStore, document: &DocumentRef) -> Self {
        Self {
            store,
            source: document.clone(),
            source_head: None,
            cited: BTreeMap::new(),
            cache: BTreeMap::new(),
            projection: true,
        }
    }

    /// A refresh's view: the source is served from `projected` and `cited` only.
    fn refresh(store: &'a GitDocumentStore, source: &DocumentRef) -> Self {
        Self {
            store,
            source: source.clone(),
            source_head: None,
            cited: BTreeMap::new(),
            cache: BTreeMap::new(),
            projection: false,
        }
    }

    /// The same shapes with the source's head supplied, so the source is never compiled at it.
    fn projected(mut self, version: u64, shape: ProjectedShape) -> Self {
        self.source_head = Some((version, compiled_of(shape)));
        self
    }

    /// One cited version of the source, merged with whatever else that version already holds.
    ///
    /// Merging is what makes two anchors citing the same old version both classify: the sections are
    /// accumulated per version, so the second anchor's section does not replace the first's.
    fn cited(&mut self, version: u64, shape: Compiled) {
        let entry = self.cited.entry(version).or_insert_with(|| Compiled {
            digest: String::new(),
            fingerprints: BTreeMap::new(),
        });
        if entry.digest.is_empty() {
            entry.digest = shape.digest;
        }
        entry.fingerprints.extend(shape.fingerprints);
    }

    /// The source's shape at `version`, or `None` when nothing has recorded one.
    ///
    /// A refresh never reads the source: `None` is what it reports as unclassifiable. The projection
    /// compiles and caches its own document (`Shapes::at`), so its `None` means the version is not in
    /// the chain at all.
    fn source_shape(&self, version: u64) -> Option<Compiled> {
        if let Some((head_version, shape)) = &self.source_head {
            if *head_version == version {
                return Some(shape.clone());
            }
        }
        if let Some(shape) = self.cited.get(&version) {
            return Some(shape.clone());
        }
        self.cache
            .get(&(
                self.source.collection.clone(),
                self.source.entry_id.clone(),
                version,
            ))
            .cloned()
    }

    /// Whether this version's **complete** compiled shape is known here, whatever piece an anchor
    /// needs.
    ///
    /// Only a shape that came from compiling the document proves its section set: the head the
    /// caller projected, or a version this view compiled itself. A shape merged from
    /// `anchor_cited_shapes` row holds just the sections some anchor already cited, so a section
    /// missing from it proves nothing — the version may well carry it. The difference decides the
    /// gap: only a complete shape makes a missing section a citation that never existed.
    fn complete(&self, version: u64) -> bool {
        if let Some((head_version, _)) = &self.source_head {
            if *head_version == version {
                return true;
            }
        }
        self.cache.contains_key(&(
            self.source.collection.clone(),
            self.source.entry_id.clone(),
            version,
        ))
    }

    /// One cited section's fingerprint at `version`, or `None` when nothing recorded it.
    fn source_fingerprint(&self, version: u64, section: &str) -> Option<String> {
        self.source_shape(version)
            .and_then(|shape| shape.fingerprints.get(section).cloned())
    }

    /// One cited version's whole-document digest, or `None` when nothing recorded it.
    ///
    /// A version whose stored rows are all section-level carries fingerprints and no digest, so a
    /// whole-document anchor citing it is unclassifiable rather than compared against an empty
    /// string — which would fabricate a `document_modified`.
    fn source_digest(&self, version: u64) -> Option<String> {
        self.source_shape(version)
            .map(|shape| shape.digest)
            .filter(|digest| !digest.is_empty())
    }

    /// A document's head shape, or `None` when it has no live head.
    ///
    /// The source answers from its own shapes, so a target equal to the source costs no blob read.
    async fn head(&mut self, document: &DocumentRef) -> SpokeResult<Option<(u64, Compiled)>> {
        if document == &self.source {
            let Some(head) = ok!(head_of(self.store, document).await) else {
                return SpokeResult::Ok(None);
            };
            if head.deleted {
                return SpokeResult::Ok(None);
            }
            return match self.source_shape(head.version) {
                Some(shape) => SpokeResult::Ok(Some((head.version, shape))),
                None => corrupt(
                    "the source's projection",
                    &format!(
                        "{}:{} has no projected shape, so its successor cannot be resolved",
                        document.collection, document.entry_id
                    ),
                ),
            };
        }
        match head_of(self.store, document).await {
            SpokeResult::Ok(Some(head)) if !head.deleted => {
                let shape = self.at(document, head.version).await;
                match shape {
                    SpokeResult::Ok(shape) => SpokeResult::Ok(Some((head.version, shape))),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Ok(_) => SpokeResult::Ok(None),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    /// A **target's** shape at `version`: the one read this type still performs, and only for a
    /// document that is not the source.
    async fn at(&mut self, document: &DocumentRef, version: u64) -> SpokeResult<Compiled> {
        debug_assert!(
            self.projection || document != &self.source,
            "a refresh serves the source from the projection or reports it unclassifiable"
        );
        let key = (
            document.collection.clone(),
            document.entry_id.clone(),
            version,
        );
        if !self.cache.contains_key(&key) {
            let bytes = match self
                .store
                .blob(&DocumentVersion {
                    document: document.clone(),
                    version,
                })
                .await
            {
                Ok(bytes) => bytes,
                // The store answers `NotFound` only when the version is not on the document's
                // chain; a chain that names a commit whose object is missing is a storage fault
                // and arrives as `ProviderFailed`, refused below. So this branch is exactly one
                // anchor's classification gap — named by `evidence_for`, never a rebuild abort.
                Err(KnowledgeError::NotFound(_)) => return missing_version(document, version),
                Err(error) => {
                    return store_refusal(
                        &format!(
                            "version {version} of {}:{} could not be read",
                            document.collection, document.entry_id
                        ),
                        &error,
                    )
                }
            };
            let compilation = compiler::compile(&bytes);
            self.cache.insert(
                key.clone(),
                Compiled {
                    digest: compilation.digest,
                    fingerprints: compilation
                        .sections
                        .into_iter()
                        .map(|section| (section.id, section.fingerprint))
                        .collect(),
                },
            );
        }
        SpokeResult::Ok(self.cache.get(&key).expect("just inserted").clone())
    }
}

/// The shapes the source's stored findings were classified against, **merged per version**.
///
/// A section-level row stores its cited section's fingerprint and a document-level row the
/// whole-document digest, so one version's shape accumulates every citation of it: two anchors
/// citing the same old version contribute two sections to one shape, which is what keeps the second
/// from replacing the first.
///
/// The shapes live in `anchor_cited_shapes`, written by every classification, so the recompute's
/// input does not depend on what the previous pass wrote: a no-drift pass deletes the finding
/// rows, and a shape stored only on a row would die with it.
async fn cited_shapes(
    connection: &ConnectionHandle,
    document: &DocumentRef,
) -> SpokeResult<BTreeMap<u64, Compiled>> {
    let rows = ok!(read_cited_shapes(connection, &document.collection, &document.entry_id).await);
    let mut found: BTreeMap<u64, Compiled> = BTreeMap::new();
    for shape in rows {
        let entry = found
            .entry(shape.cited_version)
            .or_insert_with(|| Compiled {
                digest: String::new(),
                fingerprints: BTreeMap::new(),
            });
        if let Some(digest) = shape.digest {
            entry.digest = digest;
        }
        if let Some(fingerprint) = shape.fingerprint {
            entry.fingerprints.insert(shape.section_id, fingerprint);
        }
    }
    SpokeResult::Ok(found)
}

/// One compiled shape as the same value a projection supplies.
fn compiled_of(shape: ProjectedShape) -> Compiled {
    Compiled {
        digest: shape.digest,
        fingerprints: shape.fingerprints,
    }
}

/// One declared change of one section, with its successors resolved against the documents that are
/// published.
struct Declaration {
    kind: LineageKind,
    /// Successors the target document's head shows, in declaration order.
    published: Vec<Successor>,
    /// Successors the target document cannot show: no head, or no such section in it.
    unpublished: Vec<Successor>,
}

/// One successor: its document, its section id, and the fingerprint the published document gives it.
struct Successor {
    document: DocumentRef,
    section: String,
    /// The published fingerprint, or `None` when the successor is unpublished.
    fingerprint: Option<String>,
}

impl Successor {
    fn detail(&self) -> Value {
        json!({
            "collection": self.document.collection,
            "entry_id": self.document.entry_id,
            "section": self.section,
        })
    }
}

async fn head_of(
    store: &GitDocumentStore,
    document: &DocumentRef,
) -> SpokeResult<Option<mindcore_spi::knowledge::DocumentHead>> {
    match store.head(document).await {
        Ok(head) => SpokeResult::Ok(head),
        Err(error) => store_refusal("the document head could not be read", &error),
    }
}

/// The retained records whose operation settled, in input order.
///
/// A record whose operation is still undecided — or was discarded and will never decide — declares
/// nothing: it describes an intention, not a publication. `settled_outcome` answers `Some` only after
/// the batch settled, so this one read is the whole filter.
async fn settled_records<'a>(
    store: &GitDocumentStore,
    lineage: &'a [Retained],
) -> SpokeResult<Vec<&'a Retained>> {
    // One job for the whole set: the records are read on the worker, never one submission each.
    let references: Vec<String> = lineage
        .iter()
        .map(|retained| retained.reference.clone())
        .collect();
    let answers = match super::git_job(store, move |store| {
        references
            .iter()
            .map(|reference| store.settled_for_ref(reference))
            .collect::<Vec<_>>()
    })
    .await
    {
        Ok(answers) => answers,
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let mut settled = Vec::with_capacity(lineage.len());
    for (retained, answer) in lineage.iter().zip(answers) {
        match answer {
            Ok(true) => settled.push(retained),
            Ok(false) => {}
            Err(error) => {
                return store_refusal(
                    &format!("the settlement at {} could not be read", retained.reference),
                    &error,
                )
            }
        }
    }
    SpokeResult::Ok(settled)
}

/// Every declared change of `document`'s sections, keyed by the section it replaces.
///
/// A move or a split resolves against its **target** document's published head — never against a
/// same-named section of the source, which is a different section — and a target that has no head or
/// whose head lacks the section is unpublished. A rename stays in the source, so it resolves against
/// `at_head`.
async fn declarations(
    lineage: &[&Retained],
    document: &DocumentRef,
    shapes: &mut Shapes<'_>,
    at_head: &Compiled,
) -> SpokeResult<BTreeMap<String, Declaration>> {
    let mut kinds: BTreeMap<String, LineageKind> = BTreeMap::new();
    for binding in lineage
        .iter()
        .flat_map(|retained| retained.record.bindings.iter())
    {
        if &binding.document != document {
            continue;
        }
        match kinds.get(&binding.from_section) {
            Some(kind) if *kind != binding.kind => {
                return corrupt(
                    "lineage record",
                    &format!(
                        "section {} is declared as both {} and {}",
                        binding.from_section,
                        kind.as_str(),
                        binding.kind.as_str()
                    ),
                )
            }
            Some(_) => {}
            None => {
                kinds.insert(binding.from_section.clone(), binding.kind);
            }
        }
        // §3.4: the writer proves the shape; a reader that has to guess is looking at a desync.
        let shaped = match binding.kind {
            LineageKind::Rename | LineageKind::Delete => binding.target.is_none(),
            LineageKind::Move | LineageKind::Split => binding.target.is_some(),
            // A supersede names its successor in the source document or another one.
            LineageKind::Supersedes => true,
        };
        if !shaped {
            return corrupt(
                "lineage record",
                &format!(
                    "section {} is declared as {} with {}target document",
                    binding.from_section,
                    binding.kind.as_str(),
                    if binding.target.is_some() {
                        "a "
                    } else {
                        "no "
                    }
                ),
            );
        }
    }

    // One section is one declaration: two records declaring different kinds for it are a desync the
    // classification cannot resolve, and the duplicate is already refused at the write.
    let mut declared: BTreeMap<String, Declaration> = BTreeMap::new();
    for (from_section, kind) in kinds {
        declared.insert(
            from_section.clone(),
            Declaration {
                kind,
                published: Vec::new(),
                unpublished: Vec::new(),
            },
        );
    }
    for binding in lineage
        .iter()
        .flat_map(|retained| retained.record.bindings.iter())
    {
        if &binding.document != document {
            continue;
        }
        let successor = match binding.kind {
            LineageKind::Delete => continue,
            LineageKind::Rename => Successor {
                document: document.clone(),
                section: binding.to_section.clone(),
                fingerprint: at_head.fingerprints.get(&binding.to_section).cloned(),
            },
            // A supersede resolves like a rename inside its own document and like a move across
            // documents; `target` is `None` exactly for the same-document case.
            LineageKind::Supersedes if binding.target.is_none() => Successor {
                document: document.clone(),
                section: binding.to_section.clone(),
                fingerprint: at_head.fingerprints.get(&binding.to_section).cloned(),
            },
            LineageKind::Move | LineageKind::Split | LineageKind::Supersedes => {
                let target = binding
                    .target
                    .clone()
                    .expect("the shape check above admitted only a target-carrying kind");
                // `Shapes::head` answers the source from its projection, so a split naming its own
                // document costs no blob read and cannot recompile the source.
                match ok!(shapes.head(&target).await) {
                    Some((_, target_head)) => Successor {
                        section: binding.to_section.clone(),
                        fingerprint: target_head.fingerprints.get(&binding.to_section).cloned(),
                        document: target,
                    },
                    None => Successor {
                        document: target,
                        section: binding.to_section.clone(),
                        fingerprint: None,
                    },
                }
            }
        };
        let declaration = declared
            .get_mut(&binding.from_section)
            .expect("every section with a binding has a declaration");
        if successor.fingerprint.is_some() {
            declaration.published.push(successor);
        } else {
            declaration.unpublished.push(successor);
        }
    }
    SpokeResult::Ok(declared)
}

/// The classification of one anchor.
fn classify(
    anchor: &Anchor,
    at_head: &Compiled,
    cited: &Cited,
    declared: Option<&Declaration>,
) -> Vec<Finding> {
    let Some(section) = anchor.section.as_deref() else {
        let Some(seen) = cited.digest.as_deref() else {
            return Vec::new();
        };
        return if at_head.digest == seen {
            Vec::new()
        } else {
            vec![Finding::new(
                FindingKind::DocumentModified,
                "",
                json!({"anchor_version": anchor.version}),
            )]
        };
    };
    // Only the version the owner actually read can show drift, and that version's fingerprint is
    // what admitted the anchor.
    let Some(seen) = cited.fingerprint.as_deref() else {
        return Vec::new();
    };
    match at_head.fingerprints.get(section) {
        Some(current) if current == seen => Vec::new(),
        Some(_) => vec![Finding::new(
            FindingKind::SectionModified,
            section,
            json!({"anchor_version": anchor.version}),
        )],
        None => deleted(anchor, section, seen, declared),
    }
}

/// The findings of a section the head no longer carries, classified by its declaration.
///
/// Rename and Move are `section_deleted` with their successor attached; Split is `section_split`;
/// Delete is `section_deleted` and `intentional`; an absence of any declaration is an undeclared
/// removal, `section_deleted` with no successor. Every unpublished target joins one
/// `lineage_target_unpublished` row, because the join key names the kind and the section and not the
/// target.
fn deleted(
    anchor: &Anchor,
    section: &str,
    seen: &str,
    declared: Option<&Declaration>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    let (kind, intentional, repairable, successors) = match declared {
        None => (FindingKind::SectionDeleted, false, false, Vec::new()),
        Some(declaration) => {
            let successors: Vec<Value> = declaration
                .published
                .iter()
                .map(Successor::detail)
                .collect();
            match declaration.kind {
                LineageKind::Delete => (FindingKind::SectionDeleted, true, false, successors),
                LineageKind::Rename => (
                    FindingKind::SectionDeleted,
                    false,
                    declaration.published.len() == 1
                        && declaration.published[0].fingerprint.as_deref() == Some(seen),
                    successors,
                ),
                // A move's successor lives in another document; `auto_repairable` is still a
                // fingerprint comparison, never a property of the kind.
                LineageKind::Move => (
                    FindingKind::SectionDeleted,
                    false,
                    declaration.published.len() == 1
                        && declaration.published[0].fingerprint.as_deref() == Some(seen),
                    successors,
                ),
                LineageKind::Split => (FindingKind::SectionSplit, false, false, successors),
                // A supersede is a declared overturn: the section is gone on purpose, and a
                // successor with different content is not an automatic repair.
                LineageKind::Supersedes => (FindingKind::SectionDeleted, true, false, successors),
            }
        }
    };
    let mut detail = json!({
        "anchor_version": anchor.version,
        "successors": successors,
    });
    if kind == FindingKind::SectionDeleted {
        detail["intentional"] = json!(intentional);
        detail["auto_repairable"] = json!(repairable);
    }
    findings.push(Finding::new(kind, section, detail));
    if let Some(declaration) = declared {
        if !declaration.unpublished.is_empty() {
            let targets: Vec<Value> = declaration
                .unpublished
                .iter()
                .map(Successor::detail)
                .collect();
            findings.push(Finding::new(
                FindingKind::LineageTargetUnpublished,
                section,
                json!({"anchor_version": anchor.version, "targets": targets}),
            ));
        }
    }
    findings
}

/// Every anchor naming `document`, read from the owner rows that carry it.
///
/// The liveness predicate is the tombstone rule of both tables at once: a `knowledge_entries` row is
/// retired by its `superseded_by` marker, and a cognition record retires with its carrier, which is
/// that same marker. A retired or revoked owner therefore yields no anchor even though its row and
/// payload stay.
async fn anchors_on(
    connection: &mut SqliteConnection,
    document: &DocumentRef,
) -> SpokeResult<Vec<Anchor>> {
    let mut found = Vec::new();

    let entries = sqlx::query(
        "SELECT collection, entry_id, payload FROM knowledge_entries \
         WHERE superseded_by IS NULL AND revoked_at IS NULL \
           AND json_extract(payload, '$.source_anchor.extensions.mindcore.document_anchor.collection') = ?1 \
           AND json_extract(payload, '$.source_anchor.extensions.mindcore.document_anchor.entry_id') = ?2",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(&mut *connection)
    .await;
    let entries = match entries {
        Ok(rows) => rows,
        Err(error) => {
            return storage(
                "the entries anchored to the document could not be read",
                &error,
            )
        }
    };
    for row in &entries {
        let payload = ok!(payload(row));
        let Some((section, version)) = decode_anchor(
            &payload["source_anchor"]["extensions"]["mindcore"]["document_anchor"],
            document,
        ) else {
            return corrupt("source_anchor", "it carries no anchor this layer writes");
        };
        found.push(Anchor {
            kind: if payload.get("adoption_anchor").is_some() {
                AnchorKind::AdoptedCopy
            } else {
                AnchorKind::Fact
            },
            collection: ok!(text(row, "collection")),
            entry_id: ok!(text(row, "entry_id")),
            record_id: None,
            section,
            version,
        });
    }

    let records = sqlx::query(
        "SELECT r.collection, r.entry_id, r.record_id, r.payload FROM cognition_records r \
         JOIN knowledge_entries k ON k.collection = r.collection AND k.entry_id = r.entry_id \
         WHERE k.superseded_by IS NULL AND k.revoked_at IS NULL \
           AND json_extract(r.payload, '$.extensions.mindcore.document_anchor.collection') = ?1 \
           AND json_extract(r.payload, '$.extensions.mindcore.document_anchor.entry_id') = ?2",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(&mut *connection)
    .await;
    let records = match records {
        Ok(rows) => rows,
        Err(error) => {
            return storage(
                "the records anchored to the document could not be read",
                &error,
            )
        }
    };
    for row in &records {
        let payload = ok!(payload(row));
        let Some((section, version)) = decode_anchor(
            &payload["extensions"]["mindcore"]["document_anchor"],
            document,
        ) else {
            return corrupt(
                "cognition extensions",
                "it carries no anchor this layer writes",
            );
        };
        found.push(Anchor {
            kind: AnchorKind::CognitionRecord,
            collection: ok!(text(row, "collection")),
            entry_id: ok!(text(row, "entry_id")),
            record_id: Some(ok!(text(row, "record_id"))),
            section,
            version,
        });
    }

    SpokeResult::Ok(found)
}

/// The `(section, version)` an anchor object names for `document`, or `None` when it names another
/// document or a shape this layer does not write.
fn decode_anchor(value: &Value, document: &DocumentRef) -> Option<(Option<String>, u64)> {
    let object = value.as_object()?;
    if object.get("collection")?.as_str()? != document.collection
        || object.get("entry_id")?.as_str()? != document.entry_id
    {
        return None;
    }
    let version = object
        .get("version")?
        .as_u64()
        .filter(|version| *version >= 1)?;
    let section = match object.get("section") {
        None => None,
        Some(Value::String(id)) if !id.is_empty() => Some(id.clone()),
        Some(_) => return None,
    };
    Some((section, version))
}

fn payload(row: &sqlx::sqlite::SqliteRow) -> SpokeResult<Value> {
    match serde_json::from_str::<Value>(&ok!(text(row, "payload"))) {
        Ok(value) => SpokeResult::Ok(value),
        Err(error) => corrupt("payload", &format!("it is not JSON: {error}")),
    }
}

fn text(row: &sqlx::sqlite::SqliteRow, name: &str) -> SpokeResult<String> {
    match row.try_get::<Option<String>, _>(name) {
        Ok(Some(value)) => SpokeResult::Ok(value),
        Ok(None) => corrupt(name, "it is NULL"),
        Err(error) => storage(&format!("the {name} column could not be read"), &error),
    }
}

fn store_refusal<T>(context: &str, error: &KnowledgeError) -> SpokeResult<T> {
    // A blocking job that did not finish keeps its cause: the host's fixed message and its
    // retryable details reach the caller instead of a flattened storage sentence.
    if let Some(reject) = error.host_blocking_refusal() {
        return SpokeResult::Reject(reject);
    }
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

/// The `details` marker of a cited version the chain does not carry: the caller tells that
/// anchor's classification gap apart from a storage failure and reports it (D25).
fn missing_version_marker() -> serde_json::Map<String, serde_json::Value> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("cited_version_missing".to_owned()),
    );
    details
}

fn missing_version<T>(document: &DocumentRef, version: u64) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "version {version} of {}:{} is not in the chain",
            document.collection, document.entry_id
        ),
        Some(missing_version_marker()),
    )
}

fn is_missing_version(reject: &spoke_operations::SpokeReject) -> bool {
    reject
        .details
        .as_ref()
        .and_then(|details| details.get("reason"))
        .and_then(|reason| reason.as_str())
        == Some("cited_version_missing")
}

/// One lease for a read the recompute issues beside its caller's statement.
async fn acquire(connection: &ConnectionHandle) -> SpokeResult<ConnectionLease> {
    match connection.acquire().await {
        Ok(lease) => SpokeResult::Ok(lease),
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the store connection could not be acquired: {error}"),
            None,
        ),
    }
}

fn storage<T>(context: &str, error: &sqlx::Error) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
}

fn corrupt<T>(column: &str, detail: &str) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("stored {column} is not a value this layer writes: {detail}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn anchor(section: Option<&str>, version: u64) -> Anchor {
        Anchor {
            kind: AnchorKind::Fact,
            collection: "c1".to_string(),
            entry_id: "ke_one".to_string(),
            record_id: None,
            section: section.map(str::to_string),
            version,
        }
    }

    fn compiled(sections: &[(&str, &str)], digest: &str) -> Compiled {
        Compiled {
            digest: digest.to_string(),
            fingerprints: sections
                .iter()
                .map(|(id, fingerprint)| (id.to_string(), fingerprint.to_string()))
                .collect(),
        }
    }

    fn declaration(
        kind: LineageKind,
        published: &[(&str, &str, &str)],
        unpublished: &[(&str, &str)],
    ) -> Declaration {
        let successor = |entry: &str, section: &str, fingerprint: Option<&str>| Successor {
            document: DocumentRef {
                collection: "c1".to_string(),
                entry_id: entry.to_string(),
            },
            section: section.to_string(),
            fingerprint: fingerprint.map(str::to_string),
        };
        Declaration {
            kind,
            published: published
                .iter()
                .map(|(entry, section, fingerprint)| successor(entry, section, Some(fingerprint)))
                .collect(),
            unpublished: unpublished
                .iter()
                .map(|(entry, section)| successor(entry, section, None))
                .collect(),
        }
    }

    /// Every spelling round trips back to its variant, and an unknown text parses to `None`.
    ///
    /// Mutation: give two variants the same spelling in `as_str` and the second one's round trip
    /// returns the first variant below. A changed-but-still-unique spelling is *not* a mutation this
    /// test kills, because `parse` compares against the changed `as_str`; nor is a variant missing
    /// from `ALL`, because this iterates `ALL` and not the enum.
    #[test]
    fn every_kind_has_one_spelling_and_it_round_trips() {
        for kind in FindingKind::ALL {
            assert_eq!(
                FindingKind::parse(kind.as_str()),
                Some(kind),
                "{kind:?} does not round trip through its own spelling"
            );
        }
        let spellings: Vec<&str> = FindingKind::ALL.iter().map(|kind| kind.as_str()).collect();
        let mut unique = spellings.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            spellings.len(),
            "two variants share a spelling: {spellings:?}"
        );
        assert_eq!(FindingKind::parse("section_move"), None, "an unknown text");
    }

    /// The four declared kinds and the undeclared removal are five distinct classifications, and a
    /// split never reports as a deletion.
    ///
    /// Mutation: classify every declaration as `section_deleted` and the delete's `intentional` and
    /// the split's kind both fail below.
    #[test]
    fn a_declaration_classifies_by_its_kind_not_its_shape() {
        let head = compiled(&[("kept", "same")], "head");

        // (kind, expected finding kind, `intentional` when the kind carries it, successors)
        type Case = (
            LineageKind,
            FindingKind,
            Option<bool>,
            &'static [(&'static str, &'static str, &'static str)],
        );
        let cases: Vec<Case> = vec![
            (
                LineageKind::Delete,
                FindingKind::SectionDeleted,
                Some(true),
                &[],
            ),
            (
                LineageKind::Rename,
                FindingKind::SectionDeleted,
                Some(false),
                &[("c1", "kept", "other")],
            ),
            (
                LineageKind::Move,
                FindingKind::SectionDeleted,
                Some(false),
                &[("c2", "kept", "seen")],
            ),
            (
                LineageKind::Split,
                FindingKind::SectionSplit,
                None,
                &[("c1", "kept", "other")],
            ),
        ];
        for (kind, expected_kind, intentional, successors) in cases {
            let declared = declaration(kind, successors, &[]);
            let findings = deleted(&anchor(Some("gone"), 1), "gone", "seen", Some(&declared));
            let row = findings.first().expect("one row");
            assert_eq!(row.kind, expected_kind, "{kind:?}");
            match intentional {
                Some(intentional) => {
                    assert_eq!(row.detail["intentional"], json!(intentional), "{kind:?}")
                }
                // A split carries no single repair target and no intent flag: its whole shape is the
                // set of successors.
                None => assert!(
                    row.detail.get("auto_repairable").is_none(),
                    "{kind:?} carries no auto_repairable"
                ),
            }
            assert_eq!(
                row.detail["successors"].as_array().map(Vec::len),
                Some(successors.len()),
                "{kind:?} lists every published successor in one row"
            );
        }

        let undeclared = deleted(&anchor(Some("gone"), 1), "gone", "seen", None);
        assert_eq!(undeclared.len(), 1);
        assert_eq!(undeclared[0].kind, FindingKind::SectionDeleted);
        assert_eq!(undeclared[0].detail["intentional"], json!(false));
        assert_eq!(undeclared[0].detail["successors"], json!([]));

        // A rename whose successor still carries the cited body is the one repairable case.
        let equal = declaration(LineageKind::Rename, &[("c1", "kept", "seen")], &[]);
        let row = deleted(&anchor(Some("gone"), 1), "gone", "seen", Some(&equal));
        assert_eq!(row[0].detail["auto_repairable"], json!(true));

        // A move into another document compares the same fingerprint, so a successor whose body
        // differs is listed but is not repairable.
        let drifted = declaration(LineageKind::Move, &[("c2", "kept", "other")], &[]);
        let row = deleted(&anchor(Some("gone"), 1), "gone", "seen", Some(&drifted));
        assert_eq!(row[0].kind, FindingKind::SectionDeleted);
        assert_eq!(row[0].detail["successors"][0]["entry_id"], json!("c2"));
        assert_eq!(row[0].detail["auto_repairable"], json!(false));
        assert!(
            head.fingerprints.contains_key("kept"),
            "the source head is not the document a move resolves against"
        );
    }

    /// Every unpublished target joins one row, so two missing successors cannot collide on the key.
    ///
    /// Mutation: emit one row per unpublished target and this returns two rows with one key.
    #[test]
    fn unpublished_targets_aggregate_into_one_row() {
        let declared = declaration(LineageKind::Split, &[], &[("c2", "one"), ("c3", "two")]);
        let findings = deleted(&anchor(Some("gone"), 1), "gone", "seen", Some(&declared));
        assert_eq!(findings.len(), 2, "one split row and one unpublished row");
        let unpublished = findings
            .iter()
            .find(|finding| finding.kind == FindingKind::LineageTargetUnpublished)
            .expect("the unpublished row");
        assert_eq!(
            unpublished.detail["targets"].as_array().map(Vec::len),
            Some(2),
            "both targets are members of the one row"
        );
        let mut kinds = findings.iter().map(|finding| finding.kind);
        let first = kinds.next();
        assert!(
            kinds.all(|kind| Some(kind) != first),
            "no two findings of one section share a kind, so their keys cannot collide"
        );
    }
}

/// Q01-AC15: the retained lineage enumeration is a Git read, so it runs on the host's worker.
#[cfg(test)]
mod offload_tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_retained_records_are_read_on_the_host_worker() {
        let temp = TempDir::new().expect("temporary root");
        let store =
            GitDocumentStore::init(temp.path().join("knowledge.git")).expect("a bare repository");
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let watched = store.with_host_services(services);
        let awaiting = std::thread::current().id();
        let records = match retained(&watched).await {
            SpokeResult::Ok(records) => records,
            SpokeResult::Reject(reject) => panic!("the retained records: {reject:?}"),
        };
        assert!(records.is_empty(), "a fresh repository retains nothing");
        let ran = ran_on.lock().expect("worker record");
        assert!(!ran.is_empty(), "the lineage read ran on the host's worker");
        assert!(
            ran.iter().all(|id| *id != awaiting),
            "the lineage was read off the awaiting task: {ran:?}"
        );
    }
}

/// Q01-AC18: the retained-lineage read is a Git job; a job that did not finish answers the host's
/// own refusal, details included.
#[cfg(test)]
mod refusal_tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn a_join_failure_keeps_the_hosts_refusal() {
        let temp = TempDir::new().expect("temporary root");
        let store = GitDocumentStore::init(temp.path().join("knowledge.git"))
            .expect("a store")
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        let reject = match retained(&store).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(records) => panic!("a failed worker cannot answer: {records:?}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }
}
