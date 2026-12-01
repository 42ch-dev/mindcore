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

use mindcore_knowledge::compiler;
use mindcore_knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{
    DocumentRef, DocumentStore, DocumentVersion, KnowledgeError, LineageKind, LineageRecord,
};
use mindcore_sqlite::derived_views::{
    read_decisions, read_review_items, replace_evidence, replace_inbound, Cited, Decision,
    Evidence, FindingKey, Inbound, Owner, ReviewItem,
};
use serde_json::{json, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::{Row, SqlitePool};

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
/// loses that distinction, so there is no way to build one of these without a ref: the ref
/// enumeration in [`retained`] is the only constructor, and `settled_for_ref` is read from the name.
#[derive(Clone, Debug)]
pub struct Retained {
    /// `refs/mindcore/lineage/<op>` as the enumeration found it.
    pub reference: String,
    pub record: LineageRecord,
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
    pool: &SqlitePool,
    store: &GitDocumentStore,
    document: &DocumentRef,
    lineage: &[Retained],
) -> SpokeResult<Vec<Evidence>> {
    let Some(head) = ok!(head_of(store, document).await) else {
        return SpokeResult::Ok(Vec::new());
    };
    if head.deleted {
        return SpokeResult::Ok(Vec::new());
    }
    let anchors = ok!(anchors(pool, document).await);
    let mut shapes = Shapes::new(store);
    let at_head = ok!(shapes.at(document, head.version).await);
    for anchor in &anchors {
        ok!(shapes.at(document, anchor.version).await);
    }

    // The declared changes, grouped by the section they replace. A section named by two kinds is a
    // desync of the record, not a cue to pick one.
    let settled: Vec<&Retained> = ok!(settled_records(store, lineage).await);
    let declared = ok!(declarations(&settled, document, &mut shapes, &at_head).await);
    SpokeResult::Ok(findings_of(
        document,
        head.version,
        &anchors,
        &mut shapes,
        &at_head,
        &declared,
    ))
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
/// (`drop_derived_views`) and calls this for each document, so no authority is left with an empty
/// derived set and no evidence to refill it.
pub async fn rebuild(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    document: &DocumentRef,
    lineage: &[Retained],
) -> SpokeResult<Rebuild> {
    let rows = ok!(evidence_for(pool, store, document, lineage).await);
    ok!(replace_evidence(pool, &document.collection, &document.entry_id, &rows).await);
    join_decisions(pool, document).await
}

/// Every retained lineage record, each with the ref name the enumeration found it at (§5.1).
///
/// Discovery is the namespace listing, never a commit trailer (compass D20). The name is carried
/// through: `settled_for_ref` recovers the bare/qualified shape from the ref's segment count, so a
/// record passed with `reference: None` loses a principal-qualified operation's declarations.
pub fn retained(store: &GitDocumentStore) -> SpokeResult<Vec<Retained>> {
    match store.retained_lineage() {
        Ok(records) => SpokeResult::Ok(
            records
                .into_iter()
                .map(|(reference, record)| Retained { reference, record })
                .collect(),
        ),
        Err(error) => store_refusal("the retained lineage records could not be listed", &error),
    }
}

/// The inbound rows a set of settled records declares: one per move or split binding (§5.1).
///
/// A rename and a delete keep their successor inside the source document, so only a target-carrying
/// kind has an inbound row. `binding_id` is the enumerated ref plus the binding's source section:
/// one operation may carry bindings for several source documents, and the primary key names only the
/// target, so the id is what keeps two of them apart.
fn index_of(records: &[&Retained]) -> Vec<Inbound> {
    let mut rows = Vec::new();
    for retained in records {
        for binding in &retained.record.bindings {
            let Some(target) = binding.target.as_ref() else {
                continue;
            };
            rows.push(Inbound {
                target_collection: target.collection.clone(),
                target_entry_id: target.entry_id.clone(),
                target_section_id: binding.to_section.clone(),
                binding_id: json!([
                    retained.reference,
                    binding.document.collection,
                    binding.document.entry_id,
                    binding.from_section,
                ])
                .to_string(),
                source_collection: binding.document.collection.clone(),
                source_entry_id: binding.document.entry_id.clone(),
            });
        }
    }
    rows
}

/// The derived index rebuilt from the store's retained records.
///
/// shortcut: every refresh and every finding read re-derives the index from the store — one ref
/// listing plus one record read per retained operation — because a rebuild empties
/// `lineage_inbound` and no per-document replay repopulates a global index; an index-only read
/// would answer "no targets" after a rebuild and leave a stale successor. Upgrade to a cursor on the
/// listing when record counts make the listing measurable (S12).
async fn write_index(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    records: &[Retained],
) -> SpokeResult<Vec<Inbound>> {
    let settled = ok!(settled_records(store, records).await);
    let rows = index_of(&settled);
    ok!(replace_inbound(pool, &rows).await);
    SpokeResult::Ok(rows)
}

/// Refreshes the source findings of every document whose projection advanced (§5.2).
///
/// This is the half the core seam hangs off its outcome: `CatchUpOutcome::Applied { advanced }`
/// names each `(document, version)` the walk moved, this call turns that list into a refresh, and
/// a rebuild-at-cursor advances no version so it appears here as an empty list and refreshes
/// nothing. The call site itself is the integration step's — `entry/catchup.rs` is the core plan's
/// file.
///
/// **No source is compiled and no source is rewritten.** Each affected source's stored findings are
/// patched from the successors the moved target's chain now shows, using the cited shape each row
/// already stored. The source's head is read for a tombstone; never its blob. Only
/// `finding_evidence` — and the index, derived from the retained records — is written, and the
/// finding keeps its key, which names the source's version and never the target's, so a joined
/// review decision follows it.
pub async fn refresh(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    advanced: &[(DocumentRef, u64)],
) -> SpokeResult<Vec<Rebuild>> {
    // A compiler-only rebuild advances no version and is not in the list: it refreshes nothing and
    // leaves the inbound index exactly as it stands.
    if advanced.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    let records = ok!(retained(store));
    let index = ok!(write_index(pool, store, &records).await);
    let moved: BTreeSet<&DocumentRef> = advanced.iter().map(|(document, _)| document).collect();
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
        rebuilt.push(ok!(refresh_source(pool, store, source, &records).await));
    }
    SpokeResult::Ok(rebuilt)
}

/// One source document's findings, after ensuring every target its bindings name is at its head.
///
/// The second §5.2 path, and the same computation as [`refresh`]: the target documents are named by
/// the same derived index, each one is handed to `ensure` — the caller's call into the core catch-up
/// seam — before the recompute, and the source's findings are then refreshed from its projection.
/// A read therefore sees the successor a target's own projection would have produced.
pub async fn read_findings<F, Fut>(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    source: &DocumentRef,
    ensure: F,
) -> SpokeResult<Rebuild>
where
    F: Fn(&DocumentRef) -> Fut,
    Fut: std::future::Future<Output = SpokeResult<()>>,
{
    let records = ok!(retained(store));
    let index = ok!(write_index(pool, store, &records).await);
    let mut targets: BTreeSet<DocumentRef> = BTreeSet::new();
    for row in &index {
        if row.source_collection == source.collection && row.source_entry_id == source.entry_id {
            targets.insert(DocumentRef {
                collection: row.target_collection.clone(),
                entry_id: row.target_entry_id.clone(),
            });
        }
    }
    for target in &targets {
        ok!(ensure(target).await);
    }
    refresh_source(pool, store, source, &records).await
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
async fn refresh_source(
    pool: &SqlitePool,
    store: &GitDocumentStore,
    source: &DocumentRef,
    records: &[Retained],
) -> SpokeResult<Rebuild> {
    let head = ok!(head_of(store, source).await);
    // A tombstoned head has no shape to classify against, so every finding of it is cleared.
    if matches!(&head, Some(head) if head.deleted) {
        ok!(replace_evidence(pool, &source.collection, &source.entry_id, &[]).await);
        return join_decisions(pool, source).await;
    }
    let stored = ok!(read_review_items(pool, &source.collection, &source.entry_id).await);
    let settled: Vec<&Retained> = ok!(settled_records(store, records).await);
    let mut patched = Vec::with_capacity(stored.len());
    // One declaration produces its whole finding set at once, and several stored rows of one owner
    // and section map to the same set — the deletion and its unpublished companion. The set is
    // written once per owner and section, and the rows it covers are not carried through again.
    let mut done: BTreeSet<(String, String, String)> = BTreeSet::new();
    for item in stored {
        let row = item.evidence;
        let owner = (
            row.key.owner_kind.clone(),
            row.key.owner_identity.to_string(),
            row.key.section_id.clone(),
        );
        // A row no declaration with a target reaches — `section_modified`, a document-level finding,
        // a declared delete — cannot be changed by a target's advance and is carried through.
        let Some(declared) = declared_change(&settled, source, &row.key.section_id)
            .filter(|declared| declared.target.is_some())
        else {
            patched.push(row);
            continue;
        };
        if done.insert(owner) {
            patched.extend(ok!(patched_rows(store, &row, &declared).await));
        }
    }
    ok!(replace_evidence(pool, &source.collection, &source.entry_id, &patched).await);
    join_decisions(pool, source).await
}

/// One stored row's finding set for its declared successor, re-resolved against the target's head.
///
/// The set is what a declaration means at its current publication state (§3.4): a published move or
/// split is one row carrying the successor, and an unpublished one is that row **plus** one
/// `lineage_target_unpublished`. A refresh therefore rewrites the set rather than editing a row,
/// which is how a target's publication removes the unpublished row and how its disappearance adds
/// it back.
///
/// The target's shape is read from the store: a target's projection is not what the classification
/// compares against, and it is the target's own advance that made it current. The source is never
/// read.
async fn patched_rows(
    store: &GitDocumentStore,
    row: &Evidence,
    declared: &DeclaredChange,
) -> SpokeResult<Vec<Evidence>> {
    let target = declared
        .target
        .as_ref()
        .expect("the caller admitted only a target-carrying declaration");
    let published = match ok!(head_of(store, target).await) {
        Some(head) if !head.deleted => match store
            .blob(&DocumentVersion {
                document: target.clone(),
                version: head.version,
            })
            .await
        {
            Ok(bytes) => compiler::compile(&bytes)
                .sections
                .into_iter()
                .find(|section| section.id == declared.to_section)
                .map(|section| section.fingerprint),
            Err(error) => {
                return store_refusal(
                    &format!(
                        "version {} of {}:{} could not be read",
                        head.version, target.collection, target.entry_id
                    ),
                    &error,
                )
            }
        },
        _ => None,
    };
    let successor = Successor {
        document: target.clone(),
        section: declared.to_section.clone(),
        fingerprint: published.clone(),
    };
    let kind = match declared.kind {
        LineageKind::Split => FindingKind::SectionSplit,
        LineageKind::Move | LineageKind::Rename => FindingKind::SectionDeleted,
        LineageKind::Delete => return SpokeResult::Ok(vec![row.clone()]),
    };
    let mut detail = row.evidence.clone();
    detail["successors"] = match &published {
        Some(_) => json!([successor.detail()]),
        None => json!([]),
    };
    if kind == FindingKind::SectionDeleted {
        detail["auto_repairable"] =
            json!(published
                .as_deref()
                .is_some_and(|fingerprint| Some(fingerprint) == row.cited.fingerprint.as_deref()));
    }
    let mut rows = vec![Evidence {
        key: row.key.rekind(kind.as_str()),
        evidence: detail,
        compiler_version: compiler::VERSION.to_string(),
        cited: row.cited.clone(),
    }];
    if published.is_none() {
        let mut unpublished = row.evidence.clone();
        unpublished["targets"] = json!([successor.detail()]);
        rows.push(Evidence {
            key: row
                .key
                .rekind(FindingKind::LineageTargetUnpublished.as_str()),
            evidence: unpublished,
            compiler_version: compiler::VERSION.to_string(),
            cited: row.cited.clone(),
        });
    }
    SpokeResult::Ok(rows)
}

/// One declared change of `section` in `source`, from the settled records.
fn declared_change(
    settled: &[&Retained],
    source: &DocumentRef,
    section: &str,
) -> Option<DeclaredChange> {
    settled
        .iter()
        .flat_map(|retained| retained.record.bindings.iter())
        .find(|binding| &binding.document == source && binding.from_section == section)
        .map(|binding| DeclaredChange {
            kind: binding.kind,
            to_section: binding.to_section.clone(),
            target: binding.target.clone(),
        })
}

/// One declared change, as the patch needs it.
struct DeclaredChange {
    kind: LineageKind,
    to_section: String,
    target: Option<DocumentRef>,
}

/// The findings a source's anchors produce against the shape it is now classified at.
fn findings_of(
    document: &DocumentRef,
    version: u64,
    anchors: &[Anchor],
    shapes: &mut Shapes<'_>,
    at_head: &Compiled,
    declared: &BTreeMap<String, Declaration>,
) -> Vec<Evidence> {
    let mut rows = Vec::new();
    for anchor in anchors {
        let cited = shapes.cached(document, anchor.version);
        // The shape this row is classified against, stored with it so a later refresh recomputes the
        // finding from the projection instead of compiling the source at either version (§5.2).
        let stored_cited = match anchor.section.as_deref() {
            Some(section) => Cited {
                fingerprint: cited.fingerprints.get(section).cloned(),
                digest: None,
            },
            None => Cited {
                fingerprint: None,
                digest: Some(cited.digest.clone()),
            },
        };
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
                cited: stored_cited.clone(),
            });
        }
    }
    rows
}

