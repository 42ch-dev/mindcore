//! The explicit rebuild: drop the named derived set, replay every head from its root
//! (`projection-engine.md` §5.3, invariant 8).
//!
//! This is the repair a `desync` names (§2.2) and the operator's answer to a projection it no
//! longer trusts. It is reachable only from an explicit caller — the daemon's `rebuild`
//! subcommand and the tests below — and never from a read: no read path calls this module, so
//! serving never drops a projection it could have caught up.
//!
//! The drop is by name ([`projection::drop_derived`]), so an authoritative table is unreachable
//! even by mistake; the replay is [`catch_up_collection_walk`] over the store's own collection
//! inventory, so every head has no cursor left to fence against and is adopted from its root.
//! Because the drop takes the cursors with it, a rebuild also clears the `desync` window: the
//! refusal is a cursor-only state, and a rebuild has none left to refuse. The replay runs without
//! the walk's refresh because the per-document evidence pass below and the gap-aware discharge own
//! the refresh obligations.

use std::collections::BTreeSet;

use crate::knowledge::store::GitDocumentStore;
use mindcore_sqlite::projection;
use mindcore_sqlite::ConnectionHandle;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

use super::catchup::{catch_up_collection_walk, CatchUpOutcome, CollectionOutcome};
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
/// collection-scope walk explicit recovery runs (§4.1, §5.2), so a rebuilt row is the row the
/// walk would have written at the active compiler version — invariant 1's "a function of the
/// chain" is what makes the two agree.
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
pub async fn rebuild(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
) -> SpokeResult<RebuildOutcome> {
    let dropped = match projection::drop_derived(connection).await {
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
    let retained = match evidence::retained(store).await {
        SpokeResult::Ok(retained) => retained,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut replayed = Vec::with_capacity(collections.len());
    let mut unclassifiable = Vec::new();
    // Every document whose evidence pass reported a gap, by document. This is what decides a
    // pending target's discharge, because a refresh reaches a target's **sources** through it.
    let mut gapped: BTreeSet<(String, String)> = BTreeSet::new();
    // Every document the replay advanced, at the version the replay recorded.
    let mut advanced: Vec<(String, String, u64)> = Vec::new();
    for collection in &collections {
        match catch_up_collection_walk(connection, store, collection).await {
            SpokeResult::Ok(outcome) => {
                for (document, answer) in &outcome.documents {
                    if let CatchUpOutcome::Applied { advanced: moved } = answer {
                        advanced.extend(moved.iter().map(|(document, version)| {
                            (
                                document.collection.clone(),
                                document.entry_id.clone(),
                                *version,
                            )
                        }));
                    }
                    match evidence::rebuild(connection, store, document, &retained).await {
                        SpokeResult::Ok(rebuilt) => {
                            if !rebuilt.unclassifiable.is_empty() {
                                gapped.insert((
                                    document.collection.clone(),
                                    document.entry_id.clone(),
                                ));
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
    // A target's debt is discharged when **every source bound to it** classified cleanly, not when
    // the target itself did. The two differ whenever a source's anchor is the thing that could not
    // be classified: the target's own pass is clean, the refresh of that source is not, and
    // clearing the target's row would then leave the source's gap with nothing protecting it —
    // the next read would find the target `Current` and never retry.
    let sources_of = match evidence::inbound_index(connection, store, &retained).await {
        SpokeResult::Ok(index) => index,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let discharged: Vec<(String, String, u64)> = advanced
        .into_iter()
        .filter(|(collection, entry_id, _)| {
            sources_of
                .iter()
                .filter(|row| {
                    row.target_collection == *collection && row.target_entry_id == *entry_id
                })
                .all(|row| {
                    !gapped.contains(&(row.source_collection.clone(), row.source_entry_id.clone()))
                })
        })
        .collect();
    match projection::clear_refreshes(connection, &discharged).await {
        SpokeResult::Ok(()) => {}
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    }
    SpokeResult::Ok(RebuildOutcome {
        dropped,
        collections: replayed,
        unclassifiable,
    })
}
