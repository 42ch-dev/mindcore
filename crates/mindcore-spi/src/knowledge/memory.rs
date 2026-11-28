//! In-memory reference providers for the Knowledge seams.
//!
//! [`MemoryDocumentStore`] is the writable reference provider: the attempt
//! registry, per-document staging, version chains, batch decision refs and
//! lineage records live in one `BTreeMap` set behind a mutex, and every
//! refusal resolves in the fixed order of the plan's precedence tables.
//!
//! [`MemoryReadBinding`] is the composed read surface: it compiles on demand
//! with the injected [`Compiler`] and holds no projection state. S1 has no
//! projection, anchor store or drift engine (S5 owns those), and the seam has
//! no candidate enumeration, so `search`, `anchored` and `findings` answer
//! empty rather than invent a candidate set.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;

use super::{
    AnchoredEntry, AttemptCredential, BatchCredential, BatchOutcome, ChangeEntry, CommitRef,
    Compiler, CurrentView, DocumentDiff, DocumentHead, DocumentRef, DocumentStore, DocumentVersion,
    Finding, HydratedSpan, KnowledgeError, LineageRecord, PublishOutcome, ReadBinding, ReadScope,
    SearchHit, SectionHandle, StageRequest, StagedCandidate, StagingCredential, StoreCapabilities,
    UnpublishedReason,
};

/// The named capability a strict batch is refused with when the provider
/// cannot publish several versions atomically.
const CAPABILITY_ATOMIC: &str = "knowledge.publish.atomic";

/// The writable reference provider: everything in memory, nothing durable.
#[derive(Default)]
pub struct MemoryDocumentStore {
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    next_id: u64,
    /// Every issued attempt, `Live` until released and `Revoked` forever after.
    attempts: BTreeMap<String, AttemptState>,
    /// Every staged candidate, keyed by its staging credential.
    staging: BTreeMap<String, StagedCommit>,
    /// Every document's version chain, oldest first; version `n` is index `n - 1`.
    chains: BTreeMap<String, Vec<VersionRecord>>,
    lineage: BTreeMap<String, LineageRecord>,
    /// Decided batch refs, keyed by operation id.
    batches: BTreeMap<String, BatchCredential>,
    /// Fault injection: the next lineage write fails, so the batch's
    /// lineage-before-decision precondition can be exercised.
    fail_next_lineage_write: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AttemptState {
    Live,
    Revoked,
}

/// One staged candidate: the attempt that staged it, its parent, its bytes.
struct StagedCommit {
    attempt: String,
    document: DocumentRef,
    commit: CommitRef,
    bytes: Vec<u8>,
    deleted: bool,
}

/// One committed version of one document.
struct VersionRecord {
    commit: CommitRef,
    bytes: Vec<u8>,
    deleted: bool,
}

impl State {
    fn mint(&mut self, prefix: &str) -> String {
        self.next_id += 1;
        let id = self.next_id;
        format!("{prefix}-{id}")
    }

    /// The head version and its tombstone flag; `None` when no head exists.
    fn head_of(&self, document: &DocumentRef) -> Option<(u64, bool)> {
        self.chains.get(&document_key(document)).map(|chain| {
            let head = chain.len() as u64;
            (head, chain.last().is_some_and(|record| record.deleted))
        })
    }

    /// The staged candidate this credential names, when it is this attempt's.
    fn staged(&self, attempt: &AttemptCredential, candidate: &StagedCandidate) -> Option<&StagedCommit> {
        self.staging
            .get(&candidate.staging.0)
            .filter(|staged| staged.attempt == attempt.0 && staged.document == candidate.document)
    }

