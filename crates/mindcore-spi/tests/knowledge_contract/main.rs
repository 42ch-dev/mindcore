//! The Knowledge seam contract suite.
//!
//! This file is the only admission evidence for a Knowledge provider: three
//! groups — [`read::read_group`], [`write_refusal::write_refusal_group`],
//! [`writable::writable_publication_group`] — that a provider runs through a
//! `&dyn` binding, plus [`external::ExternalStore`], a complete implementation
//! of all three traits written outside the defining crate.
//!
//! A provider is only required to pass the groups it declares: a read-only
//! provider runs the read and write-refusal groups and is never handed a
//! publication case.

mod admission;
mod external;
mod git;
mod read;
mod writable;
mod write_refusal;

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use async_trait::async_trait;

use mindcore_spi::knowledge::{MemoryDocumentStore, MemoryReadBinding, ReadOnlyDocumentStore};
use mindcore_spi::{
    AttemptCredential, BatchCredential, BatchOutcome, ChangeEntry, Compilation, Compiler,
    DocumentDiff, DocumentHead, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError,
    LineageBinding, LineageKind, LineageRecord, PublishOutcome, ReadBinding, ReadScope, Section,
    StageRequest, StagedCandidate, StoreCapabilities,
};

/// The capability name every write method of a non-publishing provider refuses with.
const CAPABILITY_PUBLISH: &str = "knowledge.publish";
/// The capability name a strict batch is refused with.
const CAPABILITY_ATOMIC: &str = "knowledge.publish.atomic";
const COLLECTION: &str = "mind:contract";
const MIND: &str = "spc_contract";

/// Version one of the read fixture: one section, whose span is the whole blob.
const V1: &[u8] = b"# Alpha\n\none\n";
/// Version two: two sections, so the second span is not the whole blob.
const V2: &[u8] = b"# Alpha\n\none\n\n## Beta\n\ntwo\n";
/// Version three: the head. `Beta` is removed, `Gamma` added, and a fenced
/// `# Decoy` proves the heading rule skips fenced code.
const V3: &[u8] = b"# Alpha\n\none\n\n## Gamma\n\nthree\n\n```\n# Decoy\n```\n";
/// The seeded head version: [`V3`] is the third and last fixture version.
const SEEDED_HEAD: u64 = 3;
/// The byte offset of `## Beta` inside [`V2`].
const V2_BETA_OFFSET: usize = 14;
/// The `Beta` section of [`V2`]: the non-first span a pinned handle must name.
const V2_BETA: &[u8] = b"## Beta\n\ntwo\n";

fn refusal() -> KnowledgeError {
    KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH)
}

/// The read fixture's document.
fn document() -> DocumentRef {
    doc("alpha")
}

fn doc(entry_id: &str) -> DocumentRef {
    DocumentRef {
        collection: COLLECTION.to_owned(),
        entry_id: entry_id.to_owned(),
    }
}

fn scope() -> ReadScope {
    ReadScope {
        mind: MIND.to_owned(),
        collection: COLLECTION.to_owned(),
    }
}

