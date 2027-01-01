//! SQLite (SQLx) backend implementing the mindcore-base storage traits over one local database file.

mod connection;
mod executor;
mod knowledge;
mod open_lock;
#[cfg(test)]
mod ownership_teardown_tests;
mod repository;
mod schema;
mod store;

pub mod batch;
pub mod cognition;
pub mod derived_views;
pub mod entry;
pub mod ingest;
pub mod minds;
pub mod projection;
pub mod retrieval;
pub mod tenants;
pub mod vectors;

pub use connection::{
    AccessMode, ConnectionHandle, ConnectionLease, FenceTerminal, StoreError, TransactionGuard,
};
#[doc(hidden)]
pub use executor::{LocalExecutor, LOCAL_EXECUTOR_POLL_QUANTUM};
pub use tenants::{
    directory_leaf, is_tenant_token, regular_file_leaf, storage_identity, storage_leaf, LeafClaim,
    OwnedLeafClaim, StorageIdentity, TenantAuthorities, TenantDb,
};

pub use knowledge::{
    admitted_collections_in, append_cognition, bind_caller, bound_caller, bound_tenant,
    candidate_versions_in, candidate_versions_in_container, disclosed_entries_in,
    disclosed_head_in, document_count_in, document_in_transaction, history_document_admitted_in,
    knowledge_entry_page, knowledge_history_chain, knowledge_list_retired, knowledge_pin,
    knowledge_release, list_entries_in, list_entries_page_internal, load_retirement_entry,
    principal_tenant, prune_entry_history, read_carrier_header, read_entry, read_entry_at_revision,
    retirement_successors_of, revoke_entry_in, served, supersede_entry_in,
    validate_admission_scope, write_entry, CarrierHeader, InternalKnowledgePage,
    KnowledgeEntryLifecycle, KnowledgeEntryPage, KnowledgeHistoryChain, KnowledgeHistoryChainQuery,
    KnowledgeHistoryNode, KnowledgePageQuery, KnowledgePin, KnowledgePinQuery, KnowledgeRelease,
    KnowledgeReleaseQuery, KnowledgeRetiredEntry, KnowledgeRetiredPage, KnowledgeRetiredPageQuery,
    NoGuard, PruneReport, RoutedKnowledgeStore, ScopedKnowledgePortInTx, ScopedKnowledgeStore,
    ScopedPutGuard, CALLER_MEMBER, CALLER_NAMESPACE, DOCUMENT_ENTRY_TYPE, DOCUMENT_IN_TRANSACTION,
    DOCUMENT_NAMESPACE_RESERVED, DOCUMENT_PREFIX, PRINCIPAL_NAMESPACE, SERVED_KNOWLEDGE_LIST_LIMIT,
    SESSION_MEMBER, TENANT_MEMBER,
};
// Transaction I2's metadata row, between the receipt transaction and the knowledge module: the
// gate's step 8 fills the same row, so the write is shared rather than duplicated.
#[cfg(any(test, feature = "test-gates"))]
pub use knowledge::fail_document_metadata_write_for;
#[doc(hidden)]
pub use knowledge::write_document_metadata_row_in;
pub use repository::{
    decodable_grants, MemoryExportRow, MemoryImportRow, MemoryReceiptSummary, RetentionStats,
    SqliteMemoryRepository, SqliteRepositoryError,
};
pub use schema::{SchemaRefusal, SchemaRefusalKind};
pub use store::{MindStore, OpenMode};
