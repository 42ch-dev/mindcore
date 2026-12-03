//! Tenant-bound storage and retrieval for the future frame path.

use std::sync::Arc;

use mindcore_spi::frame::{FrameAdmission, RuleReader, RuleSet};
use mindcore_spi::DocumentStore;
use mindcore_spoke::entry::TenantRepos;
use mindcore_spoke::frame_reader::{load_hard_rules, StoreRuleVersionFence};
use mindcore_sqlite::{principal_tenant, retrieval::SqliteRetrieval, TenantDb};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};
use spoke_schemas::Principal;

// No frame is exposed until the caller can supply content admission and the remaining ports.
#[allow(dead_code)]
pub(crate) struct FrameComposition {
    principal: Principal,
    authority: Arc<TenantDb>,
    documents: Arc<dyn DocumentStore>,
    retrieval: SqliteRetrieval,
}

#[allow(dead_code)]
impl FrameComposition {
    pub(crate) async fn for_authenticated_principal(
        principal: Principal,
        repos: &Arc<TenantRepos>,
    ) -> SpokeResult<Self> {
        let Some(tenant) = principal_tenant(&principal) else {
            return SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                message: "knowledge scope not authorized".to_string(),
                details: None,
            });
        };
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
            principal,
            authority: db,
            documents,
        })
    }

    pub(crate) fn principal(&self) -> &Principal {
        &self.principal
    }

    pub(crate) fn authority(&self) -> &Arc<TenantDb> {
        &self.authority
    }

    pub(crate) fn documents(&self) -> &dyn DocumentStore {
        self.documents.as_ref()
    }

    pub(crate) fn retrieval(&self) -> &SqliteRetrieval {
        &self.retrieval
    }

    pub(crate) fn rule_version_fence(&self) -> StoreRuleVersionFence<'_> {
        StoreRuleVersionFence {
            documents: self.documents(),
        }
    }
}

#[async_trait::async_trait]
impl RuleReader for FrameComposition {
    async fn read_rules(
        &self,
        documents: &dyn DocumentStore,
        collection: &str,
        admission: &FrameAdmission,
        freshness: &dyn mindcore_spi::RuleVersionFence,
    ) -> SpokeResult<RuleSet> {
        load_hard_rules(
            &self.authority.pool,
            documents,
            collection,
            admission,
            freshness,
        )
        .await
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

    fn principal(tenant: &str) -> Principal {
        serde_json::from_value(serde_json::json!({
            "principal_id": "test",
            "extensions": { "mindcore": { "tenant": tenant } }
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn missing_tenant_refuses_composition() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = match TenantAuthorities::open(temp.path().join("root")).await {
            SpokeResult::Ok(value) => Arc::new(value),
            SpokeResult::Reject(error) => panic!("{error:?}"),
        };
        let repos = Arc::new(TenantRepos::new(authorities));
        let principal = serde_json::from_value(serde_json::json!({
            "principal_id": "test",
            "extensions": {}
        }))
        .unwrap();
        assert!(matches!(
            FrameComposition::for_authenticated_principal(principal, &repos).await,
            SpokeResult::Reject(SpokeReject {
                code: SpokeRejectCode::NotAuthorized,
                details: None,
                ..
            })
        ));
    }

    #[tokio::test]
    async fn tenant_composition_isolates_documents_and_retrieval() {
        let temp = tempfile::TempDir::new().unwrap();
        let authorities = Arc::new(
            match TenantAuthorities::open(temp.path().join("root")).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            },
        );
        let repos = Arc::new(TenantRepos::new(authorities));
        let acme =
            match FrameComposition::for_authenticated_principal(principal("acme"), &repos).await {
                SpokeResult::Ok(value) => value,
                SpokeResult::Reject(error) => panic!("{error:?}"),
            };
        let other =
            match FrameComposition::for_authenticated_principal(principal("other"), &repos).await {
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