    /// Checks 1 and 2 of every write path: revoked before absent.
    fn live_attempt(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        match self.attempts.get(&attempt.0) {
            Some(AttemptState::Revoked) => Err(KnowledgeError::AttemptRevoked),
            Some(AttemptState::Live) => Ok(()),
            None => Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
    }

    /// Checks 1 and 2 of `write_lineage`: identical replay, then conflict.
    fn write_lineage(&mut self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        if std::mem::take(&mut self.fail_next_lineage_write) {
            return Err(KnowledgeError::ProviderFailed("lineage write refused".to_owned()));
        }
        match self.lineage.get(&record.operation_id) {
            Some(existing) if existing == record => Ok(()),
            Some(_) => Err(KnowledgeError::AlreadyExists(record.operation_id.clone())),
            None => {
                self.lineage.insert(record.operation_id.clone(), record.clone());
                Ok(())
            }
        }
    }

    fn append(&mut self, document: &DocumentRef, record: VersionRecord) {
        self.chains.entry(document_key(document)).or_default().push(record);
    }
}

impl MemoryDocumentStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Fault injection for the lineage-before-decision precondition: the next
    /// `write_lineage` answers `ProviderFailed`.
    ///
    /// shortcut: the contract suite is an integration test and cannot reach a
    /// `#[cfg(test)]` hook; delete this once a provider has a real failure mode.
    #[doc(hidden)]
    pub fn fail_next_lineage_write(&self) {
        self.lock().fail_next_lineage_write = true;
    }
}

fn document_key(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

fn not_found_version(version: &DocumentVersion) -> KnowledgeError {
    KnowledgeError::NotFound(format!("{}@{}", document_key(&version.document), version.version))
}

fn version_record<'a>(
    chain: &'a [VersionRecord],
    version: &DocumentVersion,
) -> Result<&'a VersionRecord, KnowledgeError> {
    version
        .version
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| chain.get(index))
        .ok_or_else(|| not_found_version(version))
}

/// The canonical path rule of the stage table: non-empty, not absolute, no
/// parent segment.
fn is_canonical_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && !path.split('/').any(|segment| segment == "..")
}

/// Section ids derived from ATX heading lines, in document order.
///
/// The store holds no compiler, so a reference diff compares heading text: the
/// coarse section identity S1 has without duplicating the grammar.
fn heading_ids(bytes: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(bytes)
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim_start();
            let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
            (hashes > 0 && trimmed[hashes..].starts_with(' ')).then(|| trimmed[hashes..].trim().to_owned())
        })
        .collect()
}