/// The diagnostic spelling of an address. Never a key: two distinct addresses
/// can print alike (`a/b`+`c` and `a`+`b/c`).
fn label(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

fn version(document: &DocumentRef, number: u64) -> DocumentVersion {
    DocumentVersion {
        document: document.clone(),
        version: number,
    }
}

/// The operation id the read fixture's lineage record is seeded under.
const SEEDED_OPERATION: &str = "op-seed";

/// The lineage record every read group asserts through `lineage`.
fn seeded_record() -> LineageRecord {
    record(SEEDED_OPERATION)
}

fn record(operation_id: &str) -> LineageRecord {
    binding_record(operation_id, &document())
}

/// A record whose single binding names `document`, so a fixture that stages a
/// different document can be described by the record it writes.
fn binding_record(operation_id: &str, document: &DocumentRef) -> LineageRecord {
    LineageRecord {
        operation_id: operation_id.to_owned(),
        bindings: vec![LineageBinding {
            document: document.clone(),
            from_section: "Alpha".to_owned(),
            to_section: "Beta".to_owned(),
            kind: LineageKind::Rename,
            target: None,
        }],
    }
}

/// Stage one candidate, the shape every group uses.
async fn stage(
    store: &dyn DocumentStore,
    attempt: &AttemptCredential,
    document: &DocumentRef,
    base: Option<u64>,
    bytes: &[u8],
) -> StagedCandidate {
    stage_at(
        store,
        attempt,
        document,
        &format!("docs/{}.md", document.entry_id),
        base,
        bytes,
    )
    .await
}

/// Stage with a caller-chosen canonical path. The identity is the address, not
/// the path, so two documents may share one path and one document may use any.
async fn stage_at(
    store: &dyn DocumentStore,
    attempt: &AttemptCredential,
    document: &DocumentRef,
    path: &str,
    base: Option<u64>,
    bytes: &[u8],
) -> StagedCandidate {
    store
        .stage(StageRequest {
            document,
            path,
            bytes,
            expected_base: base,
            attempt,
        })
        .await
        .expect("stage")
}

/// Seed the read fixture: three versions of [`document`], plus one lineage
/// record the read group asserts without writing.
///
/// Seeding is a call-site duty, not the read group's, so that group never
/// writes and a read-only provider runs it unchanged.
async fn seed_versions(store: &dyn DocumentStore) {
    let document = document();
    let attempt = store.begin_attempt().await.expect("attempt");
    for (base, bytes) in [(None, V1), (Some(1), V2), (Some(2), V3)] {
        let candidate = stage(store, &attempt, &document, base, bytes).await;
        store.publish(&attempt, &candidate).await.expect("publish");
    }
    store
        .write_lineage(&seeded_record())
        .await
        .expect("seed lineage");
    store.discard(&attempt).await.expect("discard");
}

/// ATX heading lines of `bytes` as `(byte offset, heading text)` pairs.
///
/// Fenced code is skipped and only levels 1–6 count, so the suite and the
/// external witness agree with the providers' documented diff rule: a fenced
/// `# decoy` is not a section and neither is `####### level-seven`.
fn headings(bytes: &[u8]) -> Vec<(usize, String, usize)> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut found = Vec::new();
    let mut fence: Option<(char, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let indent = line.len() - trimmed.len();
        if let Some((open, open_len)) = fence {
            let run = trimmed.chars().take_while(|c| *c == open).count();
            if run >= open_len && trimmed[run..].trim().is_empty() {
                fence = None;
            }
            offset += line.len();
            continue;
        }
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = trimmed.chars().take_while(|c| Some(*c) == marker).count();
        if let Some(open) = marker.filter(|_| run >= 3) {
            fence = Some((open, run));
            offset += line.len();
            continue;
        }
        let level = trimmed.len() - trimmed.trim_start_matches('#').len();
        let separated = matches!(
            trimmed.as_bytes().get(level),
            None | Some(b' ' | b'\t' | b'\n')
        );
        if (1..=6).contains(&level) && separated {
            // The text starts after the marker run and ALL the separating whitespace,
            // not after an assumed single space, so a multi-space heading still yields a
            // real text slice rather than one shifted into the gap.
            let after_marker = &trimmed[level..];
            let gap = after_marker.len() - after_marker.trim_start().len();
            let text_start = offset + indent + level + gap;
            found.push((offset + indent, after_marker.trim().to_owned(), text_start));
        }
        offset += line.len();
    }
    found
}