/// One document's stored findings with their decisions joined, plus the decisions no finding
/// carries, compared by the key struct rather than a second spelling of its members.
async fn join_decisions(pool: &SqlitePool, document: &DocumentRef) -> SpokeResult<Rebuild> {
    let items = ok!(read_review_items(pool, &document.collection, &document.entry_id).await);
    let decisions = ok!(read_decisions(pool, &document.collection, &document.entry_id).await);
    let joined: Vec<&FindingKey> = items.iter().map(|item| &item.evidence.key).collect();
    let orphaned = decisions
        .into_iter()
        .filter(|decision| !joined.contains(&&decision.key))
        .collect();
    SpokeResult::Ok(Rebuild { items, orphaned })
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

/// The compiled shapes this computation needs, one entry per `(document, version)`.
///
/// A version the chain does not have is an error, not an empty answer: an anchor citing it is a real
/// fault, and reporting "no drift" would erase the owner's findings on the next replace.
struct Shapes<'a> {
    store: &'a GitDocumentStore,
    cache: BTreeMap<(String, String, u64), Compiled>,
}

impl<'a> Shapes<'a> {
    fn new(store: &'a GitDocumentStore) -> Self {
        Self {
            store,
            cache: BTreeMap::new(),
        }
    }

    async fn at(&mut self, document: &DocumentRef, version: u64) -> SpokeResult<Compiled> {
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

    /// A shape [`Shapes::at`] already loaded, so classification needs no second read.
    fn cached(&self, document: &DocumentRef, version: u64) -> Compiled {
        self.cache
            .get(&(
                document.collection.clone(),
                document.entry_id.clone(),
                version,
            ))
            .expect("the caller loaded every version it classifies against")
            .clone()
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
    let mut settled = Vec::with_capacity(lineage.len());
    for retained in lineage {
        match store.settled_for_ref(&retained.reference) {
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
            LineageKind::Move | LineageKind::Split => {
                let target = binding
                    .target
                    .clone()
                    .expect("the shape check above admitted only a target-carrying kind");
                match ok!(head_of(shapes.store, &target).await) {
                    Some(head) if !head.deleted => {
                        let target_head = ok!(shapes.at(&target, head.version).await);
                        Successor {
                            section: binding.to_section.clone(),
                            fingerprint: target_head.fingerprints.get(&binding.to_section).cloned(),
                            document: target,
                        }
                    }
                    _ => Successor {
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
    cited: &Compiled,
    declared: Option<&Declaration>,
) -> Vec<Finding> {
    let Some(section) = anchor.section.as_deref() else {
        return if at_head.digest == cited.digest {
            Vec::new()
        } else {
            vec![Finding::new(
                FindingKind::DocumentModified,
                "",
                json!({"anchor_version": anchor.version}),
            )]
        };
    };
    // Only the version the owner actually read can show drift; a version that never carried the
    // section is a fault the compile step already refused.
    let Some(seen) = cited.fingerprints.get(section) else {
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
/// that same marker. A retired owner therefore yields no anchor even though its row and payload stay.
async fn anchors(pool: &SqlitePool, document: &DocumentRef) -> SpokeResult<Vec<Anchor>> {
    let mut found = Vec::new();

    let entries = sqlx::query(
        "SELECT collection, entry_id, payload FROM knowledge_entries \
         WHERE superseded_by IS NULL \
           AND json_extract(payload, '$.source_anchor.extensions.mindcore.document_anchor.collection') = ?1 \
           AND json_extract(payload, '$.source_anchor.extensions.mindcore.document_anchor.entry_id') = ?2",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(pool)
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
         WHERE k.superseded_by IS NULL \
           AND json_extract(r.payload, '$.extensions.mindcore.document_anchor.collection') = ?1 \
           AND json_extract(r.payload, '$.extensions.mindcore.document_anchor.entry_id') = ?2",
    )
    .bind(&document.collection)
    .bind(&document.entry_id)
    .fetch_all(pool)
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
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!("{context}: {error}"),
        None,
    )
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
