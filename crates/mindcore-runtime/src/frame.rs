//! Tenant-bound storage and retrieval for the future frame path.

use std::sync::Arc;

use mindcore_spi::DocumentStore;
use mindcore_spoke::entry::TenantRepos;
use mindcore_sqlite::retrieval::SqliteRetrieval;
use spoke_operations::SpokeResult;

// No frame is exposed until the caller can supply content admission and the remaining ports.
#[allow(dead_code)]
pub(crate) struct FrameComposition {
    documents: Arc<dyn DocumentStore>,
    retrieval: SqliteRetrieval,
}

#[allow(dead_code)]
impl FrameComposition {
    pub(crate) async fn for_tenant(repos: &TenantRepos, tenant: &str) -> SpokeResult<Self> {
        let db = match repos.authorities().for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let documents: Arc<dyn DocumentStore> = match repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        SpokeResult::Ok(Self {
            retrieval: SqliteRetrieval::new(db.pool.clone()),
            documents,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_spi::knowledge::{DocumentRef, StageRequest};
    use mindcore_spi::{RetrievalChannel, RetrievalInput, VisibleSet};
    use mindcore_sqlite::projection::{
        replace_document, DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow,
        SectionRow,
    };
    use mindcore_sqlite::TenantAuthorities;

    #[tokio::test]
    async fn tenant_composition_isolates_documents_and_retrieval() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = TenantRepos::new(authorities);
        let acme = match FrameComposition::for_tenant(&repos, "acme").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let other = match FrameComposition::for_tenant(&repos, "other").await {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let document = DocumentRef {
            collection: "mind".into(),
            entry_id: "entry".into(),
        };
        let attempt = acme.documents.begin_attempt().await.unwrap();
        let staged = acme
            .documents
            .stage(StageRequest {
                document: &document,
                path: "docs/entry.md",
                bytes: b"alpha",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .unwrap();
        acme.documents.publish(&attempt, &staged).await.unwrap();
        assert!(acme.documents.head(&document).await.unwrap().is_some());
        assert!(other.documents.head(&document).await.unwrap().is_none());

        let db = match repos.authorities().for_tenant("acme").await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let digest = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let rows = ProjectionRows {
            document: DocumentRow {
                collection: "mind".into(),
                entry_id: "entry".into(),
                path: "docs/entry.md".into(),
                version: staged.version,
                commit: staged.commit.0,
                compiler: "test".into(),
                span_digest: digest.into(),
            },
            sections: vec![SectionRow {
                section_id: "section".into(),
                kind: "note".into(),
                byte_start: 0,
                byte_end: 5,
                title: "section".into(),
                span_digest: digest.into(),
                fingerprint: digest.into(),
            }],
            document_index: Some(DocumentIndexRow {
                title: "entry".into(),
                summary: String::new(),
                tokens: "{}".into(),
            }),
            section_index: vec![SectionIndexRow {
                section_id: "section".into(),
                text: "alpha".into(),
                tokens: r#"{"alpha":[0]}"#.into(),
            }],
            vectors: vec![],
        };
        assert!(matches!(
            replace_document(&db.pool, None, &rows).await,
            SpokeResult::Ok(true)
        ));
        let mut visible = VisibleSet::new();
        visible.admit("entry", "section");
        let input = RetrievalInput {
            text: "alpha".into(),
            query: None,
            k: 5,
            per_document_cap: 5,
            visible,
        };
        assert!(
            matches!(acme.retrieval.search("mind", &input).await, SpokeResult::Ok(response) if response.candidates.len() == 1)
        );
        assert!(
            matches!(other.retrieval.search("mind", &input).await, SpokeResult::Ok(response) if response.candidates.is_empty())
        );
    }
}
