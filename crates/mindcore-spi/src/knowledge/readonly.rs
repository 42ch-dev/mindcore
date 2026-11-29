//! The read-only reference provider.
//!
//! [`ReadOnlyDocumentStore`] answers every read from the store it wraps and
//! refuses every write with the named publish capability. It holds no
//! compiler and no vector channel: the read-binding surface is composed from
//! the binding, not from this type.

use std::sync::Arc;

use async_trait::async_trait;

use super::{
    AttemptCredential, BatchOutcome, ChangeEntry, DocumentDiff, DocumentHead, DocumentRef,
    DocumentStore, DocumentVersion, KnowledgeError, LineageRecord, StageRequest, StagedCandidate,
    StoreCapabilities,
};

/// The capability name all six write methods refuse with.
const CAPABILITY_PUBLISH: &str = "knowledge.publish";

/// A store that reads through to `inner` and can never publish.
pub struct ReadOnlyDocumentStore {
    inner: Arc<dyn DocumentStore>,
}

impl ReadOnlyDocumentStore {
    pub fn new(store: Arc<dyn DocumentStore>) -> Self {
        Self { inner: store }
    }
}

#[async_trait]
impl DocumentStore for ReadOnlyDocumentStore {
    fn capabilities(&self) -> StoreCapabilities {
        StoreCapabilities {
            atomic_multi_publish: false,
        }
    }

    async fn begin_attempt(&self) -> Result<AttemptCredential, KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH))
    }

    async fn head(&self, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
        self.inner.head(document).await
    }

    async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
        self.inner.blob(version).await
    }

    async fn stage(&self, _request: StageRequest<'_>) -> Result<StagedCandidate, KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH))
    }

    async fn publish(
        &self,
        _attempt: &AttemptCredential,
        _candidate: &StagedCandidate,
    ) -> Result<DocumentVersion, KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH))
    }

    async fn publish_batch(
        &self,
        _operation_id: &str,
        _attempt: &AttemptCredential,
        _candidates: &[StagedCandidate],
        _lineage: Option<&LineageRecord>,
        _require_atomic: bool,
    ) -> Result<BatchOutcome, KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH))
    }

    async fn discard(&self, _attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH))
    }

    async fn lineage(&self, operation_id: &str) -> Result<Option<LineageRecord>, KnowledgeError> {
        self.inner.lineage(operation_id).await
    }

    async fn write_lineage(&self, _record: &LineageRecord) -> Result<(), KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable(CAPABILITY_PUBLISH))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::memory::MemoryDocumentStore;
    use crate::knowledge::{LineageRecord, ReadScope, StagingCredential};

    fn document() -> DocumentRef {
        DocumentRef {
            collection: "mind:test".to_owned(),
            entry_id: "alpha".to_owned(),
        }
    }

    async fn seeded() -> (ReadOnlyDocumentStore, DocumentVersion) {
        let inner = Arc::new(MemoryDocumentStore::new());
        let doc = document();
        let attempt = inner.begin_attempt().await.expect("attempt");
        let candidate = inner
            .stage(StageRequest {
                document: &doc,
                path: "docs/alpha.md",
                bytes: b"# Alpha\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("stage");
        let version = inner.publish(&attempt, &candidate).await.expect("publish");
        (ReadOnlyDocumentStore::new(inner), version)
    }

    #[tokio::test]
    async fn every_write_is_refused_with_the_publish_capability() {
        let (store, version) = seeded().await;
        let doc = document();
        let attempt = AttemptCredential("attempt-1".to_owned());
        let candidate = StagedCandidate {
            document: doc.clone(),
            commit: super::super::CommitRef("commit-1".to_owned()),
            version: 2,
            staging: StagingCredential("staging-1".to_owned()),
        };
        assert_eq!(
            store.capabilities(),
            StoreCapabilities {
                atomic_multi_publish: false
            }
        );

        let refused = KnowledgeError::CapabilityUnavailable("knowledge.publish");
        assert_eq!(
            store
                .begin_attempt()
                .await
                .expect_err("begin_attempt refuses"),
            refused
        );
        assert_eq!(
            store
                .stage(StageRequest {
                    document: &doc,
                    path: "docs/alpha.md",
                    bytes: b"# Alpha\n",
                    expected_base: Some(version.version),
                    attempt: &attempt,
                })
                .await
                .expect_err("stage refuses"),
            refused
        );
        assert_eq!(
            store
                .publish(&attempt, &candidate)
                .await
                .expect_err("publish refuses"),
            refused
        );
        assert_eq!(
            store
                .publish_batch(
                    "op-1",
                    &attempt,
                    std::slice::from_ref(&candidate),
                    None,
                    false
                )
                .await
                .expect_err("publish_batch refuses"),
            refused
        );
        assert_eq!(
            store.discard(&attempt).await.expect_err("discard refuses"),
            refused
        );
        assert_eq!(
            store
                .write_lineage(&LineageRecord {
                    operation_id: "op-1".to_owned(),
                    bindings: Vec::new(),
                })
                .await
                .expect_err("write_lineage refuses"),
            refused
        );
    }

    #[tokio::test]
    async fn every_read_is_delegated() {
        let (store, version) = seeded().await;
        let doc = document();
        assert_eq!(
            store.head(&doc).await.expect("head"),
            Some(DocumentHead {
                document: doc.clone(),
                version: 1,
                deleted: false
            })
        );
        assert_eq!(store.blob(&version).await, Ok(b"# Alpha\n".to_vec()));
        assert_eq!(store.changes(&doc).await.expect("changes").len(), 1);
        assert_eq!(store.log(&version, &version).await.expect("log").len(), 1);
        let diff = store.diff(&version, &version).await.expect("diff");
        assert!(diff.added_sections.is_empty() && diff.removed_sections.is_empty());
        assert_eq!(store.lineage("op-unknown").await, Ok(None));
    }

    #[tokio::test]
    async fn a_composed_binding_answers_the_read_surface() {
        use crate::knowledge::memory::MemoryReadBinding;
        use crate::knowledge::{Compilation, Section};
        use crate::knowledge::{Compiler, ReadBinding};

        struct Fixture;

        impl Compiler for Fixture {
            fn version(&self) -> &str {
                "fixture-1"
            }

            fn compile(&self, bytes: &[u8]) -> Result<Compilation, KnowledgeError> {
                let len = bytes.len();
                Ok(Compilation {
                    metadata: None,
                    sections: vec![Section {
                        id: "Alpha".to_owned(),
                        id_span: 0..len,
                        heading: "Alpha".to_owned(),
                        level: 1,
                        kind: "section".to_owned(),
                        span: 0..len,
                        span_digest: "digest".to_owned(),
                        fingerprint: "digest".to_owned(),
                    }],
                    outline: vec!["Alpha".to_owned()],
                    digest: "digest".to_owned(),
                    violations: Vec::new(),
                })
            }
        }

        let (store, _version) = seeded().await;
        let binding = MemoryReadBinding::new(Arc::new(store), Arc::new(Fixture));
        let scope = ReadScope {
            mind: "spc_test".to_owned(),
            collection: "mind:test".to_owned(),
        };
        let view = binding
            .ensure_view(&scope, &document())
            .await
            .expect("view");
        assert_eq!(view.head, 1);
        assert_eq!(binding.revalidate(&view).await, Ok(()));
    }
}