#[async_trait]
impl DocumentStore for MemoryDocumentStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities { atomic_multi_publish: true }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        let mut state = self.lock();
        let id = state.mint("attempt");
        state.attempts.insert(id.clone(), AttemptState::Live);
        Ok(AttemptCredential(id))
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        Ok(self.lock().head_of(document).map(|(version, deleted)| DocumentHead {
            document: document.clone(),
            version,
            deleted,
        }))
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        let state = self.lock();
        let chain = state
            .chains
            .get(&document_key(&version.document))
            .ok_or_else(|| not_found_version(version))?;
        version_record(chain, version).map(|record| record.bytes.clone())
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        let mut state = self.lock();
        state.live_attempt(request.attempt)?;
        let head = state.head_of(request.document);
        match request.expected_base {
            Some(expected) => {
                let current = head.map_or(0, |(version, _)| version);
                if current != expected {
                    return Err(KnowledgeError::StaleBase {
                        document: document_key(request.document),
                        expected,
                        current,
                    });
                }
            }
            None => {
                if head.is_some() {
                    return Err(KnowledgeError::AlreadyExists(request.document.entry_id.clone()));
                }
            }
        }
        let path = request.path;
        if !is_canonical_path(path) {
            return Err(KnowledgeError::InvalidDocument(format!("non-canonical path: {path}")));
        }
        let attempt = request.attempt.0.clone();
        let version = head.map_or(1, |(version, _)| version + 1);
        let commit = CommitRef(state.mint("commit"));
        let staging = StagingCredential(state.mint("staging"));
        state.staging.insert(
            staging.0.clone(),
            StagedCommit {
                attempt,
                document: request.document.clone(),
                commit: commit.clone(),
                bytes: request.bytes.to_vec(),
                // The seam has no delete method: zero candidate bytes are the
                // tombstone version (empty blob, deleted state trailer).
                deleted: request.bytes.is_empty(),
            },
        );
        Ok(StagedCandidate {
            document: request.document.clone(),
            commit,
            version,
            staging,
        })
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        let mut state = self.lock();
        state.live_attempt(attempt)?;
        let Some(staged) = state.staged(attempt, candidate) else {
            return Err(KnowledgeError::StagingExpired);
        };
        let current = state.head_of(&candidate.document).map_or(0, |(version, _)| version);
        let expected = candidate.version.saturating_sub(1);
        if current != expected {
            return Err(KnowledgeError::StaleBase {
                document: document_key(&candidate.document),
                expected,
                current,
            });
        }
        let record = VersionRecord {
            commit: staged.commit.clone(),
            bytes: staged.bytes.clone(),
            deleted: staged.deleted,
        };
        state.staging.remove(&candidate.staging.0);
        state.append(&candidate.document, record);
        Ok(DocumentVersion {
            document: candidate.document.clone(),
            version: candidate.version,
        })
    }

    async fn publish_batch(
        &self,
        operation_id: &str,
        attempt: &AttemptCredential,
        candidates: &[StagedCandidate],
        lineage: Option<&LineageRecord>,
        require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        let mut state = self.lock();
        state.live_attempt(attempt)?;
        if require_atomic && !self.capabilities().atomic_multi_publish {
            return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
        }
        if candidates.is_empty() {
            return Err(KnowledgeError::InvalidDocument("empty batch".to_owned()));
        }
        // Check 5, and the staged bytes the settlement will publish.
        let mut staged = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let entry = state.staged(attempt, candidate).ok_or(KnowledgeError::StagingExpired)?;
            staged.push((
                candidate,
                entry.commit.clone(),
                entry.bytes.clone(),
                entry.deleted,
            ));
        }
        // Check 6: the first candidate whose parent moved, in input order.
        for (candidate, ..) in &staged {
            let current = state.head_of(&candidate.document).map_or(0, |(version, _)| version);
            let expected = candidate.version.saturating_sub(1);
            if current != expected {
                return Err(KnowledgeError::StaleBase {
                    document: document_key(&candidate.document),
                    expected,
                    current,
                });
            }
        }
        if let Some(record) = lineage {
            if record.operation_id != operation_id {
                return Err(KnowledgeError::InvalidDocument("lineage operation id".to_owned()));
            }
            // Check 8: the decision ref may only exist once the lineage record does.
            state.write_lineage(record)?;
        }
        if state.batches.contains_key(operation_id) {
            return Err(KnowledgeError::AlreadyExists(operation_id.to_owned()));
        }
        // The decision point: from here the batch ref cannot be withdrawn.
        let batch = BatchCredential(state.mint("batch"));
        state.batches.insert(operation_id.to_owned(), batch.clone());
        let outcomes = staged
            .into_iter()
            .map(|(candidate, commit, bytes, deleted)| {
                // Each head is published by its own compare-and-swap. Nothing
                // can interleave here (one mutex), but a batch that names the
                // same document twice loses the second swap to the first.
                let current = state.head_of(&candidate.document).map_or(0, |(version, _)| version);
                if current != candidate.version.saturating_sub(1) {
                    return PublishOutcome::Unpublished {
                        document: candidate.document.clone(),
                        reason: UnpublishedReason::HeadMoved,
                    };
                }
                state.append(&candidate.document, VersionRecord { commit: commit.clone(), bytes, deleted });
                PublishOutcome::Published {
                    document: candidate.document.clone(),
                    version: candidate.version,
                    commit,
                }
            })
            .collect();
        Ok(BatchOutcome { batch, outcomes })
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        let mut state = self.lock();
        match state.attempts.get(&attempt.0) {
            Some(AttemptState::Revoked) => return Ok(()),
            Some(AttemptState::Live) => {}
            None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
        // The revocation marker is written first and kept forever.
        state.attempts.insert(attempt.0.clone(), AttemptState::Revoked);
        state.staging.retain(|_, staged| staged.attempt != attempt.0);
        Ok(())
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        Ok(self.lock().lineage.get(operation_id).cloned())
    }

    async fn write_lineage(&self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        self.lock().write_lineage(record)
    }

    async fn changes(&self, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        let state = self.lock();
        let chain = state
            .chains
            .get(&document_key(document))
            .ok_or_else(|| KnowledgeError::NotFound(document_key(document)))?;
        Ok(chain
            .iter()
            .enumerate()
            .map(|(index, record)| ChangeEntry {
                version: index as u64 + 1,
                commit: record.commit.clone(),
                deleted: record.deleted,
            })
            .collect())
    }

    async fn log(&self, from: &DocumentVersion, to: &DocumentVersion) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        if from.document != to.document {
            return Err(KnowledgeError::InvalidDocument("log range spans two documents".to_owned()));
        }
        let state = self.lock();
        let chain = state
            .chains
            .get(&document_key(&to.document))
            .ok_or_else(|| not_found_version(to))?;
        let head = chain.len() as u64;
        if from.version < 1 || from.version > head || to.version < 1 || to.version > head {
            return Err(KnowledgeError::NotFound(format!(
                "{} log {}..{}",
                document_key(&to.document),
                from.version,
                to.version
            )));
        }
        Ok(chain
            .iter()
            .enumerate()
            .map(|(index, record)| (index as u64 + 1, record))
            .filter(|(version, _)| *version >= from.version && *version <= to.version)
            .map(|(version, record)| ChangeEntry {
                version,
                commit: record.commit.clone(),
                deleted: record.deleted,
            })
            .collect())
    }

    async fn diff(&self, from: &DocumentVersion, to: &DocumentVersion) -> Result<DocumentDiff, KnowledgeError> {
        if from.document != to.document {
            return Err(KnowledgeError::InvalidDocument("diff spans two documents".to_owned()));
        }
        let state = self.lock();
        let chain = state
            .chains
            .get(&document_key(&to.document))
            .ok_or_else(|| not_found_version(to))?;
        let from_record = version_record(chain, from)?;
        let to_record = version_record(chain, to)?;
        let from_sections = heading_ids(&from_record.bytes);
        let to_sections = heading_ids(&to_record.bytes);
        Ok(DocumentDiff {
            from: from.clone(),
            to: to.clone(),
            deleted: to_record.deleted,
            added_sections: to_sections
                .iter()
                .filter(|id| !from_sections.contains(id))
                .cloned()
                .collect(),
            removed_sections: from_sections
                .iter()
                .filter(|id| !to_sections.contains(id))
                .cloned()
                .collect(),
        })
    }
}

