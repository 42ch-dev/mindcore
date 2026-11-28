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

mod external;
mod read;
mod writable;
mod write_refusal;

use std::hash::{Hash, Hasher};
use std::sync::Arc;

use async_trait::async_trait;

use mindcore_spi::knowledge::{MemoryDocumentStore, MemoryReadBinding, ReadOnlyDocumentStore};
use mindcore_spi::{
    AttemptCredential, BatchOutcome, ChangeEntry, Compilation, Compiler, DocumentDiff, DocumentHead,
    DocumentRef, DocumentStore, DocumentVersion, KnowledgeError, LineageBinding, LineageRecord,
    ReadBinding, ReadScope, Section, StageRequest, StagedCandidate, StoreCapabilities,
};

/// The capability name every write method of a non-publishing provider refuses with.
const CAPABILITY_PUBLISH: &str = "knowledge.publish";
/// The capability name a strict batch is refused with.
const CAPABILITY_ATOMIC: &str = "knowledge.publish.atomic";
const COLLECTION: &str = "mind:contract";
const MIND: &str = "spc_contract";

/// Version one of the read fixture: one section.
const V1: &[u8] = b"# Alpha\n\none\n";
/// Version two: the head moved and one section was added.
const V2: &[u8] = b"# Alpha\n\none\n\n## Beta\n\ntwo\n";
/// The byte offset of `## Beta` inside [`V2`].
const V2_BETA_OFFSET: usize = 14;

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

fn key(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

fn version(document: &DocumentRef, number: u64) -> DocumentVersion {
    DocumentVersion {
        document: document.clone(),
        version: number,
    }
}

fn record(operation_id: &str) -> LineageRecord {
    LineageRecord {
        operation_id: operation_id.to_owned(),
        bindings: vec![LineageBinding {
            document: document(),
            from_section: "Alpha".to_owned(),
            to_section: "Beta".to_owned(),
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
    let path = format!("docs/{}.md", document.entry_id);
    store
        .stage(StageRequest {
            document,
            path: &path,
            bytes,
            expected_base: base,
            attempt,
        })
        .await
        .expect("stage")
}

/// Seed the read fixture: two versions of [`document`].
///
/// Seeding is a call-site duty, not the read group's, so that group never
/// writes and a read-only provider runs it unchanged.
async fn seed_versions(store: &dyn DocumentStore) {
    let document = document();
    let attempt = store.begin_attempt().await.expect("attempt");
    for (base, bytes) in [(None, V1), (Some(1), V2)] {
        let candidate = stage(store, &attempt, &document, base, bytes).await;
        store.publish(&attempt, &candidate).await.expect("publish");
    }
    store.discard(&attempt).await.expect("discard");
}

/// ATX heading lines of `bytes` as `(byte offset, heading text)` pairs.
///
/// shortcut: the suite's fixtures carry no fenced code, so this helper tracks no
/// fences; the full rule lives with the providers that own it.
fn headings(bytes: &[u8]) -> Vec<(usize, String)> {
    let text = String::from_utf8_lossy(bytes).into_owned();
    let mut found = Vec::new();
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let level = trimmed.len() - trimmed.trim_start_matches('#').len();
        let separated = matches!(trimmed.as_bytes().get(level), None | Some(b' ' | b'\t' | b'\n'));
        if (1..=6).contains(&level) && separated {
            found.push((
                offset + (line.len() - trimmed.len()),
                trimmed[level..].trim().to_owned(),
            ));
        }
        offset += line.len();
    }
    found
}

fn digest(text: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    text.hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

/// The suite's deterministic `Compiler`: ATX heading lines split the sections,
/// spans are half-open byte ranges, and nothing is ever a violation.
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
            .map(|(index, (start, heading))| {
                let end = found.get(index + 1).map_or(text.len(), |(next, _)| *next);
                Section {
                    id: heading.clone(),
                    heading: heading.clone(),
                    span: *start..end,
                    digest: digest(&text[*start..end]),
                }
            })
            .collect();
        Ok(Compilation {
            sections,
            outline: found.into_iter().map(|(_, heading)| heading).collect(),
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

/// The suite's fixture compiler itself: half-open spans over ATX headings.
#[test]
fn line_compiler_splits_atx_headings_into_half_open_spans() {
    let compilation = LineCompiler.compile(V2).expect("compile");
    assert!(compilation.violations.is_empty());
    assert_eq!(
        compilation
            .sections
            .iter()
            .map(|section| (section.id.as_str(), section.span.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("Alpha", 0..V2_BETA_OFFSET),
            ("Beta", V2_BETA_OFFSET..V2.len())
        ]
    );
    assert_eq!(compilation.outline, vec!["Alpha".to_owned(), "Beta".to_owned()]);

    let single = LineCompiler.compile(V1).expect("compile");
    assert_eq!(single.sections.len(), 1);
    assert_eq!(single.sections[0].span, 0..V1.len());
}
