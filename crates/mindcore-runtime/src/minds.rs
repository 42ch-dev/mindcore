//! The library entry points `create`, `list`, `get`, `save_profile` and `profile`: one operation
//! each and the record types the answers and requests carry. The entry points own no
//! transaction — `MindStore::create_mind` opens and commits the one `create` writes in, and
//! `save_profile` opens and commits the one profile write after its live `admin` admission; the
//! reads join the registry under the caller's live grants.

pub use mindcore_sqlite::minds::{CreateMind, Mind, MindProfile, MindStatus, ProfileInput};

use crate::spoke::MemoryAdapter;
use mindcore_base::boundary::CallerId;
use mindcore_base::ids::MindId;
use mindcore_spi::SpiError;
use mindcore_sqlite::{MindStore, TransactionGuard};
use spoke_operations::SpokeResult;

use crate::mind::{principal, retryable_internal, uncertain};

/// Write a Mind in one immediate-write transaction: the space, the cognition carrier, the
/// registry row and the owner's default grant. A refusal leaves no row.
pub async fn create(store: &MindStore, request: &CreateMind) -> SpokeResult<Mind> {
    if store.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
        return crate::spoke::reject::read_only_secondary();
    }
    store.create_mind(request).await
}

/// Every Mind whose space `caller` holds a live grant in, in `id` order.
pub async fn list(store: &MindStore, caller: &CallerId) -> SpokeResult<Vec<Mind>> {
    store.list_minds(caller).await
}

/// One Mind `caller` may see; `NotFound` for any other id.
pub async fn get(store: &MindStore, caller: &CallerId, id: &MindId) -> SpokeResult<Mind> {
    store.get_mind(caller, id).await
}

/// Save `id`'s definition once, in one immediate-write transaction, under `caller`'s space-wide
/// live `admin` grant, and provision the one primary Subject the production contract binds to it.
/// The same content replays the stored definition; other content answers `IDEMPOTENCY_CONFLICT`
/// and rewrites nothing. A first save observes the Mind's freeze state (`SPACE_FROZEN`) and never
/// adopts a Subject another binding already registered under the derived id. A Mind the caller
/// cannot see is the registry's `NotFound`.
pub async fn save_profile(
    store: &MindStore,
    caller: &CallerId,
    id: &MindId,
    input: &ProfileInput,
) -> SpokeResult<MindProfile> {
    if store.access_mode() != mindcore_sqlite::AccessMode::ReadWrite {
        return crate::spoke::reject::read_only_secondary();
    }
    // The registry read is the visibility check: an unknown or invisible Mind stays `NotFound`
    // while a visible one without admin stays the grant refusal below.
    if let SpokeResult::Reject(reject) = get(store, caller, id).await {
        return SpokeResult::Reject(reject);
    }
    let mut lease = match store.connection().acquire().await {
        Ok(lease) => lease,
        Err(_) => return retryable_internal("mind storage is unavailable"),
    };
    let mut transaction = match TransactionGuard::begin(&mut lease, "BEGIN IMMEDIATE").await {
        Ok(transaction) => transaction,
        Err(_) => return retryable_internal("mind storage is unavailable"),
    };
    if let Err(error) = MemoryAdapter::new(false)
        .require_space_grants(
            &mut transaction,
            &principal(caller),
            id.as_str(),
            &["admin"],
        )
        .await
    {
        let _ = transaction.rollback().await;
        return match error {
            SpiError::Settlement(reject) => SpokeResult::Reject(reject),
            other => retryable_internal(format!("the profile admission failed: {other}")),
        };
    }
    let saved = match mindcore_sqlite::minds::save_profile(&mut transaction, id, input).await {
        SpokeResult::Ok(profile) => profile,
        SpokeResult::Reject(reject) => {
            let _ = transaction.rollback().await;
            return SpokeResult::Reject(reject);
        }
    };
    match transaction.commit().await {
        Ok(()) => SpokeResult::Ok(saved),
        Err(error) => uncertain(format!(
            "the profile save committed an unknown outcome: {error}"
        )),
    }
}

/// `id`'s saved definition, or `None` while its setup is unfinished. The registry read is the
/// visibility check, so a caller without a live grant in the Mind's space reads nothing.
pub async fn profile(
    store: &MindStore,
    caller: &CallerId,
    id: &MindId,
) -> SpokeResult<Option<MindProfile>> {
    if let SpokeResult::Reject(reject) = get(store, caller, id).await {
        return SpokeResult::Reject(reject);
    }
    let mut lease = match store.connection().acquire().await {
        Ok(lease) => lease,
        Err(_) => return retryable_internal("mind storage is unavailable"),
    };
    mindcore_sqlite::minds::read_profile(&mut *lease, id).await
}
