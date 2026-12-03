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

use std::collections::{BTreeMap, BTreeSet};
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
    /// Keyed by the structured address: `collection` and `entry_id` are free
    /// strings, so no joined spelling may stand in for the identity.
    chains: BTreeMap<DocumentRef, Vec<VersionRecord>>,
    lineage: BTreeMap<String, LineageRecord>,
    /// Decided batch refs, keyed by operation id and holding the attempt that
    /// decided them. S1 keeps every one: persisting the outcomes and retiring
    /// the ref is S3's settlement, so `discard` can never release an attempt
    /// that decided a batch.
    batches: BTreeMap<String, String>,
    /// Fault injection: the next lineage write fails, so the batch's
    /// lineage-before-decision precondition can be exercised. Test-only, like
    /// its setter and the failure arm it gates.
    #[cfg(test)]
    fail_next_lineage_write: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum AttemptState {
    Live,
    Revoked,
}

/// One staged candidate: the attempt that staged it, its version (whose parent
/// is `version - 1`), its commit and its bytes.
///
/// The provider, not the caller, owns every field here: `publish` and
/// `publish_batch` compare the supplied candidate against this record and CAS
/// on its parent, so a caller-edited candidate cannot move a fence.
struct StagedCommit {
    attempt: String,
    document: DocumentRef,
    commit: CommitRef,
    version: u64,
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
        self.chains.get(document).map(|chain| {
            let head = chain.len() as u64;
            (head, chain.last().is_some_and(|record| record.deleted))
        })
    }

    /// The staged candidate this credential names, when it is this attempt's and
    /// the supplied value matches every field the provider recorded.
    ///
    /// `StagedCandidate` is a value the caller holds, so the provider never
    /// trusts it: a mismatch is refused before the fence is evaluated.
    fn staged(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<&StagedCommit, KnowledgeError> {
        let staged = self
            .staging
            .get(&candidate.staging.0)
            .filter(|staged| staged.attempt == attempt.0)
            .ok_or(KnowledgeError::StagingExpired)?;
        if staged.document != candidate.document
            || staged.commit != candidate.commit
            || staged.version != candidate.version
        {
            return Err(KnowledgeError::InvalidDocument(format!(
                "candidate disagrees with its staged record: {}",
                document_label(&candidate.document)
            )));
        }
        Ok(staged)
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
        // A decided operation id may not acquire a lineage record afterwards:
        // otherwise a direct call could attach a record the decision never used.
        if self.batches.contains_key(&record.operation_id) {
            return Err(KnowledgeError::AlreadyExists(record.operation_id.clone()));
        }
        match self.lineage.get(&record.operation_id) {
            Some(existing) if existing == record => Ok(()),
            Some(_) => Err(KnowledgeError::AlreadyExists(record.operation_id.clone())),
            None => {
                // Only a genuinely new record needs persistence, so the injected
                // failure cannot override the replay or conflict answer above.
                #[cfg(test)]
                if std::mem::take(&mut self.fail_next_lineage_write) {
                    return Err(KnowledgeError::ProviderFailed(
                        "lineage write refused".to_owned(),
                    ));
                }
                self.lineage
                    .insert(record.operation_id.clone(), record.clone());
                Ok(())
            }
        }
    }

    fn append(&mut self, document: &DocumentRef, record: VersionRecord) {
        self.chains
            .entry(document.clone())
            .or_default()
            .push(record);
    }
}

impl MemoryDocumentStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Fault injection for the lineage-before-decision precondition: the next
    /// `write_lineage` answers `ProviderFailed`.
    ///
    /// Test-only: both callers live in this file's test module, and a real
    /// provider's own failure modes replace it at S3.
    #[cfg(test)]
    pub(crate) fn fail_next_lineage_write(&self) {
        self.lock().fail_next_lineage_write = true;
    }
}