/// The composed read surface. It compiles on demand and holds no projection.
pub struct MemoryReadBinding {
    store: Arc<dyn DocumentStore>,
    compiler: Arc<dyn Compiler>,
}

impl MemoryReadBinding {
    /// `store` is the same handle both reference providers share; the binding
    /// compiles on demand and holds no projection state.
    pub fn new(store: Arc<dyn DocumentStore>, compiler: Arc<dyn Compiler>) -> Self {
        Self { store, compiler }
    }
}

#[async_trait]
impl ReadBinding for MemoryReadBinding {
    async fn ensure_view(&self, _scope: &ReadScope, document: &DocumentRef) -> Result<CurrentView, KnowledgeError> {
        let head = self.store.head(document).await?.filter(|head| !head.deleted);
        let head = head.ok_or_else(|| KnowledgeError::NotFound(document_key(document)))?;
        Ok(CurrentView {
            document: document.clone(),
            head: head.version,
            compiler_version: self.compiler.version().to_owned(),
        })
    }

    async fn revalidate(&self, view: &CurrentView) -> Result<(), KnowledgeError> {
        let head = self.store.head(&view.document).await?;
        match head {
            Some(head)
                if !head.deleted
                    && head.version == view.head
                    && self.compiler.version() == view.compiler_version =>
            {
                Ok(())
            }
            _ => Err(KnowledgeError::ViewStale),
        }
    }

    async fn search(&self, _scope: &ReadScope, _query: &str, _limit: usize) -> Result<Vec<SearchHit>, KnowledgeError> {
        // shortcut: S1's seam has no document enumeration, so the visible
        // candidate set is empty until the stored projection lands (S5).
        Ok(Vec::new())
    }

