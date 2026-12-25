//! The cold path's document history, log and diff: transport-free reads over the tenant's version
//! chain, used in-process by the scoped entry and the ingest path.

use std::sync::Arc;

use mindcore_base::ids::SpaceId;
use mindcore_spi::knowledge::{
    ChangeEntry, DocumentDiff, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError,
};
use mindcore_sqlite::AccessMode;
use mindcore_sqlite::TenantAuthorities;
use mindcore_sqlite::TransactionGuard;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use spoke_schemas::{Principal, Scope};

use crate::spoke::entry::authority::ReadOnlyDocumentAdapter;
use crate::spoke::entry::TenantRepos;
use crate::spoke::served_knowledge::{authorize_knowledge, refuse, storage_unavailable};

use crate::spoke::KNOWLEDGE_READ;

/// One document version replayed from the chain: the version it was asked for, whether that
/// version is a tombstone, and the blob's exact bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServedRevision {
    pub version: DocumentVersion,
    pub deleted: bool,
    pub bytes: Vec<u8>,
}

/// The served cold path beside the port: one document's history, log and diff over the tenant's
/// version chain (`2026-11-27-layered-knowledge-retrieval.md` L3).
///
/// The path is keyed by document and version and read only on request. The chain is the authority
/// and the projection is never consulted, so a replay, a log or a diff writes no `document_index`,
/// `section_index` or `vectors` row, and no search or ranking read can see a historical blob.
///
/// **Qualified.** Every read takes the admitted [`Principal`], the request [`Scope`] and each
/// endpoint's own `document_ref`: `scope_id` must name an admitted Mind — a scope that names none
/// has no grant to read and answers the knowledge face's fixed refusal — the document's collection
/// must be in that Mind's admitted read set, and the document must carry a disclosure record that
/// discloses it to this caller. A collection outside the set, a missing record and a record
/// disclosed to another viewpoint answer the one absence: the same id at the same version in the
/// primary collection and in a shared one replays its own history, and a log or a diff admits both
/// endpoints before either is read, so a hidden side is never disclosed beside a visible one.
pub struct MindHistoryReads {
    authorities: Arc<TenantAuthorities>,
    /// The tenant's document store, for the version chain. A read names one tenant twice — its
    /// authority here and its repository there — so the pair is judged once, at construction, and
    /// a cache over another root leaves no chain to read rather than two roots to read across.
    repos: Option<Arc<TenantRepos>>,
}

impl MindHistoryReads {
    /// The read face over a tenant cache and the document-store cache it reads chains from.
    pub fn new(authorities: Arc<TenantAuthorities>, repos: Arc<TenantRepos>) -> Self {
        let repos = Arc::ptr_eq(&authorities, repos.authorities()).then_some(repos);
        Self { authorities, repos }
    }

    /// One version of `document`: the exact bytes it carried, and whether that version is a
    /// tombstone, so the history path and the current-text path answer differently and say so.
    pub async fn history(
        &self,
        principal: &Principal,
        scope: &Scope,
        document: &DocumentRef,
        version: u64,
    ) -> SpokeResult<ServedRevision> {
        let store = match self.admit(principal, scope, &[document]).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        self.replay(store, document, version).await
    }

    /// One version of `document` with the scope's own bound caller and tenant as the only
    /// identity: the shared scoped entry has no separately supplied principal.
    pub async fn history_scoped(
        &self,
        scope: &Scope,
        document: &DocumentRef,
        version: u64,
    ) -> SpokeResult<ServedRevision> {
        let store = match self.admit_scoped(scope, &[document]).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        self.replay(store, document, version).await
    }