/// The diagnostic spelling of an address: `/`-joined for error messages and
/// nothing else. Two distinct addresses may print alike, so it is never a key.
fn document_label(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

fn not_found_version(version: &DocumentVersion) -> KnowledgeError {
    KnowledgeError::NotFound(format!(
        "{}@{}",
        document_label(&version.document),
        version.version
    ))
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
/// coarse section identity S1 has without duplicating the grammar. Fenced code
/// is skipped, and only levels 1–6 are headings.
fn heading_ids(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut fence: Option<(char, usize)> = None;
    let mut ids = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((open, len)) = fence {
            if is_closing_fence(trimmed, open, len) {
                fence = None;
            }
            continue;
        }
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = trimmed.chars().take_while(|c| Some(*c) == marker).count();
        if let Some(open) = marker.filter(|_| run >= 3) {
            fence = Some((open, run));
            continue;
        }
        let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        // The separator may be a space, a tab, or the line break itself.
        match trimmed.as_bytes().get(hashes) {
            None => ids.push(String::new()),
            Some(b' ' | b'\t') => ids.push(trimmed[hashes..].trim().to_owned()),
            Some(_) => {}
        }
    }
    ids
}

/// A fence closes on its own marker, at least as long as the opening run, with
/// nothing after it but whitespace. An unclosed fence therefore runs to EOF.
fn is_closing_fence(trimmed: &str, marker: char, open_len: usize) -> bool {
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= open_len && trimmed[run..].trim().is_empty()
}

#[async_trait]
impl DocumentStore for MemoryDocumentStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            atomic_multi_publish: true,
        }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        let mut state = self.lock();
        let id = state.mint("attempt");
        state.attempts.insert(id.clone(), AttemptState::Live);
        Ok(AttemptCredential(id))
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        Ok(self
            .lock()
            .head_of(document)
            .map(|(version, deleted)| DocumentHead {
                document: document.clone(),
                version,
                deleted,
            }))
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        let state = self.lock();
        let chain = state
            .chains
            .get(&version.document)
            .ok_or_else(|| not_found_version(version))?;
        version_record(chain, version).map(|record| record.bytes.clone())
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        let mut state = self.lock();
        state.live_attempt(request.attempt)?;
        let head = state.head_of(request.document);
        match request.expected_base {
            // `Some(n)` names an existing version, so an absent head can never
            // match it — including `Some(0)`. Zero appears only in the payload.
            Some(expected) => {
                if head.map(|(version, _)| version) != Some(expected) {
                    return Err(KnowledgeError::StaleBase {
                        document: document_label(request.document),
                        expected,
                        current: head.map_or(0, |(version, _)| version),
                    });
                }
            }
            None => {
                if head.is_some() {
                    return Err(KnowledgeError::AlreadyExists(
                        request.document.entry_id.clone(),
                    ));
                }
            }
        }
        let path = request.path;
        if !is_canonical_path(path) {
            return Err(KnowledgeError::InvalidDocument(format!(
                "non-canonical path: {path}"
            )));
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
                version,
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
        let staged = state.staged(attempt, candidate)?;
        let current = state
            .head_of(&staged.document)
            .map_or(0, |(version, _)| version);
        let expected = staged.version - 1;
        if current != expected {
            return Err(KnowledgeError::StaleBase {
                document: document_label(&staged.document),
                expected,
                current,
            });
        }
        let record = VersionRecord {
            commit: staged.commit.clone(),
            bytes: staged.bytes.clone(),
            deleted: staged.deleted,
        };
        let document = staged.document.clone();
        let version = staged.version;
        state.staging.remove(&candidate.staging.0);
        state.append(&document, record);
        Ok(DocumentVersion { document, version })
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
        // Check 5 and point 5: the staged record, never the caller's value,
        // names the bytes, the commit, the version and the parent.
        let mut staged = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let entry = state.staged(attempt, candidate)?;
            staged.push((
                candidate,
                entry.version,
                entry.commit.clone(),
                entry.bytes.clone(),
                entry.deleted,
            ));
        }
        // Point 3: one credential publishes once, so a repeated credential is
        // refused before the decision point whatever the atomicity demand. Were
        // it allowed through, the second occurrence would report `Unpublished`
        // while naming a credential the first occurrence had already spent.
        let mut credentials = BTreeSet::new();
        for (candidate, ..) in &staged {
            if !credentials.insert(candidate.staging.0.as_str()) {
                return Err(KnowledgeError::InvalidDocument(
                    "duplicate staging credential".to_owned(),
                ));
            }
        }
        if require_atomic {
            // A strict batch is all-or-none, so a duplicate target is refused
            // before the decision point and moves no head.
            let mut targets = BTreeSet::new();
            for (candidate, ..) in &staged {
                if !targets.insert(&candidate.document) {
                    return Err(KnowledgeError::InvalidDocument(format!(
                        "duplicate target: {}",
                        document_label(&candidate.document)
                    )));
                }
            }
        }
        // Check 6: the first candidate whose parent moved, in input order.
        for (candidate, version, ..) in &staged {
            let current = state
                .head_of(&candidate.document)
                .map_or(0, |(head, _)| head);
            if current != version - 1 {
                return Err(KnowledgeError::StaleBase {
                    document: document_label(&candidate.document),
                    expected: version - 1,
                    current,
                });
            }
        }
        // Check 7: the decision ref of an earlier call on this operation id is
        // still here, because S1 never retires one. The request that decided it
        // is not replayed either: settlement is S3's, so a caller reusing the id
        // is told the ref exists rather than handed a second batch. This runs
        // before the lineage write so a refused replay persists nothing.
        if state.batches.contains_key(operation_id) {
            return Err(KnowledgeError::AlreadyExists(operation_id.to_owned()));
        }
        if let Some(record) = lineage {
            if record.operation_id != operation_id {
                return Err(KnowledgeError::InvalidDocument(
                    "lineage operation id".to_owned(),
                ));
            }
            // Check 9: the decision ref may only exist once the lineage record does.
            state.write_lineage(record)?;
        }
        // The decision point: the ref is created here and kept until settlement,
        // which S1 leaves to S3.
        let batch = BatchCredential(state.mint("batch"));
        state
            .batches
            .insert(operation_id.to_owned(), attempt.0.clone());
        let mut outcomes = Vec::with_capacity(staged.len());
        for (candidate, version, commit, bytes, deleted) in staged {
            // Each head is published by its own compare-and-swap against the
            // staged parent. Nothing can interleave here (one mutex), so only a
            // non-strict batch that names the same document twice reaches the
            // moved-parent branch below.
            let current = state
                .head_of(&candidate.document)
                .map_or(0, |(head, _)| head);
            if current != version - 1 {
                outcomes.push(PublishOutcome::Unpublished {
                    document: candidate.document.clone(),
                    reason: UnpublishedReason::HeadMoved,
                });
                continue;
            }
            state.append(
                &candidate.document,
                VersionRecord {
                    commit: commit.clone(),
                    bytes,
                    deleted,
                },
            );
            outcomes.push(PublishOutcome::Published {
                document: candidate.document.clone(),
                version,
                commit,
            });
        }
        // Every staging credential, published or not, stays where it is: an
        // unpublished candidate keeps its credential so a caller can see why it
        // failed and re-stage, and a published one is only releasable by
        // settlement, which S1 does not perform.
        Ok(BatchOutcome { batch, outcomes })
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        let mut state = self.lock();
        match state.attempts.get(&attempt.0) {
            Some(AttemptState::Revoked) => return Ok(()),
            Some(AttemptState::Live) => {}
            None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
        // A decided batch's credentials are only releasable by settlement (S3),
        // so releasing the attempt here would strand a decided batch with no
        // way to reach its own outcomes.
        if state
            .batches
            .values()
            .any(|decided_by| *decided_by == attempt.0)
        {
            return Err(KnowledgeError::InvalidDocument(
                "attempt decided a batch".to_owned(),
            ));
        }
        // The revocation marker is written first and kept forever.
        state
            .attempts
            .insert(attempt.0.clone(), AttemptState::Revoked);
        state
            .staging
            .retain(|_, staged| staged.attempt != attempt.0);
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
            .get(document)
            .ok_or_else(|| KnowledgeError::NotFound(document_label(document)))?;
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

    async fn log(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
        if from.document != to.document {
            return Err(KnowledgeError::InvalidDocument(
                "log range spans two documents".to_owned(),
            ));
        }
        if from.version > to.version {
            return Err(KnowledgeError::InvalidDocument(
                "log range is newest-first".to_owned(),
            ));
        }
        let state = self.lock();
        let chain = state
            .chains
            .get(&to.document)
            .ok_or_else(|| not_found_version(to))?;
        let head = chain.len() as u64;
        if from.version < 1 || from.version > head || to.version < 1 || to.version > head {
            return Err(KnowledgeError::NotFound(format!(
                "{} log {}..{}",
                document_label(&to.document),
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

    async fn diff(
        &self,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> Result<DocumentDiff, KnowledgeError> {
        if from.document != to.document {
            return Err(KnowledgeError::InvalidDocument(
                "diff spans two documents".to_owned(),
            ));
        }
        let state = self.lock();
        let chain = state
            .chains
            .get(&to.document)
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
    fn read_capabilities(&self) -> super::ReadCapabilities {
        super::ReadCapabilities {
            search: false,
            hydrate: true,
            anchored: false,
            findings: false,
        }
    }

    async fn ensure_view(
        &self,
        _scope: &ReadScope,
        version: &DocumentVersion,
    ) -> Result<CurrentView, KnowledgeError> {
        let head = self
            .store
            .head(&version.document)
            .await?
            .filter(|head| !head.deleted);
        let head =
            head.ok_or_else(|| KnowledgeError::NotFound(document_label(&version.document)))?;
        if version.version > head.version {
            return Err(KnowledgeError::NotFound(document_label(&version.document)));
        }
        if head.version != version.version {
            return Err(KnowledgeError::ViewStale);
        }
        Ok(CurrentView {
            document: version.document.clone(),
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

    async fn search(
        &self,
        _scope: &ReadScope,
        _candidates: &[DocumentVersion],
        _query: &str,
        _limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        // shortcut: S1's seam has no document enumeration, so the visible
        // candidate set is empty until the stored projection lands (S5).
        Ok(Vec::new())
    }

    async fn hydrate(
        &self,
        _scope: &ReadScope,
        handle: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError> {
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
        if section.span != handle.span || section.span_digest != handle.span_digest {
            return Err(KnowledgeError::NotFound(handle.section.clone()));
        }
        let span = bytes
            .get(handle.span.clone())
            .ok_or_else(|| KnowledgeError::NotFound(handle.section.clone()))?;
        if blake3::hash(span).to_hex()[..32] != handle.span_digest {
            return Err(KnowledgeError::NotFound(handle.section.clone()));
        }
        Ok(HydratedSpan {
            handle: handle.clone(),
            bytes: span.to_vec(),
        })
    }

    async fn anchored(
        &self,
        _scope: &ReadScope,
        _handle: &SectionHandle,
    ) -> Result<Vec<AnchoredEntry>, KnowledgeError> {
        // shortcut: no anchor store exists in S1 (S5 owns the anchor inputs).
        Ok(Vec::new())
    }

    async fn findings(
        &self,
        _scope: &ReadScope,
        _version: &DocumentVersion,
    ) -> Result<Vec<Finding>, KnowledgeError> {
        // shortcut: no drift engine exists in S1 (S5 owns drift evidence).
        Ok(Vec::new())
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};

    use super::*;
    use crate::knowledge::{Compilation, LineageBinding, LineageKind, Section};

    /// Test fixture, not a product compiler: ATX headings split the sections,
    /// the span digest hashes the span bytes, the fingerprint hashes the body
    /// after the heading line, and the whole-document digest is a stable hash
    /// of the bytes.
    struct HeadingsCompiler;

    impl Compiler for HeadingsCompiler {
        fn version(&self) -> &str {
            "headings-1"
        }

        fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
            let text = String::from_utf8_lossy(bytes).into_owned();
            // (span start, level, absolute end of the heading line, heading text,
            // absolute start of the heading text). The line end is absolute, so an
            // indented heading cannot make the body slice run past the span.
            let mut headings: Vec<(usize, u8, usize, String, usize)> = Vec::new();
            let mut offset = 0usize;
            for line in text.split_inclusive('\n') {
                let trimmed = line.trim_start();
                let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
                if hashes > 0 && trimmed[hashes..].starts_with(' ') {
                    let indent = line.len() - trimmed.len();
                    headings.push((
                        offset,
                        u8::try_from(hashes).unwrap_or(6),
                        offset + line.len(),
                        trimmed[hashes..].trim().to_owned(),
                        offset + indent + hashes + 1,
                    ));
                }
                offset += line.len();
            }
            let sections = headings
                .iter()
                .enumerate()
                .map(
                    |(index, (start, level, line_end, heading, heading_start))| {
                        let end = headings
                            .get(index + 1)
                            .map_or(text.len(), |(next, ..)| *next);
                        Section {
                            id: heading.clone(),
                            // This fixture's id is its heading text, so the id token is
                            // the heading text's own slice on the heading line.
                            id_span: *heading_start..*heading_start + heading.len(),
                            heading: heading.clone(),
                            level: *level,
                            kind: "section".to_owned(),
                            span: *start..end,
                            span_digest: blake3::hash(&bytes[*start..end]).to_hex()[..32]
                                .to_owned(),
                            fingerprint: digest(&text[*line_end..end]),
                        }
                    },
                )
                .collect();
            Ok(Compilation {
                metadata: None,
                sections,
                outline: headings
                    .iter()
                    .map(|(.., heading, _)| heading.clone())
                    .collect(),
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
                kind: LineageKind::Rename,
                target: None,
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
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(KnowledgeError::AttemptRevoked)
        );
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
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(KnowledgeError::AttemptRevoked)
        );
        // The batch path answers the same and writes nothing: no decision ref,
        // and the seeded credential is untouched.
        assert_eq!(
            store
                .publish_batch(
                    "op-revoked",
                    &attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    false
                )
                .await,
            Err(KnowledgeError::AttemptRevoked)
        );
        assert!(store.lock().batches.is_empty());
        assert!(store.lock().staging.contains_key(&candidate.staging.0));
        assert_eq!(store.head(&doc).await.expect("head"), None);
    }

    // Point 5: ownership, not mere presence. Both attempts stay live, so the
    // staging credential exists when the foreign attempt is refused — removing
    // the owner comparison would let the foreign attempt publish — and the
    // rightful owner still publishes that same credential afterwards.
    #[tokio::test]
    async fn publish_refuses_a_foreign_attempt_and_keeps_the_rightful_one_working() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let owner = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &owner, &doc, None, "# Alpha\n").await;
        let foreign = store.begin_attempt().await.expect("attempt");
        assert_eq!(
            store.publish(&foreign, &candidate).await,
            Err(KnowledgeError::StagingExpired)
        );
        assert_eq!(store.head(&doc).await.expect("head"), None);
        assert_eq!(
            store.publish(&owner, &candidate).await,
            Ok(DocumentVersion {
                document: doc.clone(),
                version: 1
            })
        );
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
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(KnowledgeError::StagingExpired)
        );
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
            store
                .discard(&AttemptCredential("attempt-never-issued".to_owned()))
                .await,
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

    // Point 3's one black-box partial outcome, restricted to the non-strict
    // path: two separate stagings of one document at the same base. The first
    // publishes, the second finds the head moved because of it. S1 releases
    // nothing on return, so both credentials are still resolvable and the
    // unpublished occurrence answers the fence, not `StagingExpired`.
    #[tokio::test]
    async fn a_publish_phase_failure_reports_the_remainder_unpublished() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        let second = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        let candidates = [first.clone(), second.clone()];
        let outcome = store
            .publish_batch("op-1", &attempt, &candidates, None, false)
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
        assert_eq!(
            store
                .head(&doc)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
        assert!(
            store.lock().staging.contains_key(&first.staging.0),
            "a published credential is retained until settlement"
        );
        assert!(store.lock().staging.contains_key(&second.staging.0));
        // Retained and still resolvable: the second staging reaches its fence.
        assert_eq!(
            store.publish(&attempt, &second).await,
            Err(KnowledgeError::StaleBase {
                document: "mind:test/alpha".to_owned(),
                expected: 0,
                current: 1,
            })
        );
    }

    // Point 3: one credential publishes once. A repeated credential is refused
    // before the decision point whatever the atomicity demand, because the
    // second occurrence could only be reported as unpublished while naming the
    // credential the first occurrence had already spent.
    #[tokio::test]
    async fn a_batch_refuses_a_repeated_staging_credential_whatever_the_atomicity_demand() {
        for require_atomic in [true, false] {
            let store = MemoryDocumentStore::new();
            let doc = document("alpha");
            let attempt = store.begin_attempt().await.expect("attempt");
            let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
            let refused = store
                .publish_batch(
                    "op-1",
                    &attempt,
                    &[candidate.clone(), candidate.clone()],
                    None,
                    require_atomic,
                )
                .await;
            assert_eq!(
                refused,
                Err(KnowledgeError::InvalidDocument(
                    "duplicate staging credential".to_owned()
                )),
                "require_atomic = {require_atomic}"
            );
            assert_eq!(store.head(&doc).await.expect("head"), None);
            assert!(store.lock().batches.is_empty(), "no decision ref");
            assert!(
                store.lock().staging.contains_key(&candidate.staging.0),
                "the credential is not consumed by a refused batch"
            );
        }
    }

    // The refusal table puts the duplicate-credential check (6) before the
    // lineage write (9): a repeated credential must not consume a lineage
    // record for a batch that cannot be decided.
    #[tokio::test]
    async fn a_repeated_credential_is_refused_before_the_lineage_record_is_written() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        let record = LineageRecord {
            operation_id: "op-1".to_owned(),
            bindings: Vec::new(),
        };
        let refused = store
            .publish_batch(
                "op-1",
                &attempt,
                &[candidate.clone(), candidate.clone()],
                Some(&record),
                false,
            )
            .await;
        assert_eq!(
            refused,
            Err(KnowledgeError::InvalidDocument(
                "duplicate staging credential".to_owned()
            )),
            "the duplicate check wins over the lineage write"
        );
        assert_eq!(
            store.lineage("op-1").await.expect("lineage"),
            None,
            "no lineage record is written for a batch that cannot be decided"
        );
        assert!(store.lock().batches.is_empty(), "no decision ref");
    }

    // Point 3: a strict batch is all-or-none, so two distinct stagings of one
    // document are refused before the decision point and move no head.
    #[tokio::test]
    async fn a_strict_batch_refuses_a_duplicate_target_and_moves_no_head() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        let second = stage(&store, &attempt, &doc, None, "# Alpha again\n").await;
        let refused = store
            .publish_batch(
                "op-1",
                &attempt,
                &[first.clone(), second.clone()],
                None,
                true,
            )
            .await;
        assert!(
            matches!(refused, Err(KnowledgeError::InvalidDocument(ref detail)) if detail.starts_with("duplicate target")),
            "{refused:?}"
        );
        assert_eq!(store.head(&doc).await.expect("head"), None);
        // No decision ref: the batch never happened.
        assert!(store.lock().batches.is_empty());
        assert!(store.lock().staging.contains_key(&first.staging.0));
        assert!(store.lock().staging.contains_key(&second.staging.0));
    }

    // Point 5: the provider owns the staged record, so an edited candidate is
    // refused instead of moving a fence. Staging at version 1, letting a
    // competing writer land version 1, then relabelling the candidate as
    // version 2 must not publish the old bytes on the new head.
    #[tokio::test]
    async fn an_edited_candidate_cannot_bypass_the_staged_parent_fence() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;

        let mut tampered = candidate.clone();
        tampered.version += 1;
        assert!(
            matches!(
                store.publish(&attempt, &tampered).await,
                Err(KnowledgeError::InvalidDocument(_))
            ),
            "a relabelled version must not move the fence"
        );

        let mut tampered = candidate.clone();
        tampered.commit = CommitRef("commit-foreign".to_owned());
        assert!(matches!(
            store.publish(&attempt, &tampered).await,
            Err(KnowledgeError::InvalidDocument(_))
        ));

        let mut tampered = candidate.clone();
        tampered.document = document("beta");
        assert!(matches!(
            store.publish(&attempt, &tampered).await,
            Err(KnowledgeError::InvalidDocument(_))
        ));

        assert_eq!(store.head(&doc).await.expect("head"), None);

        // The same refusal applies per candidate inside a batch, before the
        // decision point.
        let mut tampered = candidate.clone();
        tampered.version = 9;
        assert!(matches!(
            store
                .publish_batch(
                    "op-1",
                    &attempt,
                    std::slice::from_ref(&tampered),
                    None,
                    true
                )
                .await,
            Err(KnowledgeError::InvalidDocument(_))
        ));
        assert!(store.lock().batches.is_empty());

        // No refusal consumed the genuine candidate.
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Ok(DocumentVersion {
                document: doc.clone(),
                version: 1
            })
        );
    }

    // Point 4: S1 does no settlement, so the decision ref survives the call.
    // A second call on the same operation id therefore meets the retained ref
    // and answers AlreadyExists. The parent check precedes the ref check, so
    // the second call must name targets whose parents are still current; with
    // the already-published set the fence answers first, which is asserted
    // below rather than papered over.
    #[tokio::test]
    async fn a_decided_batch_retains_the_ref_so_a_second_call_answers_already_exists() {
        let store = MemoryDocumentStore::new();
        let alpha = document("alpha");
        let gamma = document("gamma");
        let attempt = store.begin_attempt().await.expect("attempt");
        let a = stage(&store, &attempt, &alpha, None, "# Alpha\n").await;
        let g = stage(&store, &attempt, &gamma, None, "# Gamma\n").await;

        let outcome = store
            .publish_batch("op-1", &attempt, std::slice::from_ref(&a), None, false)
            .await
            .expect("batch");
        assert!(outcome.is_committed());
        assert!(
            store.lock().batches.contains_key("op-1"),
            "the decision ref is retained"
        );

        // A different, still-unpublished target passes every pre-decision check,
        // so the retained ref is what refuses the call.
        assert_eq!(
            store
                .publish_batch("op-1", &attempt, std::slice::from_ref(&g), None, false)
                .await,
            Err(KnowledgeError::AlreadyExists("op-1".to_owned()))
        );
        assert_eq!(store.head(&gamma).await.expect("head"), None);

        // The published set meets the parent check first, so the fence is the
        // answer even though the ref is also there.
        assert_eq!(
            store
                .publish_batch("op-1", &attempt, std::slice::from_ref(&a), None, false)
                .await,
            Err(KnowledgeError::StaleBase {
                document: "mind:test/alpha".to_owned(),
                expected: 0,
                current: 1,
            })
        );
    }

    // Point 4: nothing is released on return, published credentials included.
    // A retained one is still resolvable, so the later publish reaches that
    // candidate's fence instead of answering StagingExpired.
    #[tokio::test]
    async fn a_published_candidates_credential_survives_the_batch() {
        let store = MemoryDocumentStore::new();
        let alpha = document("alpha");
        let beta = document("beta");
        let attempt = store.begin_attempt().await.expect("attempt");
        let a = stage(&store, &attempt, &alpha, None, "# Alpha\n").await;
        let b = stage(&store, &attempt, &beta, None, "# Beta\n").await;
        let outcome = store
            .publish_batch("op-1", &attempt, &[a.clone(), b.clone()], None, true)
            .await
            .expect("batch");
        assert!(outcome.is_committed());

        assert!(store.lock().staging.contains_key(&a.staging.0));
        assert!(store.lock().staging.contains_key(&b.staging.0));
        assert_eq!(
            store.publish(&attempt, &a).await,
            Err(KnowledgeError::StaleBase {
                document: "mind:test/alpha".to_owned(),
                expected: 0,
                current: 1,
            })
        );
    }

    // Point 4: a decided batch is only releasable by settlement (S3), so
    // `discard` refuses and leaves every credential where it was.
    #[tokio::test]
    async fn discard_refuses_an_attempt_that_decided_a_batch() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        store
            .publish_batch(
                "op-1",
                &attempt,
                std::slice::from_ref(&candidate),
                None,
                true,
            )
            .await
            .expect("batch");

        assert_eq!(
            store.discard(&attempt).await,
            Err(KnowledgeError::InvalidDocument(
                "attempt decided a batch".to_owned()
            ))
        );
        assert!(
            store.lock().batches.contains_key("op-1"),
            "the decision ref survives"
        );
        assert!(
            store.lock().staging.contains_key(&candidate.staging.0),
            "the credential survives"
        );
        // The refused discard wrote no revocation marker.
        assert_eq!(
            store
                .head(&doc)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
        assert_eq!(
            store
                .stage(StageRequest {
                    document: &doc,
                    path: "docs/alpha.md",
                    bytes: b"# Alpha again\n",
                    expected_base: Some(1),
                    attempt: &attempt,
                })
                .await
                .map(|staged| staged.version),
            Ok(2),
            "the attempt is still live"
        );
    }

    // Point 4 of the write-lineage order: identical replay and conflict answer
    // before the injected failure, which only a new record can hit.
    #[tokio::test]
    async fn an_armed_lineage_failure_does_not_override_replay_or_conflict() {
        let store = MemoryDocumentStore::new();
        let original = record("op-1", "Alpha");
        store.write_lineage(&original).await.expect("first write");

        store.fail_next_lineage_write();
        assert_eq!(store.write_lineage(&original).await, Ok(()));
        // The hook is still armed, and the conflict is answered first.
        assert_eq!(
            store.write_lineage(&record("op-1", "Beta")).await,
            Err(KnowledgeError::AlreadyExists("op-1".to_owned()))
        );
        // A genuinely new record is where the failure belongs.
        assert_eq!(
            store.write_lineage(&record("op-2", "Gamma")).await,
            Err(KnowledgeError::ProviderFailed(
                "lineage write refused".to_owned()
            ))
        );
        assert_eq!(store.lineage("op-2").await.expect("lineage"), None);
        assert_eq!(
            store.lineage("op-1").await.expect("lineage"),
            Some(original)
        );
    }

    // AC7: the record outlives the staging set being released.
    #[tokio::test]
    async fn lineage_survives_the_staging_set_being_discarded() {
        let store = MemoryDocumentStore::new();
        let attempt = store.begin_attempt().await.expect("attempt");
        let staged = document("alpha");
        // The record names the document that is actually staged, so a provider
        // that dropped lineage keyed by a discarded document would differ.
        let record = record("op-1", "Alpha");
        store.write_lineage(&record).await.expect("write");
        let candidate = stage(&store, &attempt, &staged, None, "# Alpha\n").await;
        store.discard(&attempt).await.expect("discard");
        assert_eq!(store.lineage("op-1").await, Ok(Some(record)));
        // Staging removal is asserted on the registry: `AttemptRevoked` alone
        // cannot tell a retained credential from a deleted one, because the
        // revoked marker wins whether or not the staging set is still there.
        assert!(
            !store.lock().staging.contains_key(&candidate.staging.0),
            "discard removes the staging set, not only writing the marker"
        );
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

    // C3: an operation id that already decided a batch is refused before the
    // lineage write, so a replay cannot persist a record the decision never
    // used. Writing lineage first left the refused replay's record behind and
    // `lineage(id)` then named bytes no batch ever published.
    #[tokio::test]
    async fn a_replay_of_a_decided_operation_writes_no_lineage() {
        let store = MemoryDocumentStore::new();
        let alpha = document("alpha");
        let beta = document("beta");
        let attempt = store.begin_attempt().await.expect("attempt");
        let a = stage(&store, &attempt, &alpha, None, "# Alpha\n").await;
        let b = stage(&store, &attempt, &beta, None, "# Beta\n").await;
        // The decision is created without a lineage record.
        store
            .publish_batch("op-1", &attempt, std::slice::from_ref(&a), None, false)
            .await
            .expect("decide");
        assert_eq!(store.lineage("op-1").await.expect("lineage"), None);

        // The replay names a still-current target and a fresh record.
        let fresh = record("op-1", "Alpha");
        assert_eq!(
            store
                .publish_batch(
                    "op-1",
                    &attempt,
                    std::slice::from_ref(&b),
                    Some(&fresh),
                    false
                )
                .await,
            Err(KnowledgeError::AlreadyExists("op-1".to_owned()))
        );
        assert_eq!(
            store.lineage("op-1").await.expect("lineage"),
            None,
            "a refused replay persists no lineage record"
        );
        assert_eq!(store.head(&beta).await.expect("head"), None);

        // A direct write_lineage cannot attach a record to a decided id either.
        let direct = record("op-1", "Alpha");
        assert_eq!(
            store.write_lineage(&direct).await,
            Err(KnowledgeError::AlreadyExists("op-1".to_owned())),
            "a decided operation id may not acquire a lineage record"
        );
        assert_eq!(
            store.lineage("op-1").await.expect("lineage"),
            None,
            "the refused direct write persists nothing"
        );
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
                .publish_batch(
                    "op-1",
                    &attempt,
                    &[a.clone(), b.clone()],
                    Some(&record),
                    false
                )
                .await,
            Err(KnowledgeError::ProviderFailed(
                "lineage write refused".to_owned()
            ))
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

    // C1: the chain key is the structured address. `("a/b", "c")` and
    // `("a", "b/c")` join to the same string, so a joined key would let the
    // second document see the first's head: the create answers `AlreadyExists`,
    // the blob returns the first's bytes, and neither can be updated alone.
    #[tokio::test]
    async fn distinct_addresses_share_no_version_chain() {
        let store = MemoryDocumentStore::new();
        let left = DocumentRef {
            collection: "a/b".to_owned(),
            entry_id: "c".to_owned(),
        };
        let right = DocumentRef {
            collection: "a".to_owned(),
            entry_id: "b/c".to_owned(),
        };
        assert_ne!(left, right);
        assert_eq!(
            document_label(&left),
            document_label(&right),
            "the spelling collides"
        );

        let attempt = store.begin_attempt().await.expect("attempt");
        let left_v1 = stage(&store, &attempt, &left, None, "# Left\n").await;
        let right_v1 = stage(&store, &attempt, &right, None, "# Right\n").await;
        // Both create: a shared chain would refuse the second as `AlreadyExists`.
        assert_eq!(left_v1.version, 1);
        assert_eq!(right_v1.version, 1);
        store
            .publish(&attempt, &left_v1)
            .await
            .expect("publish left");
        store
            .publish(&attempt, &right_v1)
            .await
            .expect("publish right");

        assert_eq!(
            store
                .blob(&DocumentVersion {
                    document: left.clone(),
                    version: 1
                })
                .await,
            Ok(b"# Left\n".to_vec())
        );
        assert_eq!(
            store
                .blob(&DocumentVersion {
                    document: right.clone(),
                    version: 1
                })
                .await,
            Ok(b"# Right\n".to_vec())
        );

        let left_v2 = stage(&store, &attempt, &left, Some(1), "# Left\n\nmore\n").await;
        store
            .publish(&attempt, &left_v2)
            .await
            .expect("update left");
        assert_eq!(
            store
                .head(&left)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(2)
        );
        assert_eq!(
            store
                .head(&right)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
        assert_eq!(store.changes(&left).await.expect("left changes").len(), 2);
        assert_eq!(store.changes(&right).await.expect("right changes").len(), 1);
    }

    // C4: `None` is the only create fence. Comparing `Some(0)` against the
    // absent-head zero sentinel would create a document from an update fence.
    #[tokio::test]
    async fn some_zero_does_not_create_and_a_tombstone_fence_is_an_ordinary_base() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        assert_eq!(
            store
                .stage(StageRequest {
                    document: &doc,
                    path: "docs/alpha.md",
                    bytes: b"# Alpha\n",
                    expected_base: Some(0),
                    attempt: &attempt,
                })
                .await,
            Err(KnowledgeError::StaleBase {
                document: "mind:test/alpha".to_owned(),
                expected: 0,
                current: 0,
            })
        );
        assert_eq!(store.head(&doc).await.expect("head"), None);

        // A tombstone changes only the create fence: `None` refuses reuse, while
        // the tombstone's own version is a normal base for the next write.
        let created = stage(&store, &attempt, &doc, None, "# Alpha\n").await;
        store.publish(&attempt, &created).await.expect("publish");
        let tombstone = stage(&store, &attempt, &doc, Some(1), "").await;
        store
            .publish(&attempt, &tombstone)
            .await
            .expect("tombstone");
        assert_eq!(
            store
                .stage(StageRequest {
                    document: &doc,
                    path: "docs/alpha.md",
                    bytes: b"# Alpha\n\nrevived\n",
                    expected_base: None,
                    attempt: &attempt,
                })
                .await,
            Err(KnowledgeError::AlreadyExists("alpha".to_owned()))
        );
        let revived = stage(&store, &attempt, &doc, Some(2), "# Alpha\n\nrevived\n").await;
        assert_eq!(
            store.publish(&attempt, &revived).await,
            Ok(DocumentVersion {
                document: doc.clone(),
                version: 3
            })
        );
        assert_eq!(
            store.head(&doc).await.expect("head"),
            Some(DocumentHead {
                document: doc.clone(),
                version: 3,
                deleted: false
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
        assert_eq!(
            refused,
            Err(KnowledgeError::AlreadyExists("alpha".to_owned()))
        );
    }

    #[tokio::test]
    async fn changes_log_and_diff_read_the_version_chain() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n\none\n").await;
        store.publish(&attempt, &first).await.expect("publish");
        let second = stage(
            &store,
            &attempt,
            &doc,
            Some(1),
            "# Alpha\n\n## Beta\n\ntwo\n",
        )
        .await;
        store.publish(&attempt, &second).await.expect("publish");

        let changes = store.changes(&doc).await.expect("changes");
        assert_eq!(
            changes
                .iter()
                .map(|entry| entry.version)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );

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

    // Point 6: section identity is ATX heading text, so fenced code contributes
    // no section and `#######` (level 7) is not a heading. Each case is proven
    // on its own by one added heading: `Beta` follows the space-terminated
    // backtick closer, `Gamma` the tab-terminated tilde closer, `Delta` the
    // level-7 line. A closer that swallowed the rest of the file would leave
    // nothing after `Alpha`, and a level-7 heading would add `example`.
    #[tokio::test]
    async fn diff_ignores_fenced_code_and_non_atx_heading_levels() {
        let store = MemoryDocumentStore::new();
        let doc = document("alpha");
        let attempt = store.begin_attempt().await.expect("attempt");
        let first = stage(&store, &attempt, &doc, None, "# Alpha\n\nbody\n").await;
        store.publish(&attempt, &first).await.expect("publish");
        let second = stage(
            &store,
            &attempt,
            &doc,
            Some(1),
            "# Alpha\n\nbody\n\n```rust\n# example\n```  \n\n## Beta\n\n~~~\n# tilde example\n~~~\t\n\n### Gamma\n\n####### example\n\n## Delta\n",
        )
        .await;
        store.publish(&attempt, &second).await.expect("publish");

        let from = DocumentVersion {
            document: doc.clone(),
            version: 1,
        };
        let to = DocumentVersion {
            document: doc.clone(),
            version: 2,
        };
        let diff = store.diff(&from, &to).await.expect("diff");
        assert_eq!(
            diff.added_sections,
            vec!["Beta".to_owned(), "Gamma".to_owned(), "Delta".to_owned()]
        );
        assert!(diff.removed_sections.is_empty());
    }

    // The same rule inside the section scan itself: closing fences re-enable
    // heading detection, and levels 1 through 6 all count.
    #[test]
    fn heading_ids_skips_fences_and_rejects_level_seven() {
        let ids = heading_ids(b"# One\n```\n# not a heading\n```\n###### Six\n####### Seven\n");
        assert_eq!(ids, vec!["One".to_owned(), "Six".to_owned()]);
    }

    // Point 6's closure rules: a closing fence may carry trailing whitespace,
    // may be longer than its opening run, and may use either marker. Missing
    // any of them would swallow every heading after the block.
    #[test]
    fn a_closing_fence_accepts_trailing_whitespace_and_a_longer_run() {
        assert_eq!(
            heading_ids(b"```\n# hidden\n```  \n# visible\n"),
            vec!["visible".to_owned()]
        );
        assert_eq!(
            heading_ids(b"~~~\n# hidden\n~~~\t\n# visible\n"),
            vec!["visible".to_owned()]
        );
        assert_eq!(
            heading_ids(b"```\n# hidden\n`````\n# visible\n"),
            vec!["visible".to_owned()]
        );
        // A shorter or other-marker run does not close, so the block continues.
        assert_eq!(
            heading_ids(b"````\n# hidden\n```\n# still hidden\n````\n# visible\n"),
            vec!["visible".to_owned()]
        );
    }

    // Point 6's ATX rules: the separator may be a space, a tab, or the line
    // break itself; levels 1 through 6 all count and level 7 never does.
    #[test]
    fn heading_ids_accepts_a_tab_and_an_immediate_newline() {
        assert_eq!(
            heading_ids(b"#\tTab\n##\n### Three\n"),
            vec!["Tab".to_owned(), String::new(), "Three".to_owned()]
        );
        assert_eq!(heading_ids(b"#Tight\n"), Vec::<String>::new());
    }

    // Point 6: an unclosed fence runs to EOF, so nothing after it is a heading.
    #[test]
    fn an_unclosed_fence_runs_to_the_end_of_the_file() {
        assert_eq!(
            heading_ids(b"# One\n~~~\n# hidden\n# also hidden\n"),
            vec!["One".to_owned()]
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
        store
            .publish(&attempt, &tombstone)
            .await
            .expect("tombstone");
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

        let view = binding
            .ensure_view(
                &scope(),
                &DocumentVersion {
                    document: doc.clone(),
                    version: 1,
                },
            )
            .await
            .expect("view");
        assert_eq!(view.head, 1);
        assert_eq!(view.compiler_version, "headings-1");
        assert_eq!(binding.revalidate(&view).await, Ok(()));

        let second = stage(&store, &attempt, &doc, Some(1), "# Alpha\n\ntwo\n").await;
        store.publish(&attempt, &second).await.expect("publish");
        assert_eq!(
            binding.revalidate(&view).await,
            Err(KnowledgeError::ViewStale)
        );

        let fresh = binding
            .ensure_view(
                &scope(),
                &DocumentVersion {
                    document: doc.clone(),
                    version: 2,
                },
            )
            .await
            .expect("view");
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
            span: 0..b"# Alpha\n\nfirst body\n".len(),
            span_digest: blake3::hash(b"# Alpha\n\nfirst body\n").to_hex()[..32].to_owned(),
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
                        section: "Missing".to_owned(),
                        span: 0..0,
                        span_digest: String::new(),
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
        store
            .publish(&attempt, &tombstone)
            .await
            .expect("tombstone");
        assert_eq!(
            binding
                .ensure_view(
                    &scope(),
                    &DocumentVersion {
                        document: doc.clone(),
                        version: 2
                    }
                )
                .await,
            Err(KnowledgeError::NotFound("mind:test/alpha".to_owned()))
        );
    }

    // The witness derives the body boundary from the untrimmed line offset, so
    // an indented heading cannot make the fingerprint slice run past the span.
    #[test]
    fn an_indented_heading_fingerprints_its_body_without_panicking() {
        // A heading-only document: the old length arithmetic asked for 9..7.
        let alone = HeadingsCompiler.compile(b"  ## A\n").expect("compile");
        assert_eq!(alone.sections[0].span, 0..7);
        assert_eq!(alone.sections[0].fingerprint, digest(""));

        let compilation = HeadingsCompiler.compile(b"  ## A\n  x\n").expect("compile");
        assert_eq!(compilation.sections.len(), 1);
        let section = &compilation.sections[0];
        assert_eq!(section.span, 0..11);
        assert_eq!(section.level, 2);
        assert_eq!(section.fingerprint, digest("  x\n"));
    }
}