/// Assert one batch published exactly the expected candidates, in input order,
/// and that every named head and blob is readable afterwards.
///
/// A provider that keeps the decision, stores lineage and returns `Ok` with no
/// outcomes, or that publishes a subset, fails here: `is_committed()` alone
/// cannot tell those apart.
async fn assert_published(
    store: &dyn DocumentStore,
    outcome: &BatchOutcome,
    expected: &[(&StagedCandidate, &[u8])],
) {
    let wanted: Vec<PublishOutcome> = expected
        .iter()
        .map(|(candidate, _)| PublishOutcome::Published {
            document: candidate.document.clone(),
            version: candidate.version,
            commit: candidate.commit.clone(),
        })
        .collect();
    assert_eq!(
        outcome.outcomes, wanted,
        "one exact outcome per candidate, in input order"
    );
    assert!(outcome.is_committed(), "every candidate is published");
    for (candidate, bytes) in expected {
        assert_eq!(
            store.head(&candidate.document).await.expect("head"),
            Some(DocumentHead {
                document: candidate.document.clone(),
                version: candidate.version,
                deleted: bytes.is_empty(),
            }),
            "head of {}",
            label(&candidate.document)
        );
        assert_eq!(
            store
                .blob(&version(&candidate.document, candidate.version))
                .await
                .expect("blob"),
            bytes.to_vec(),
            "blob of {}@{}",
            label(&candidate.document),
            candidate.version
        );
    }

    // I-000192 residuals (1) and (2): the *persisted* history for each published version must
    // name the staged commit, carry the deleted flag the candidate implies, and be the whole chain
    // oldest first. One read per document serves every assertion about it (QC1-07): a provider that
    // walked the same history twice would learn nothing more, and the outcome's `commit` alone
    // cannot prove what the store keeps.
    let mut history: Vec<(&DocumentRef, Vec<ChangeEntry>)> = Vec::new();
    for (candidate, _) in expected {
        if !history
            .iter()
            .any(|(document, _)| *document == &candidate.document)
        {
            let changes = store
                .changes(&candidate.document)
                .await
                .unwrap_or_else(|error| {
                    panic!("changes of {}: {error}", label(&candidate.document))
                });
            history.push((&candidate.document, changes));
        }
    }
    for (candidate, bytes) in expected {
        let changes = history
            .iter()
            .find(|(document, _)| *document == &candidate.document)
            .map(|(_, changes)| changes)
            .expect("the document was read above");
        let entry = changes
            .iter()
            .find(|entry| entry.version == candidate.version)
            .unwrap_or_else(|| {
                panic!(
                    "{}@{} is missing from changes(): {changes:?}",
                    label(&candidate.document),
                    candidate.version
                )
            });
        assert_eq!(
            entry.commit,
            candidate.commit,
            "the persisted ChangeEntry for {}@{} names the staged commit",
            label(&candidate.document),
            candidate.version
        );
        assert_eq!(
            entry.deleted,
            bytes.is_empty(),
            "the persisted ChangeEntry for {}@{} carries the deleted flag the candidate implies",
            label(&candidate.document),
            candidate.version
        );
        assert_eq!(
            changes
                .iter()
                .map(|entry| entry.version)
                .collect::<Vec<_>>(),
            (1..=candidate.version).collect::<Vec<_>>(),
            "changes({}) is the whole chain, oldest first",
            label(&candidate.document)
        );
    }
}

/// A batch that names no target is not a commit: `publish_batch` answers one
/// outcome per candidate, so success cannot be published-nothing.
#[test]
fn an_empty_outcome_list_is_not_a_commit() {
    let outcome = BatchOutcome {
        batch: BatchCredential("batch-empty".to_owned()),
        outcomes: Vec::new(),
    };
    assert!(!outcome.is_committed());
}

fn digest(text: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The suite's deterministic `Compiler`: ATX heading lines split the sections,
/// spans are half-open byte ranges, `span_digest` hashes the span bytes,
/// `fingerprint` hashes the body after the heading line, and nothing is ever a
/// violation.
#[derive(Default)]
struct LineCompiler;

impl Compiler for LineCompiler {
    fn version(&self) -> &str {
        "lines-1"
    }

    fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
        let text = String::from_utf8_lossy(bytes).into_owned();
        let found = headings(bytes);
        let sections = found
            .iter()
            .enumerate()
            .map(|(index, (start, heading, text_start))| {
                let end = found.get(index + 1).map_or(text.len(), |(next, ..)| *next);
                let line = &text[*start..end];
                let level = line.len() - line.trim_start_matches('#').len();
                let body = line.find('\n').map_or(end, |newline| start + newline + 1);
                Section {
                    id: heading.clone(),
                    id_span: *text_start..*text_start + heading.len(),
                    heading: heading.clone(),
                    level: u8::try_from(level).unwrap_or(6),
                    kind: "section".to_owned(),
                    span: *start..end,
                    span_digest: blake3::hash(&bytes[*start..end]).to_hex()[..32].to_owned(),
                    fingerprint: digest(&text[body..end]),
                }
            })
            .collect();
        Ok(Compilation {
            metadata: None,
            sections,
            outline: found.into_iter().map(|(.., heading, _)| heading).collect(),
            digest: digest(&text),
            violations: Vec::new(),
        })
    }
}

