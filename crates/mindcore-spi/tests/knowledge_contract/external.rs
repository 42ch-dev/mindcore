//! external provider: AC2 — a complete Knowledge provider written outside the
//! defining crate.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use async_trait::async_trait;

use mindcore_spi::{
    AnchoredEntry, AttemptCredential, BatchCredential, BatchOutcome, ChangeEntry, CommitRef,
    Compilation, Compiler, CurrentView, DocumentDiff, DocumentHead, DocumentRef, DocumentStore,
    DocumentVersion, Finding, HydratedSpan, KnowledgeError, LineageRecord, PublishOutcome,
    ReadBinding, ReadScope, SearchHit, SectionHandle, StageRequest, StagedCandidate,
    StagingCredential, StoreCapabilities, UnpublishedReason,
};

use super::{headings, label, version, LineCompiler, CAPABILITY_ATOMIC};

/// A complete Knowledge provider written outside the defining crate.
///
/// AC2's witness: it names only the published DTOs, implements all three
/// traits, and passes the same three groups the crate's own providers run.
#[derive(Default)]
pub(super) struct ExternalStore {
    compiler: LineCompiler,
    state: Mutex<ExternalState>,
}

#[derive(Default)]
struct ExternalState {
    next: u64,
    /// Issued attempts: `true` while live, `false` once revoked.
    attempts: BTreeMap<String, bool>,
    staging: BTreeMap<String, ExternalStaging>,
    /// Version chains keyed by the structured address: `collection` and
    /// `entry_id` are free strings, so no joined spelling is the identity.
    chains: BTreeMap<DocumentRef, Vec<ExternalVersion>>,
    lineage: BTreeMap<String, LineageRecord>,
    /// Decided batch refs: operation id to the attempt that decided it.
    batches: BTreeMap<String, String>,
}

struct ExternalStaging {
    attempt: String,
    document: DocumentRef,
    commit: CommitRef,
    version: u64,
    bytes: Vec<u8>,
}

struct ExternalVersion {
    commit: CommitRef,
    bytes: Vec<u8>,
}

/// One batch candidate resolved against its staged record.
struct Resolved {
    staging: String,
    document: DocumentRef,
    version: u64,
    commit: CommitRef,
    bytes: Vec<u8>,
}

impl ExternalState {
    fn mint(&mut self, prefix: &str) -> String {
        self.next += 1;
        format!("{prefix}-{}", self.next)
    }

    fn head_of(&self, document: &DocumentRef) -> Option<(u64, bool)> {
        self.chains.get(document).map(|chain| {
            (
                chain.len() as u64,
                chain.last().is_some_and(|version| version.bytes.is_empty()),
            )
        })
    }

    /// Checks 1 and 2 of every write path: revoked before absent.
    fn live(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        match self.attempts.get(&attempt.0) {
            Some(true) => Ok(()),
            Some(false) => Err(KnowledgeError::AttemptRevoked),
            None => Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
    }

    /// The staged record this credential names, when every caller-held field
    /// agrees with what the provider recorded.
    fn staged(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<&ExternalStaging, KnowledgeError> {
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
                label(&candidate.document)
            )));
        }
        Ok(staged)
    }

    fn write_lineage(&mut self, record: &LineageRecord) -> Result<(), KnowledgeError> {
        if self.batches.contains_key(&record.operation_id) {
            return Err(KnowledgeError::AlreadyExists(record.operation_id.clone()));
        }
        match self.lineage.get(&record.operation_id) {
            Some(existing) if existing == record => Ok(()),
            Some(_) => Err(KnowledgeError::AlreadyExists(record.operation_id.clone())),
            None => {
                self.lineage
                    .insert(record.operation_id.clone(), record.clone());
                Ok(())
            }
        }
    }
}

