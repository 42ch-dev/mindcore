//! The explicit rebuild: drop the named derived set, replay every head from its root
//! (`projection-engine.md` §5.3, invariant 8).
//!
//! This is the repair a `desync` names (§2.2) and the operator's answer to a projection it no
//! longer trusts. It is reachable only from an explicit caller — the daemon's `rebuild`
//! subcommand and the tests below — and never from a read: no read path calls this module, so
//! serving never drops a projection it could have caught up.
//!
//! The drop is by name ([`projection::drop_derived`]), so an authoritative table is unreachable
//! even by mistake; the replay is [`catch_up_collection`] over the store's own collection
//! inventory, so every head has no cursor left to fence against and is adopted from its root.
//! Because the drop takes the cursors with it, a rebuild also clears the `desync` window: the
//! refusal is a cursor-only state, and a rebuild has none left to refuse.

use mindcore_knowledge::store::GitDocumentStore;
use mindcore_sqlite::projection;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::SqlitePool;

use super::catchup::{catch_up_collection, CatchUpOutcome, CollectionOutcome};
use super::evidence;

/// What one rebuild did: the derived tables it emptied and what each collection's replay
/// answered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RebuildOutcome {
    /// The names this database held and the rebuild emptied, in `DERIVED_SET` order.
    pub dropped: Vec<String>,
    /// One entry per collection the store's inventory named, in collection order.
    pub collections: Vec<CollectionOutcome>,
    /// The anchors the evidence pass could not classify — owner kind, identity, section and
    /// cited version — reported, never silently dropped (D25). Empty once every legal anchor has
    /// been classified once; a non-empty list means an anchor cites a version the document's
    /// history does not carry, and the names are what an operator works from.
    pub unclassifiable: Vec<evidence::Unclassifiable>,
}

/// Drop the derived set by name, then replay every head from its root (§5.3).
///
/// The store's collection inventory is read after the drop, and the replay is the same
/// collection-scope invocation a search runs (§4.1, §5.2), so a rebuilt row is the row the walk
/// would have written at the active compiler version — invariant 1's "a function of the chain"
/// is what makes the two agree.
///
/// The replay restores only the projection's half of the dropped set: `finding_evidence` is
/// dropped with the rest, its `cited_*` shapes with it, so the walk alone leaves every document
/// findingless and nothing a later refresh reads. The evidence pass that follows recomputes each
/// document's findings from the owners' own rows and the targets' replayed chains
/// (`evidence::rebuild`), which is what puts the derived set back and rejoins every surviving
/// review decision. A refusal there propagates: half a rebuilt authority is not an answer, and
/// the drop-and-replay is repeatable.
///
/// The replay advances every cursor through the same transactions any other step uses, so it
/// records the same refresh obligations. They are discharged here — the rebuild classifies every
/// document itself, which is exactly what a refresh would have done — and a refusal leaves them
/// for the next access, which is the same recovery every other path gets.
pub async fn rebuild(pool: &SqlitePool, store: &GitDocumentStore) -> SpokeResult<RebuildOutcome> {
    let dropped = match projection::drop_derived(pool).await {
        SpokeResult::Ok(dropped) => dropped,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let collections = match store.collections() {
        Ok(collections) => collections,
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the collection inventory could not be listed: {error}"),
                None,
            )
        }
    };
    let retained = match evidence::retained(store) {
        SpokeResult::Ok(retained) => retained,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut replayed = Vec::with_capacity(collections.len());
    let mut unclassifiable = Vec::new();
    // The documents whose classification came back complete. A document that reported a gap is
    // not one of them: its evidence pass did not finish the job a refresh would have done, so the
    // obligation the replay recorded for it is still owed.
    let mut discharged: Vec<(String, String, u64)> = Vec::new();
    for collection in &collections {
        match catch_up_collection(pool, store, collection).await {
            SpokeResult::Ok(outcome) => {
                for (document, answer) in &outcome.documents {
                    match evidence::rebuild(pool, store, document, &retained).await {
                        SpokeResult::Ok(rebuilt) => {
                            if rebuilt.unclassifiable.is_empty() {
                                if let CatchUpOutcome::Applied { advanced } = answer {
                                    discharged.extend(advanced.iter().map(
                                        |(document, version)| {
                                            (
                                                document.collection.clone(),
                                                document.entry_id.clone(),
                                                *version,
                                            )
                                        },
                                    ));
                                }
                            }
                            unclassifiable.extend(rebuilt.unclassifiable);
                        }
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                }
                replayed.push(outcome);
            }
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    // Only what classified completely is discharged, and at the exact version the replay recorded:
    // a document that reported a gap keeps its row for the next access, exactly as a refresh that
    // reported one does.
    match projection::clear_refreshes(pool, &discharged).await {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    SpokeResult::Ok(RebuildOutcome {
        dropped,
        collections: replayed,
        unclassifiable,
    })
}