// ---------------------------------------------------------------------------
// non-atomic wrapper: AC14's refusal branch
// ---------------------------------------------------------------------------

/// A provider that forwards every call but advertises no atomic publication.
///
/// AC14 needs a provider whose writes answer `Ok` and whose strict batch is
/// refused; `ReadOnlyDocumentStore` refuses every write, so it cannot reach it.
struct NonAtomicStore {
    inner: Arc<dyn DocumentStore>,
}

#[async_trait]
impl DocumentStore for NonAtomicStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            atomic_multi_publish: false,
        }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        self.inner.begin_attempt().await
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        self.inner.head(document).await
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        self.inner.blob(version).await
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        self.inner.stage(request).await
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        self.inner.publish(attempt, candidate).await
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        if require_atomic {
            return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
        }
        self.inner
            .publish_batch(operation_id, attempt, candidates, lineage, require_atomic)
            .await
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        self.inner.discard(attempt).await
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        self.inner.lineage(operation_id).await
    }

    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        self.inner.write_lineage(record).await
    }

    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        self.inner.changes(document).await
    }

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        self.inner.log(from, to).await
    }

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        self.inner.diff(from, to).await
    }
}

// ---------------------------------------------------------------------------
// call sites
// ---------------------------------------------------------------------------

/// AC4: the writable reference provider passes all three groups.
/// QC1-06: both providers' heading scanners must answer identically on the parity matrix.
///
/// The disposition chose independent implementations, which is only defensible with equal
/// coverage: fence closure, unclosed fences, separators and levels are each a pair of documents
/// whose `diff` names the sections the scanner saw.
#[tokio::test]
async fn providers_agree_on_the_heading_scanner() {
    let (dir, git) = git::empty_store().await;
    let memory = MemoryDocumentStore::new();
    writable::heading_scanner_parity_group(git.as_ref(), &memory).await;
    drop(dir);
}

#[tokio::test]
async fn memory_provider_passes_the_three_groups() {
    let store: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::new());
    seed_versions(store.as_ref()).await;
    let reader = MemoryReadBinding::new(Arc::clone(&store), Arc::new(LineCompiler));

    read::read_group(store.as_ref(), &reader).await;
    write_refusal::write_refusal_group(store.as_ref()).await;
    writable::writable_publication_group(store.as_ref()).await;
}

/// AC4, AC9: the read-only provider passes the read and write-refusal groups and
/// is never handed a publication case.
///
/// AC9 is asserted here, not inferred from the group: a provider that only
/// refuses because the group's probe happened to land in the refusal branch is
/// not a read-only provider.
#[tokio::test]
async fn read_only_provider_passes_read_and_write_refusal() {
    let inner: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::new());
    seed_versions(inner.as_ref()).await;
    // The plan's composition: the binding reads through the same store the
    // group is handed, so the read face is answered without a compiler-hosting
    // projection inside the read-only provider.
    let store: Arc<dyn DocumentStore> = Arc::new(ReadOnlyDocumentStore::new(inner));
    let reader = MemoryReadBinding::new(Arc::clone(&store), Arc::new(LineCompiler));

    read::read_group(store.as_ref(), &reader).await;
    write_refusal::assert_write_face_refused(store.as_ref()).await;
    write_refusal::write_refusal_group(store.as_ref()).await;
}