impl ExternalStore {
    fn lock(&self) -> std::sync::MutexGuard<'_, ExternalState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[async_trait]
impl DocumentStore for ExternalStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            atomic_multi_publish: true,
        }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        let mut state = self.lock();
        let id = state.mint("attempt");
        state.attempts.insert(id.clone(), true);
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
            .ok_or_else(|| KnowledgeError::NotFound(label(&version.document)))?;
        Ok(chain_record(chain, version)?.bytes.clone())
    }

    async fn stage(&self, request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        let mut state = self.lock();
        state.live(request.attempt)?;
        let head = state.head_of(request.document);
        match request.expected_base {
            // `Some(n)` names an existing version, so an absent head matches no
            // expected value; zero appears only in the refusal payload.
            Some(expected) => {
                if head.map(|(version, _)| version) != Some(expected) {
                    return Err(KnowledgeError::StaleBase {
                        document: label(request.document),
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
        if !is_canonical_path(request.path) {
            return Err(KnowledgeError::InvalidDocument(format!(
                "non-canonical path: {}",
                request.path
            )));
        }
        let attempt = request.attempt.0.clone();
        let number = head.map_or(1, |(version, _)| version + 1);
        let commit = CommitRef(state.mint("commit"));
        let staging = StagingCredential(state.mint("staging"));
        state.staging.insert(
            staging.0.clone(),
            ExternalStaging {
                attempt,
                document: request.document.clone(),
                commit: commit.clone(),
                version: number,
                bytes: request.bytes.to_vec(),
            },
        );
        Ok(StagedCandidate {
            document: request.document.clone(),
            commit,
            version: number,
            staging,
        })
    }

    async fn publish(
        &self,
        attempt: &AttemptCredential,
        candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        let mut state = self.lock();
        state.live(attempt)?;
        let staged = state.staged(attempt, candidate)?;
        let current = state
            .head_of(&staged.document)
            .map_or(0, |(version, _)| version);
        if current != staged.version - 1 {
            return Err(KnowledgeError::StaleBase {
                document: label(&staged.document),
                expected: staged.version - 1,
                current,
            });
        }
        let document = staged.document.clone();
        let number = staged.version;
        let record = ExternalVersion {
            commit: staged.commit.clone(),
            bytes: staged.bytes.clone(),
        };
        state.staging.remove(&candidate.staging.0);
        state
            .chains
            .entry(document.clone())
            .or_default()
            .push(record);
        Ok(version(&document, number))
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
        state.live(attempt)?;
        if require_atomic && !self.capabilities().atomic_multi_publish {
            return Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_ATOMIC));
        }
        if candidates.is_empty() {
            return Err(KnowledgeError::InvalidDocument("empty batch".to_owned()));
        }
        let mut staged = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            // Check 5 and point 5: the staged record, never the caller's value,
            // names the bytes, the commit, the version and the parent.
            let record = state.staged(attempt, candidate)?;
            staged.push(Resolved {
                staging: candidate.staging.0.clone(),
                document: record.document.clone(),
                version: record.version,
                commit: record.commit.clone(),
                bytes: record.bytes.clone(),
            });
        }
        // Check 6: one credential publishes once, so a repeat is refused
        // before the decision point whatever the atomicity demand.
        let mut credentials = BTreeSet::new();
        for candidate in &staged {
            if !credentials.insert(candidate.staging.clone()) {
                return Err(KnowledgeError::InvalidDocument(
                    "duplicate staging credential".to_owned(),
                ));
            }
        }
        if require_atomic {
            let mut targets = BTreeSet::new();
            for candidate in &staged {
                if !targets.insert(&candidate.document) {
                    return Err(KnowledgeError::InvalidDocument(format!(
                        "duplicate target: {}",
                        label(&candidate.document)
                    )));
                }
            }
        }
        // Check 7: the first candidate whose parent moved, in input order.
        for candidate in &staged {
            let current = state
                .head_of(&candidate.document)
                .map_or(0, |(head, _)| head);
            if current != candidate.version - 1 {
                return Err(KnowledgeError::StaleBase {
                    document: label(&candidate.document),
                    expected: candidate.version - 1,
                    current,
                });
            }
        }
        // The existing decision ref is checked before the lineage write, so a
        // refused replay persists nothing.
        if state.batches.contains_key(operation_id) {
            return Err(KnowledgeError::AlreadyExists(operation_id.to_owned()));
        }
        if let Some(record) = lineage {
            if record.operation_id != operation_id {
                return Err(KnowledgeError::InvalidDocument(
                    "lineage operation id".to_owned(),
                ));
            }
            state.write_lineage(record)?;
        }
        let batch = BatchCredential(state.mint("batch"));
        state
            .batches
            .insert(operation_id.to_owned(), attempt.0.clone());
        let mut outcomes = Vec::with_capacity(staged.len());
        for Resolved {
            document,
            version: number,
            commit,
            bytes,
            ..
        } in staged
        {
            let current = state.head_of(&document).map_or(0, |(head, _)| head);
            if current != number - 1 {
                outcomes.push(PublishOutcome::Unpublished {
                    document,
                    reason: UnpublishedReason::HeadMoved,
                });
                continue;
            }
            state
                .chains
                .entry(document.clone())
                .or_default()
                .push(ExternalVersion {
                    commit: commit.clone(),
                    bytes,
                });
            outcomes.push(PublishOutcome::Published {
                document,
                version: number,
                commit,
            });
        }
        Ok(BatchOutcome { batch, outcomes })
    }

    async fn discard(&self, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        let mut state = self.lock();
        match state.attempts.get(&attempt.0) {
            Some(false) => return Ok(()),
            Some(true) => {}
            None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
        }
        if state
            .batches
            .values()
            .any(|decided_by| *decided_by == attempt.0)
        {
            return Err(KnowledgeError::InvalidDocument(
                "attempt decided a batch".to_owned(),
            ));
        }
        state.attempts.insert(attempt.0.clone(), false);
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
            .ok_or_else(|| KnowledgeError::NotFound(label(document)))?;
        Ok(chain
            .iter()
            .enumerate()
            .map(|(index, version)| ChangeEntry {
                version: index as u64 + 1,
                commit: version.commit.clone(),
                deleted: version.bytes.is_empty(),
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
            .ok_or_else(|| KnowledgeError::NotFound(label(&to.document)))?;
        let head = chain.len() as u64;
        if from.version < 1 || from.version > head || to.version < 1 || to.version > head {
            return Err(KnowledgeError::NotFound(format!(
                "{} log {}..{}",
                label(&to.document),
                from.version,
                to.version
            )));
        }
        Ok(chain
            .iter()
            .enumerate()
            .map(|(index, version)| (index as u64 + 1, version))
            .filter(|(number, _)| *number >= from.version && *number <= to.version)
            .map(|(number, version)| ChangeEntry {
                version: number,
                commit: version.commit.clone(),
                deleted: version.bytes.is_empty(),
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
            .ok_or_else(|| KnowledgeError::NotFound(label(&to.document)))?;
        let before = chain_record(chain, from)?;
        let after = chain_record(chain, to)?;
        let before_sections: Vec<String> = headings(&before.bytes)
            .into_iter()
            .map(|(.., heading, _)| heading)
            .collect();
        let after_sections: Vec<String> = headings(&after.bytes)
            .into_iter()
            .map(|(.., heading, _)| heading)
            .collect();
        Ok(DocumentDiff {
            from: from.clone(),
            to: to.clone(),
            deleted: after.bytes.is_empty(),
            added_sections: after_sections
                .iter()
                .filter(|heading| !before_sections.contains(heading))
                .cloned()
                .collect(),
            removed_sections: before_sections
                .iter()
                .filter(|heading| !after_sections.contains(heading))
                .cloned()
                .collect(),
        })
    }
}

fn chain_record<'a>(
    chain: &'a [ExternalVersion],
    version: &DocumentVersion,
) -> Result<&'a ExternalVersion, KnowledgeError> {
    version
        .version
        .checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| chain.get(index))
        .ok_or_else(|| {
            KnowledgeError::NotFound(format!("{}@{}", label(&version.document), version.version))
        })
}

fn is_canonical_path(path: &str) -> bool {
    !path.is_empty() && !path.starts_with('/') && !path.split('/').any(|segment| segment == "..")
}

impl Compiler for ExternalStore {
    fn version(&self) -> &str {
        self.compiler.version()
    }

    fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
        self.compiler.compile(bytes)
    }
}

#[async_trait]
impl ReadBinding for ExternalStore {
    fn read_capabilities(&self) -> mindcore_spi::knowledge::ReadCapabilities {
        mindcore_spi::knowledge::ReadCapabilities {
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
        match DocumentStore::head(self, &version.document).await? {
            Some(head) if !head.deleted && head.version == version.version => Ok(CurrentView {
                document: version.document.clone(),
                head: head.version,
                compiler_version: self.compiler.version().to_owned(),
            }),
            Some(head) if !head.deleted && version.version > head.version => {
                Err(KnowledgeError::NotFound(label(&version.document)))
            }
            Some(head) if !head.deleted => Err(KnowledgeError::ViewStale),
            _ => Err(KnowledgeError::NotFound(label(&version.document))),
        }
    }

    async fn revalidate(&self, view: &CurrentView) -> Result<(), KnowledgeError> {
        let head = DocumentStore::head(self, &view.document).await?;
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
        Ok(Vec::new())
    }

    async fn hydrate(
        &self,
        _scope: &ReadScope,
        handle: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError> {
        let bytes = DocumentStore::blob(
            self,
            &DocumentVersion {
                document: handle.document.clone(),
                version: handle.version,
            },
        )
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
        Ok(Vec::new())
    }

    async fn findings(
        &self,
        _scope: &ReadScope,
        _version: &DocumentVersion,
    ) -> Result<Vec<Finding>, KnowledgeError> {
        Ok(Vec::new())
    }
}
