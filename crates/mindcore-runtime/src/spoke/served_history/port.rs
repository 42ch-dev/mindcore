//! The grant-checking history port a Connect face installs.
//!
//! The wrapped port is the history port the face serves (`RoutedKnowledgeStore` today); it keeps
//! no grant rule of its own, so this guard is the only one between an admitted principal and a
//! replay or a prune.

use std::sync::Arc;

use async_trait::async_trait;

use mindcore_base::ids::SpaceId;
use mindcore_sqlite::TenantAuthorities;
use mindcore_sqlite::TransactionGuard;
use spoke_operations::{
    HistoryPort, HistoryPruneResult, HistoryRevisionDiff, HistoryRevisionList, SpokeResult,
};
use spoke_schemas::{Principal, RevisionSnapshot, Scope};

use crate::spoke::served_knowledge::{authorize_knowledge, refuse, storage_unavailable};
use crate::spoke::{KNOWLEDGE_READ, KNOWLEDGE_WRITE};

/// The served history face's port: the caller's own live grant, then the wrapped port.
///
/// The wrapped port is the history port the face serves (`RoutedKnowledgeStore` today); it keeps
/// no grant rule of its own, so a face that installs it directly skips this guard, and no face
/// does. The grant is read on the tenant's pool — the tenant the caller's `Principal` names — and
/// the wrapped call runs on the store's next one: the recorded window of `I-000154`, as on the
/// knowledge face.
///
/// The Mind id is the space id, so the request scope's `scope_id` names the space whose grants
/// decide the call.
pub struct MindHistoryPort {
    authorities: Arc<TenantAuthorities>,
    port: Arc<dyn HistoryPort + Send + Sync>,
}

impl MindHistoryPort {
    pub fn new(
        authorities: Arc<TenantAuthorities>,
        port: Arc<dyn HistoryPort + Send + Sync>,
    ) -> Self {
        Self { authorities, port }
    }

    /// Everything before the wrapped port: the tenant the principal names, then the caller's own
    /// live grant covering every named capability in the space the request scope names.
    async fn authorize(
        &self,
        principal: &Principal,
        scope: &Scope,
        capabilities: &[&str],
    ) -> SpokeResult<()> {
        let Some(tenant) = mindcore_sqlite::principal_tenant(principal) else {
            return refuse();
        };
        let selected = match self.authorities.for_tenant(tenant).await {
            SpokeResult::Ok(db) => db,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let space = SpaceId::new(scope.scope_id.as_str());
        let mut lease = match selected.connection.acquire().await {
            Ok(lease) => lease,
            Err(_) => return storage_unavailable(),
        };
        let mut tx = match TransactionGuard::begin(&mut lease, "BEGIN").await {
            Ok(tx) => tx,
            Err(_) => return storage_unavailable(),
        };
        match authorize_knowledge(
            &mut tx,
            crate::spoke::principal_id(principal),
            &space,
            capabilities,
        )
        .await
        {
            SpokeResult::Ok(()) => match tx.commit().await {
                Ok(()) => SpokeResult::Ok(()),
                Err(_) => storage_unavailable(),
            },
            SpokeResult::Reject(reject) => {
                let _ = tx.rollback().await;
                SpokeResult::Reject(reject)
            }
        }
    }
}

#[async_trait]
impl HistoryPort for MindHistoryPort {
    async fn get_history_snapshot(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        revision: u64,
    ) -> SpokeResult<RevisionSnapshot> {
        match self.authorize(principal, scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.port
            .get_history_snapshot(principal, scope, entity_kind, entity_id, revision)
            .await
    }

    async fn prune_history(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        keep: u64,
    ) -> SpokeResult<HistoryPruneResult> {
        match self
            .authorize(principal, scope, &[KNOWLEDGE_WRITE, KNOWLEDGE_READ])
            .await
        {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.port
            .prune_history(principal, scope, entity_kind, entity_id, keep)
            .await
    }

    async fn list_history_revisions(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        limit: u64,
        cursor: Option<&str>,
    ) -> SpokeResult<HistoryRevisionList> {
        match self.authorize(principal, scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.port
            .list_history_revisions(principal, scope, entity_kind, entity_id, limit, cursor)
            .await
    }

    async fn diff_history_revisions(
        &self,
        principal: &Principal,
        scope: &Scope,
        entity_kind: &str,
        entity_id: &str,
        from_revision: u64,
        to_revision: u64,
    ) -> SpokeResult<HistoryRevisionDiff> {
        match self.authorize(principal, scope, &[KNOWLEDGE_READ]).await {
            SpokeResult::Ok(()) => {}
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
        self.port
            .diff_history_revisions(
                principal,
                scope,
                entity_kind,
                entity_id,
                from_revision,
                to_revision,
            )
            .await
    }
}