    /// The document's current version under the same admission and disclosure a history read
    /// requires: the real head, never a guessed or remembered version.
    ///
    /// A head that does not exist, or one that is a tombstone, is the one absence: the current
    /// state carries no source bytes to resolve. The caller reads the version this answers through
    /// the ordinary pinned read, so the current answer is the same immutable version a caller that
    /// named it explicitly would get.
    pub async fn current_scoped(&self, scope: &Scope, document: &DocumentRef) -> SpokeResult<u64> {
        let store = match self.admit_scoped(scope, &[document]).await {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match store.head(document).await {
            Ok(Some(head)) if !head.deleted => SpokeResult::Ok(head.version),
            Ok(_) => history_absent(document),
            Err(error) => history_refusal(error, document),
        }
    }

    /// The one-entry replay over an admitted chain.
    async fn replay(
        &self,
        store: Arc<dyn DocumentStore>,
        document: &DocumentRef,
        version: u64,
    ) -> SpokeResult<ServedRevision> {
        let pinned = DocumentVersion {
            document: document.clone(),
            version,
        };
        // The one-entry replay is the seam's bounded version read: `changes` walks the whole chain
        // and `version_at` is not a `DocumentStore` method.
        let deleted = match store.log(&pinned, &pinned).await {
            Ok(changes) => match changes.into_iter().last() {
                Some(change) => change.deleted,
                None => return history_absent(document),
            },
            Err(error) => return history_refusal(error, document),
        };
        match store.blob(&pinned).await {
            Ok(bytes) => SpokeResult::Ok(ServedRevision {
                version: pinned,
                deleted,
                bytes,
            }),
            Err(error) => history_refusal(error, document),
        }
    }

    /// Versions `from..=to` of one document, oldest first, inclusive of `to`.
    pub async fn log(
        &self,
        principal: &Principal,
        scope: &Scope,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> SpokeResult<Vec<ChangeEntry>> {
        let store = match self
            .admit(principal, scope, &[&from.document, &to.document])
            .await
        {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match store.log(from, to).await {
            Ok(changes) => SpokeResult::Ok(changes),
            Err(error) => history_refusal(error, &to.document),
        }
    }

    /// The section delta between two versions of one document.
    pub async fn diff(
        &self,
        principal: &Principal,
        scope: &Scope,
        from: &DocumentVersion,
        to: &DocumentVersion,
    ) -> SpokeResult<DocumentDiff> {
        let store = match self
            .admit(principal, scope, &[&from.document, &to.document])
            .await
        {
            SpokeResult::Ok(store) => store,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        match store.diff(from, to).await {
            Ok(diff) => SpokeResult::Ok(diff),
            Err(error) => history_refusal(error, &to.document),
        }
    }

    /// The cold path's admission, on one transaction: the tenant the principal names, the scope's
    /// shape, the caller's own live `knowledge_read` grant in the space the scope names, the Mind's
    /// admitted read set and every named document's own disclosure record — then the chain.
    async fn admit(
        &self,
        principal: &Principal,
        scope: &Scope,
        documents: &[&DocumentRef],
    ) -> SpokeResult<Arc<dyn DocumentStore>> {
        let Some(tenant) = mindcore_sqlite::principal_tenant(principal) else {
            return refuse();
        };
        self.admit_identity(
            crate::spoke::principal_id(principal),
            tenant,
            scope,
            documents,
        )
        .await
    }

    /// The scoped entry's admission: the scope's bound caller and tenant are the only identity,
    /// so a scope and a separately supplied principal can never diverge.
    async fn admit_scoped(
        &self,
        scope: &Scope,
        documents: &[&DocumentRef],
    ) -> SpokeResult<Arc<dyn DocumentStore>> {
        let (Some(principal), Some(tenant)) = (
            mindcore_sqlite::bound_caller(scope),
            mindcore_sqlite::bound_tenant(scope),
        ) else {
            return refuse();
        };
        self.admit_identity(principal, tenant, scope, documents)
            .await
    }

    /// The shared admission body over one already-selected caller identity.
    async fn admit_identity(
        &self,
        principal: &str,
        tenant: &str,
        scope: &Scope,
        documents: &[&DocumentRef],
    ) -> SpokeResult<Arc<dyn DocumentStore>> {
        if let SpokeResult::Reject(reject) = mindcore_sqlite::validate_admission_scope(scope) {
            return SpokeResult::Reject(reject);
        }
        // No default Mind: an empty scope names none, and inferring one would read another
        // caller's history.
        if scope.scope_id.is_empty() {
            return refuse();
        }
        let selected = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        let admitted = async {
            let space = SpaceId::new(scope.scope_id.as_str());
            if let SpokeResult::Reject(reject) =
                authorize_knowledge(&mut tx, principal, &space, &[KNOWLEDGE_READ]).await
            {
                return SpokeResult::Reject(reject);
            }
            let collections =
                match mindcore_sqlite::admitted_collections_in(&mut tx, &scope.scope_id).await {
                    SpokeResult::Ok(collections) => collections,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
            for document in documents {
                match mindcore_sqlite::history_document_admitted_in(
                    &mut tx,
                    &collections,
                    document,
                    principal,
                )
                .await
                {
                    SpokeResult::Ok(true) => {}
                    SpokeResult::Ok(false) => return history_absent(document),
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            SpokeResult::Ok(())
        }
        .await;
        match admitted {
            SpokeResult::Ok(()) => {
                if tx.commit().await.is_err() {
                    return storage_unavailable();
                }
            }
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                return SpokeResult::Reject(reject);
            }
        }
        let Some(repos) = self.repos.as_ref() else {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                "the served history face was built over a document-store cache of another authority root",
                None,
            );
        };
        if selected.access_mode() != AccessMode::ReadWrite {
            let view = match repos.for_tenant_read_only(tenant).await {
                SpokeResult::Ok(view) => view,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            return SpokeResult::Ok(Arc::new(ReadOnlyDocumentAdapter::new(
                view,
                repos.services().clone(),
            )));
        }
        match repos.for_tenant(tenant).await {
            SpokeResult::Ok(store) => SpokeResult::Ok(store as Arc<dyn DocumentStore>),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }
}

/// The one absence: a document outside the admitted read set, a missing disclosure record, a
/// retired record, a record disclosed to another viewpoint and a version the chain does not carry
/// answer alike, so a hidden object's existence does not leak.
fn history_absent<T>(document: &DocumentRef) -> SpokeResult<T> {
    spoke_reject(
        SpokeRejectCode::NotFound,
        format!(
            "no history for {}/{} in the admitted scope",
            document.collection, document.entry_id
        ),
        None,
    )
}

/// A store answer as the served face states it: absence stays absence, an unusable range is the
/// caller's input, and every other failure is the fixed storage text — never the store's own.
fn history_refusal<T>(error: KnowledgeError, document: &DocumentRef) -> SpokeResult<T> {
    if let Some(reject) = error.host_blocking_refusal() {
        return SpokeResult::Reject(reject);
    }
    match error {
        KnowledgeError::NotFound(_) => history_absent(document),
        KnowledgeError::InvalidDocument(_) => spoke_reject(
            SpokeRejectCode::InvalidInput,
            "the history range names two documents or orders its versions newest first",
            None,
        ),
        _ => storage_unavailable(),
    }
}

/// Q01-AC18: the served history face keeps a host blocking failure's own refusal.
#[cfg(test)]
mod refusal_tests {
    use super::*;
    use spoke_operations::SpokeReject;

    #[test]
    fn a_join_failure_keeps_the_hosts_refusal() {
        let document = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.a".to_owned(),
        };
        let reject = match history_refusal::<()>(host_failure_error(), &document) {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(_) => panic!("a failed worker cannot answer"),
        };
        assert_host_refusal(&reject);
    }

    fn host_failure_error() -> KnowledgeError {
        let mut details = serde_json::Map::new();
        details.insert(
            "kind".to_owned(),
            serde_json::Value::String("blocking_join_failed".to_owned()),
        );
        details.insert(
            "retry_class".to_owned(),
            serde_json::Value::String("retryable".to_owned()),
        );
        KnowledgeError::HostBlockingFailed {
            message: "the host blocking service failed to finish a job".to_owned(),
            details,
        }
    }

    fn assert_host_refusal(reject: &SpokeReject) {
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.as_ref().expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }
}
