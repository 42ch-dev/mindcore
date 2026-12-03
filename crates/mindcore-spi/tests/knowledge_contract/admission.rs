use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use mindcore_spi::knowledge::{
    AdmittedReadBinding, AnchoredEntry, CurrentView, DocumentRef, DocumentVersion, Finding,
    HydratedSpan, KnowledgeError, ReadAdmission, ReadBinding, ReadCapabilities, ReadScope,
    ReadTarget, SearchHit, SectionHandle,
};

struct Denied;

#[async_trait]
impl ReadAdmission for Denied {
    async fn admit(&self, _: &ReadScope, _: ReadTarget<'_>) -> Result<(), KnowledgeError> {
        Err(KnowledgeError::CapabilityUnavailable("knowledge_read"))
    }
    async fn candidates(&self, _: &ReadScope) -> Result<Vec<DocumentVersion>, KnowledgeError> {
        unreachable!()
    }
}

#[derive(Default)]
struct Probe(AtomicUsize);

#[async_trait]
impl ReadBinding for Probe {
    fn read_capabilities(&self) -> ReadCapabilities {
        ReadCapabilities {
            search: true,
            hydrate: true,
            anchored: false,
            findings: false,
        }
    }
    async fn ensure_view(
        &self,
        _: &ReadScope,
        _: &DocumentVersion,
    ) -> Result<CurrentView, KnowledgeError> {
        unreachable!()
    }
    async fn revalidate(&self, _: &CurrentView) -> Result<(), KnowledgeError> {
        unreachable!()
    }
    async fn search(
        &self,
        _: &ReadScope,
        candidates: &[DocumentVersion],
        _: &str,
        limit: usize,
    ) -> Result<Vec<SearchHit>, KnowledgeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(["one", "two"]
            .into_iter()
            .filter(|id| {
                candidates
                    .iter()
                    .any(|candidate| candidate.document.entry_id == *id)
            })
            .take(limit)
            .map(|id| SearchHit {
                handle: SectionHandle {
                    document: DocumentRef {
                        collection: "shared".into(),
                        entry_id: id.into(),
                    },
                    version: 1,
                    section: "section".into(),
                    span: 0..1,
                    span_digest: String::new(),
                },
                score: 1.0,
            })
            .collect())
    }
    async fn hydrate(
        &self,
        _: &ReadScope,
        _: &SectionHandle,
    ) -> Result<HydratedSpan, KnowledgeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        unreachable!()
    }
    async fn anchored(
        &self,
        _: &ReadScope,
        _: &SectionHandle,
    ) -> Result<Vec<AnchoredEntry>, KnowledgeError> {
        unreachable!()
    }
    async fn findings(
        &self,
        _: &ReadScope,
        _: &DocumentVersion,
    ) -> Result<Vec<Finding>, KnowledgeError> {
        unreachable!()
    }
}

#[tokio::test]
async fn missing_scope_or_grant_never_reaches_provider() {
    let provider = Probe::default();
    let reader = AdmittedReadBinding {
        binding: &provider,
        admission: &Denied,
    };
    let scope = super::scope();
    let handle = SectionHandle {
        document: super::document(),
        version: 1,
        section: "Alpha".into(),
        span: 0..super::V1.len(),
        span_digest: blake3::hash(super::V1).to_hex()[..32].to_owned(),
    };
    assert!(reader.search(None, "alpha", 1).await.is_err());
    assert!(reader.search(Some(&scope), "alpha", 1).await.is_err());
    assert!(reader.hydrate(None, &handle).await.is_err());
    assert!(reader.hydrate(Some(&scope), &handle).await.is_err());
    assert_eq!(provider.0.load(Ordering::SeqCst), 0);
}

struct PerMind;

#[async_trait]
impl ReadAdmission for PerMind {
    async fn admit(&self, scope: &ReadScope, target: ReadTarget<'_>) -> Result<(), KnowledgeError> {
        if let ReadTarget::Version(version) = target {
            if version.document.collection != "shared" || version.document.entry_id != scope.mind {
                return Err(KnowledgeError::NotFound("hidden".into()));
            }
        }
        Ok(())
    }
    async fn candidates(&self, scope: &ReadScope) -> Result<Vec<DocumentVersion>, KnowledgeError> {
        Ok(vec![DocumentVersion {
            document: DocumentRef {
                collection: "shared".into(),
                entry_id: scope.mind.clone(),
            },
            version: 1,
        }])
    }
}

#[tokio::test]
async fn shared_search_filters_each_minds_visible_versions() {
    let provider = Probe::default();
    let reader = AdmittedReadBinding {
        binding: &provider,
        admission: &PerMind,
    };
    for mind in ["one", "two"] {
        let scope = ReadScope {
            mind: mind.into(),
            collection: "shared".into(),
        };
        let hits = reader.search(Some(&scope), "", 1).await.unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].handle.document.entry_id, mind);
    }
}

struct MoveHead<'a> {
    store: &'a dyn mindcore_spi::DocumentStore,
    attempt: mindcore_spi::AttemptCredential,
}

#[async_trait]
impl ReadAdmission for MoveHead<'_> {
    async fn admit(&self, _: &ReadScope, target: ReadTarget<'_>) -> Result<(), KnowledgeError> {
        let ReadTarget::Version(version) = target else {
            unreachable!()
        };
        assert_eq!(version.version, 1);
        let next = super::stage(
            self.store,
            &self.attempt,
            &version.document,
            Some(1),
            super::V2,
        )
        .await;
        self.store.publish(&self.attempt, &next).await?;
        Ok(())
    }

    async fn candidates(&self, _: &ReadScope) -> Result<Vec<DocumentVersion>, KnowledgeError> {
        unreachable!()
    }
}

#[tokio::test]
async fn moved_head_between_admission_and_view_read_is_refused() {
    use mindcore_spi::knowledge::{MemoryDocumentStore, MemoryReadBinding};
    use mindcore_spi::DocumentStore;
    use std::sync::Arc;

    let store = Arc::new(MemoryDocumentStore::new());
    let attempt = store.begin_attempt().await.unwrap();
    let doc = super::document();
    let first = super::stage(store.as_ref(), &attempt, &doc, None, super::V1).await;
    store.publish(&attempt, &first).await.unwrap();
    let binding = MemoryReadBinding::new(store.clone(), Arc::new(super::LineCompiler));
    let admission = MoveHead {
        store: store.as_ref(),
        attempt,
    };
    let reader = AdmittedReadBinding {
        binding: &binding,
        admission: &admission,
    };
    let requested = DocumentVersion {
        document: doc,
        version: 1,
    };
    assert_eq!(
        reader.ensure_view(Some(&super::scope()), &requested).await,
        Err(KnowledgeError::ViewStale)
    );
}