/// AC2: a provider written outside the defining crate, bound as `&dyn` through
/// all three traits, passes the same three groups.
#[tokio::test]
async fn external_provider_passes_the_three_groups() {
    let store = external::ExternalStore::default();
    seed_versions(&store).await;

    let documents: &dyn DocumentStore = &store;
    let reader: &dyn ReadBinding = &store;
    let compiler: &dyn Compiler = &store;
    assert_eq!(compiler.version(), "lines-1");

    read::read_group(documents, reader).await;
    write_refusal::write_refusal_group(documents).await;
    writable::writable_publication_group(documents).await;
}

/// AC14: a provider that cannot publish atomically refuses a strict batch
/// before any write.
#[tokio::test]
async fn a_provider_without_atomic_publication_is_refused_before_any_write() {
    let inner: Arc<dyn DocumentStore> = Arc::new(MemoryDocumentStore::new());
    let store = NonAtomicStore { inner };
    writable::writable_publication_group(&store).await;
}

/// The suite's fixture compiler itself: half-open spans over ATX headings, the
/// heading's level, and a span digest that covers the whole span while the
/// fingerprint covers only the body after the heading line.
#[test]
fn line_compiler_splits_atx_headings_into_half_open_spans() {
    let compilation = LineCompiler.compile(V2).expect("compile");
    assert!(compilation.violations.is_empty());
    assert_eq!(
        compilation
            .sections
            .iter()
            .map(|section| (section.id.as_str(), section.level, section.span.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("Alpha", 1, 0..V2_BETA_OFFSET),
            ("Beta", 2, V2_BETA_OFFSET..V2.len())
        ]
    );
    let (alpha, beta) = (&compilation.sections[0], &compilation.sections[1]);
    // `id_span` names the id token itself: the exact bytes equal to `id`, with no
    // `#` and no separating space. A span starting at the section start would slice
    // `# Alp`, which is why asserting the enclosing span alone proves nothing here.
    assert_eq!(&V2[alpha.id_span.clone()], b"Alpha");
    assert_eq!(&V2[beta.id_span.clone()], b"Beta");
    // A heading whose marker is followed by more than one space still slices its text,
    // not the gap: the offset comes from the real text start.
    let wide = LineCompiler
        .compile(b"#   Wide\n\nbody\n")
        .expect("compile");
    assert_eq!(
        &b"#   Wide\n\nbody\n"[wide.sections[0].id_span.clone()],
        b"Wide"
    );
    // Preceded by exactly `# ` (the marker and its one separating space).
    assert_eq!(&V2[alpha.id_span.start - 2..alpha.id_span.start], b"# ");
    // The span digest covers the span's exact bytes, trailing blank line and all.
    assert_eq!(
        alpha.span_digest,
        blake3::hash(&V2[..V2_BETA_OFFSET]).to_hex()[..32]
    );
    assert_eq!(beta.span_digest, blake3::hash(V2_BETA).to_hex()[..32]);
    // The fingerprint covers the body after the heading line. Both bodies below
    // hold no blank-line run for the product normaliser to drop, so the raw
    // fixture value is the value a normalising compiler derives too.
    assert_eq!(beta.fingerprint, digest("\ntwo\n"));
    assert_ne!(beta.span_digest, beta.fingerprint);
    assert_eq!(
        compilation.outline,
        vec!["Alpha".to_owned(), "Beta".to_owned()]
    );

    let single = LineCompiler.compile(V1).expect("compile");
    assert_eq!(single.sections.len(), 1);
    assert_eq!(single.sections[0].span, 0..V1.len());
    assert_eq!(single.sections[0].fingerprint, digest("\none\n"));

    // A heading-only edit moves the span bytes but leaves the body, and so the
    // fingerprint, equal.
    let retitled = LineCompiler
        .compile(b"# Alpha\n\none\n\n## Better\n\ntwo\n")
        .expect("compile");
    assert_ne!(retitled.sections[1].span_digest, beta.span_digest);
    assert_eq!(retitled.sections[1].fingerprint, beta.fingerprint);
}