    async fn hydrate(&self, _scope: &ReadScope, handle: &SectionHandle) -> Result<HydratedSpan, KnowledgeError> {
        let bytes = self
            .store
            .blob(&DocumentVersion {
                document: handle.document.clone(),
                version: handle.version,
            })
            .await?;
        let compilation = self.compiler.compile(&bytes)?;
        let section = compilation
            .sections
            .iter()
            .find(|section| section.id == handle.section)
            .ok_or_else(|| KnowledgeError::NotFound(handle.section.clone()))?;
        let span = bytes.get(section.span.clone()).ok_or_else(|| {
            KnowledgeError::ProviderFailed("compiled section span is outside the version bytes".to_owned())
        })?;
        Ok(HydratedSpan {
            handle: handle.clone(),
            bytes: span.to_vec(),
        })
    }

    async fn anchored(&self, _scope: &ReadScope, _handle: &SectionHandle) -> Result<Vec<AnchoredEntry>, KnowledgeError> {
        // shortcut: no anchor store exists in S1 (S5 owns the anchor inputs).
        Ok(Vec::new())
    }

    async fn findings(&self, _scope: &ReadScope, _document: &DocumentRef) -> Result<Vec<Finding>, KnowledgeError> {
        // shortcut: no drift engine exists in S1 (S5 owns drift evidence).
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};

    use super::*;
    use crate::knowledge::{Compilation, LineageBinding, Section};

    /// Test fixture, not a product compiler: ATX headings split the sections
    /// and the whole-document digest is a stable hash of the bytes.
    struct HeadingsCompiler;

    impl Compiler for HeadingsCompiler {
        fn version(&self) -> &str {
            "headings-1"
        }

        fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
            let text = String::from_utf8_lossy(bytes).into_owned();
            let mut headings: Vec<(usize, String)> = Vec::new();
            let mut offset = 0usize;
            for line in text.split_inclusive('\n') {
                let trimmed = line.trim_start();
                let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
                if hashes > 0 && trimmed[hashes..].starts_with(' ') {
                    headings.push((offset + (line.len() - trimmed.len()), trimmed[hashes..].trim().to_owned()));
                }
                offset += line.len();
            }
            let sections = headings
                .iter()
                .enumerate()
                .map(|(index, (start, heading))| {
                    let end = headings.get(index + 1).map_or(text.len(), |(next, _)| *next);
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
                outline: headings.iter().map(|(_, heading)| heading.clone()).collect(),
                digest: digest(&text),
                violations: Vec::new(),
            })
        }
    }

    fn digest(text: &str) -> String {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        text.hash(&mut hasher);
        format!("{:016x}", hasher.finish())
    }

    fn document(entry_id: &str) -> DocumentRef {
        DocumentRef {
            collection: "mind:test".to_owned(),
            entry_id: entry_id.to_owned(),
        }
    }

    fn scope() -> ReadScope {
        ReadScope {
            mind: "spc_test".to_owned(),
            collection: "mind:test".to_owned(),
        }
    }

    fn record(operation_id: &str, to_section: &str) -> LineageRecord {
        LineageRecord {
            operation_id: operation_id.to_owned(),
            bindings: vec![LineageBinding {
                document: document("alpha"),
                from_section: "Alpha".to_owned(),
                to_section: to_section.to_owned(),
            }],
        }
    }

    async fn stage(
        store: &MemoryDocumentStore,
        attempt: &AttemptCredential,
        document: &DocumentRef,
        base: Option<u64>,
        body: &str,
    ) -> StagedCandidate {
        let path = format!("docs/{}.md", document.entry_id);
        store
            .stage(StageRequest {
                document,
                path: &path,
                bytes: body.as_bytes(),
                expected_base: base,
                attempt,
            })
            .await
            .expect("stage")
    }

    // AC6 recipe 1 and 2 collapse into one observable state: `discard` removes
    // this attempt's staging, so "revoked with the staging credential still
    // present" is not reachable through the seam. Both answer AttemptRevoked.
    #[tokio::test]
    async fn publish_on_a_revoked_attempt_answers_attempt_revoked() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        store.discard(&attempt).await.expect("discard");
        assert_eq!(store.publish(&attempt, &candidate).await, Err(KnowledgeError::AttemptRevoked));
        assert_eq!(store.head(&doc).await.expect("head"), None);
    }

    // The precedence table's reason for its order: a revoked attempt answers
    // AttemptRevoked even while this candidate's staging credential is intact.
    #[tokio::test]
    async fn a_revoked_marker_wins_while_the_staging_credential_is_still_present() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        // No seam method revokes without also removing the staging set, so the
        // priority invariant is proven on the registry itself.
        store
            .lock()
            .attempts
            .insert(attempt.0.clone(), AttemptState::Revoked);
        assert!(store.lock().staging.contains_key(&candidate.staging.0));
        assert_eq!(store.publish(&attempt, &candidate).await, Err(KnowledgeError::AttemptRevoked));
    }

    #[tokio::test]
    async fn publish_refuses_a_candidate_staged_by_another_attempt() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let first = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &first, &doc, None, "# Alpha\n").await;
        store.discard(&first).await.expect("discard");
        let second = store.begin_attempt().await.expect("attempt");
        assert_eq!(store.publish(&second, &candidate).await, Err(KnowledgeError::StagingExpired));
        assert_eq!(store.head(&doc).await.expect("head"), None);
    }

    // AC6 recipe 3: the consumed credential is checked before the stale base.
    #[tokio::test]
    async fn publish_twice_answers_staging_expired_not_stale_base() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Ok(DocumentVersion {
                document: doc.clone(),
                version: 1
            })
        );
        assert_eq!(store.publish(&attempt, &candidate).await, Err(KnowledgeError::StagingExpired));
    }

    #[tokio::test]
    async fn discard_is_idempotent_and_keeps_the_revocation_marker() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        store.discard(&attempt).await.expect("first discard");
        store.discard(&attempt).await.expect("second discard");
        let refused = store
            .stage(StageRequest {
                document: &doc,
                path: "docs/alpha.md",
                bytes: b"# Alpha\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await;
        assert_eq!(refused, Err(KnowledgeError::AttemptRevoked));
        assert_eq!(
            store.discard(&AttemptCredential("attempt-never-issued".to_owned())).await,
            Err(KnowledgeError::NotFound("attempt".to_owned()))
        );
    }

    #[tokio::test]
    async fn write_lineage_is_idempotent_for_an_identical_record() {
        let store = MemoryDocumentStore::new();
        let record = record("op-1", "Alpha");
        store.write_lineage(&record).await.expect("first write");
        store.write_lineage(&record).await.expect("replay");
        assert_eq!(store.lineage("op-1").await, Ok(Some(record)));
        assert_eq!(store.lineage("op-unknown").await, Ok(None));
    }

    // AC5's shape: after the decision ref exists, a target whose parent moved
    // is reported unpublished and the set is not committed. A duplicated
    // candidate is the reachable construction: the first copy publishes, the
    // second finds the head moved. (S1 holds one mutex, so no concurrent write
    // can interleave between decision and settlement.)
    #[tokio::test]
    async fn a_publish_phase_failure_reports_the_remainder_unpublished() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        let outcome = store
            .publish_batch(
                "op-1",
                &attempt,
                &[candidate.clone(), candidate],
                None,
                true,
            )
            .await
            .expect("batch");
        assert!(!outcome.is_committed());
        assert!(matches!(
            outcome.outcomes.as_slice(),
            [
                PublishOutcome::Published { document: first, version: 1, .. },
                PublishOutcome::Unpublished { document: second, reason: UnpublishedReason::HeadMoved },
            ] if first == &doc && second == &doc
        ));
        assert_eq!(store.head(&doc).await.expect("head").map(|head| head.version), Some(1));
    }

    // AC7, to the extent S1 can observe it: the record outlives the staging
    // set. (No seam method removes a batch ref; cleanup is S3's.)
    #[tokio::test]
    async fn lineage_survives_the_staging_set_being_discarded() {
        let store = MemoryDocumentStore::new();
        let attempt = store.begin_attempt().await.expect("attempt");
        let record = record("op-1", "Alpha");
        store.write_lineage(&record).await.expect("write");
        store
            .stage(StageRequest {
                document: &document("alpha"),
                path: "docs/alpha.md",
                bytes: b"# Alpha\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        store.discard(&attempt).await.expect("discard");
        assert_eq!(store.lineage("op-1").await, Ok(Some(record)));
    }

    #[tokio::test]
    async fn write_lineage_conflict_answers_already_exists() {
        let store = MemoryDocumentStore::new();
        let first = record("op-1", "Alpha");
        store.write_lineage(&first).await.expect("first write");
        assert_eq!(
            store.write_lineage(&record("op-1", "Beta")).await,
            Err(KnowledgeError::AlreadyExists("op-1".to_owned()))
        );
        assert_eq!(store.lineage("op-1").await, Ok(Some(first)));
    }

    // AC13: the lineage write precedes the batch decision ref, and the same
    // operation id retries into a fresh decision ref.
    #[tokio::test]
    async fn a_failed_lineage_write_leaves_no_batch_ref_and_no_head_move() {
        let store = MemoryDocumentStore::new();
        let alpha = document("alpha");
        let beta = document("beta");
        let attempt = store.begin_attempt().await.expect("attempt");
        let a = stage(&store, &attempt, &alpha, None, "# Alpha\n").await;
        let b = stage(&store, &attempt, &beta, None, "# Beta\n").await;
        let record = record("op-1", "Alpha");

        store.fail_next_lineage_write();
        assert_eq!(
            store
                .publish_batch("op-1", &attempt, &[a.clone(), b.clone()], Some(&record), false)
                .await,
            Err(KnowledgeError::ProviderFailed("lineage write refused".to_owned()))
        );
        assert_eq!(store.lineage("op-1").await.expect("lineage"), None);
        assert_eq!(store.head(&alpha).await.expect("head"), None);
        assert_eq!(store.head(&beta).await.expect("head"), None);

        // The unchanged staging credentials let the retry reach the decision
        // point at all: a consumed credential would answer StagingExpired.
        let outcome = store
            .publish_batch("op-1", &attempt, &[a, b], Some(&record), false)
            .await
            .expect("retry");
        assert!(outcome.is_committed());
        assert_eq!(store.lineage("op-1").await.expect("lineage"), Some(record));
    }

    // AC12: a decided batch leaves its staging credentials in place, so a
    // later publish answers the stale base rather than the expired credential.
    #[tokio::test]
    async fn a_decided_batch_retains_its_staging_credentials() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        let outcome = store
            .publish_batch("op-1", &attempt, std::slice::from_ref(&candidate), None, true)
            .await
            .expect("batch");
        assert!(outcome.is_committed());
        // The credential is neither consumed nor expired by the decision; only
        // the document's own publish consumes it.
        assert!(store.lock().staging.contains_key(&candidate.staging.0));
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(KnowledgeError::StaleBase {
                document: "mind:test/alpha".to_owned(),
                expected: 0,
                current: 1
            })
        );
    }

    #[tokio::test]
    async fn a_create_on_an_existing_head_answers_already_exists() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        store.publish(&attempt, &candidate).await.expect("publish");
        let refused = store
            .stage(StageRequest {
                document: &doc,
                path: "docs/alpha.md",
                bytes: b"# Alpha\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await;
        assert_eq!(refused, Err(KnowledgeError::AlreadyExists("alpha".to_owned())));
    }

    #[tokio::test]
    async fn changes_log_and_diff_read_the_version_chain() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n\none\n").await;
        store.publish(&attempt, &first).await.expect("publish");
        let second = stage(&store, &attempt, &doc, Some(1), "# Alpha\n\n## Beta\n\ntwo\n").await;
        store.publish(&attempt, &second).await.expect("publish");

        let changes = store.changes(&doc).await.expect("changes");
        assert_eq!(changes.iter().map(|entry| entry.version).collect::<Vec<_>>(), vec![1, 2]);

        let from = DocumentVersion {
            document: doc.clone(),
            version: 1,
        };
        let to = DocumentVersion {
            document: doc.clone(),
            version: 2,
        };
        let log = store.log(&from, &to).await.expect("log");
        assert_eq!(log.len(), 2);
        let diff = store.diff(&from, &to).await.expect("diff");
        assert_eq!(diff.added_sections, vec!["Beta".to_owned()]);
        assert!(diff.removed_sections.is_empty());
        assert!(!diff.deleted);

        assert_eq!(
            store.changes(&document("absent")).await,
            Err(KnowledgeError::NotFound("mind:test/absent".to_owned()))
        );
    }

    #[tokio::test]
    async fn a_zero_byte_version_is_a_tombstone() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let created = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        store.publish(&attempt, &created).await.expect("publish");
        let tombstone = stage(&store, &attempt, &doc, Some(1), "").await;
        store.publish(&attempt, &tombstone).await.expect("tombstone");
        assert_eq!(
            store.head(&doc).await.expect("head"),
            Some(DocumentHead {
                document: doc.clone(),
                version: 2,
                deleted: true
            })
        );
        assert_eq!(
            store
                .blob(&DocumentVersion {
                    document: doc,
                    version: 2
                })
                .await,
            Ok(Vec::new())
        );
    }

    #[tokio::test]
    async fn a_current_view_goes_stale_after_the_head_moves() {
        let store = Arc::new(MemoryDocumentStore::new());
        let binding = MemoryReadBinding::new(store.clone(), Arc::new(HeadingsCompiler));
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n\none\n").await;
        store.publish(&attempt, &first).await.expect("publish");

        let view = binding.ensure_view(&scope(), &doc).await.expect("view");
        assert_eq!(view.head, 1);
        assert_eq!(view.compiler_version, "headings-1");
        assert_eq!(binding.revalidate(&view).await, Ok(()));

        let second = stage(&store, &attempt, &doc, Some(1), "# Alpha\n\ntwo\n").await;
        store.publish(&attempt, &second).await.expect("publish");
        assert_eq!(binding.revalidate(&view).await, Err(KnowledgeError::ViewStale));

        let fresh = binding.ensure_view(&scope(), &doc).await.expect("view");
        assert_eq!(binding.revalidate(&fresh).await, Ok(()));
    }

    // AC8: pinned hydration returns the named version's bytes after the
    // document moves and never answers ViewStale.
    #[tokio::test]
    async fn hydrate_returns_the_named_versions_bytes_after_the_document_moves() {
        let store = Arc::new(MemoryDocumentStore::new());
        let binding = MemoryReadBinding::new(store.clone(), Arc::new(HeadingsCompiler));
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n\nfirst body\n").await;
        store.publish(&attempt, &first).await.expect("publish");
        let handle = SectionHandle {
            document: doc.clone(),
            version: 1,
            section: "Alpha".to_owned(),
        };

        let second = stage(&store, &attempt, &doc, Some(1), "# Alpha\n\nsecond body\n").await;
        store.publish(&attempt, &second).await.expect("publish");

        let span = binding.hydrate(&scope(), &handle).await.expect("hydrate");
        assert_eq!(span.bytes, b"# Alpha\n\nfirst body\n");
        assert_eq!(span.handle, handle);
        assert_eq!(
            binding
                .hydrate(
                    &scope(),
                    &SectionHandle {
                        document: doc,
                        version: 1,
                        section: "Missing".to_owned()
                    }
                )
                .await,
            Err(KnowledgeError::NotFound("Missing".to_owned()))
        );
    }

    #[tokio::test]
    async fn a_tombstoned_head_has_no_current_view() {
        let store = Arc::new(MemoryDocumentStore::new());
        let binding = MemoryReadBinding::new(store.clone(), Arc::new(HeadingsCompiler));
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let created = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        store.publish(&attempt, &created).await.expect("publish");
        let tombstone = stage(&store, &attempt, &doc, Some(1), "").await;
        store.publish(&attempt, &tombstone).await.expect("tombstone");
        assert_eq!(
            binding.ensure_view(&scope(), &doc).await,
            Err(KnowledgeError::NotFound("mind:test/alpha".to_owned()))
        );
    }
}
