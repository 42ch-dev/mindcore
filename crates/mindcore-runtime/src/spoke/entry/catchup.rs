//! The read discipline's catch-up seam: bring one named document's projection to its head.
//!
//! `projection-engine.md` §3.1–§3.4, §5.1. [`planner`] classifies the cursor against the chain
//! and names the steps; this module drives them. Every store read and every compile happens
//! before the step that needs it is applied, and each step is one
//! [`projection::replace_document`] transaction, so no file-store call is ever issued while the
//! tenant's one owned connection is held (§5.4, compass D19).
//!
//! A cursor naming another compiler version is rebuilt at its own cursor before any step runs
//! (§3.2, compass D13): the rebuild is the walk's precondition, not its first step, so no step is
//! ever applied on top of a foreign compiler's rows.
//!
//! The seam opens no repository of its own (compass D11): its caller resolves the tenant's warmed
//! store through `TenantRepos` once it knows a head exists, so a document with no head is
//! never the reason a leaf is created. And [`catch_up`] itself calls no derived plan (compass
//! D16): [`CatchUpOutcome`] is the whole answer, and `Applied` carries every `(document, version)`
//! the walk moved, which is the list the derived refresh hangs off.
//!
//! [`catch_up_collection`] is the collection-scope invocation of §4.1 and §5.2: it enumerates the
//! collection's head refs once, drives one [`catch_up`] per head, so a head published before any
//! cursor row existed is adopted by a replay from its root, and then refreshes the derived
//! evidence for everything the walk advanced, discharging `projection_refresh_pending`. The
//! enumeration is counted separately from the replay it triggers (AC5): the count is the discovery
//! cost a later measurement reports, and no instrumentation is needed to recover it.

use std::collections::BTreeMap;

use crate::knowledge::projection::{self as planner, Cursor as ClassifiedCursor, Plan, Step};
use crate::knowledge::store::GitDocumentStore;
#[cfg(test)]
use crate::knowledge::CanonicalCompiler;
use crate::knowledge::VERSION;
#[cfg(test)]
use mindcore_spi::knowledge::Compiler;
use mindcore_spi::knowledge::{
    ChangeEntry, Compilation, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError,
};
use mindcore_spi::HostServices;
use mindcore_sqlite::projection::{
    self, CursorFence, DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow, SectionRow,
};
use mindcore_sqlite::ConnectionHandle;
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

/// What one catch-up did with one document, for its caller and the derived refresh (compass D16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatchUpOutcome {
    /// No write: the cursor already names the head at the active compiler version, or the document
    /// exists at neither side.
    Current,
    /// Every step the walk committed, oldest first, naming each `(document, version)` it moved.
    Applied { advanced: Vec<(DocumentRef, u64)> },
    /// The document's rows were replaced at its own cursor because the cursor named another
    /// compiler version (§3.2). No version advanced, so this is not a step and appears in no
    /// `advanced` list: the derived plan has nothing new to read.
    Rebuilt,
    /// The head version's index rows were rewritten; no version advanced (§3.4).
    Reindexed,
    /// The cursor names work the head's chain does not contain (§2.2). Nothing was written: the
    /// cursor row and every derived row stay exactly as they were, and repair is the explicit
    /// rebuild in §5.3.
    Desync {
        cursor_commit: String,
        head_commit: Option<String>,
    },
}

/// The walk over a bare host, for the crate's own tests: the compiler runs where it is submitted.
#[cfg(test)]
async fn catch_up_bare(
    connection: &ConnectionHandle,
    store: &dyn DocumentStore,
    document: &DocumentRef,
) -> SpokeResult<CatchUpOutcome> {
    catch_up(
        connection,
        store,
        &HostServices::single_threaded(),
        document,
    )
    .await
}

/// How many times one invocation re-reads the chain and the cursor before it gives up.
///
/// Four passes carry the legitimate reasons to re-plan — a lost fence (§2.1), a competing writer's
/// rebuild back onto a foreign compiler (§3.2), a step or reindex racing the same writer, and the
/// reclassification a decision-point read can demand — and the bound is reachable with **zero**
/// lost fences: a competitor that writes inside every pass's decision window makes every pass
/// reclassify, and the fourth exhausted pass ends the invocation. That answer is the §2.1 provider
/// failure with its marker, because a persistent competing writer is what the tenant's
/// single-connection authority (`tenants.rs`) admits only from a second process.
const PASSES: u8 = 4;

/// Ensure one document is projected to its head.
///
/// `connection` is the tenant's authority connection and `store` the tenant's document store, both resolved by
/// the caller from one tenant selection. The answer is the walk's outcome; a `Desync` is not a
/// storage failure — it is the corruption §2.2 refuses, and the caller decides what serving means
/// for a document whose projection disagrees with its head.
pub async fn catch_up(
    connection: &ConnectionHandle,
    store: &dyn DocumentStore,
    services: &HostServices,
    document: &DocumentRef,
) -> SpokeResult<CatchUpOutcome> {
    let mut advanced = Vec::new();
    // Three facts, not one pass budget. `rebuilt` records that this call replaced the rows once —
    // it is the outcome's and the "made progress" evidence; `rebuilt_at` is the cursor triple this
    // call replaced, so a later mismatch can tell a competing writer's rebuild-back from a store
    // that never moved; `losses` is §2.1's one retry. See [`PASSES`] for the outer bound.
    let mut rebuilt = false;
    let mut rebuilt_at: Option<(u64, String)> = None;
    let mut losses = 0u8;
    for _ in 0..PASSES {
        // One chain read per pass, outside any transaction: the classification and the walk share
        // it (§2.2), and a re-plan must classify against the winner's history, not a stale one.
        let chain = match chain_of(store, document).await {
            SpokeResult::Ok(chain) => chain,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let stored =
            match projection::read_cursor(connection, &document.collection, &document.entry_id)
                .await
            {
                SpokeResult::Ok(stored) => stored,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        // The race window this pass drives: the cursor is read, nothing of this pass is written yet,
        // so a competing writer's apply — a step, a reindex or a rebuild back onto an older
        // compiler — lands here and is what the rest of the pass re-plans against.
        #[cfg(test)]
        step_seam::interleave(connection).await;
        let classified = planner::plan(stored.as_ref().map(classified_cursor).as_ref(), &chain);
        // §3.2 (compass D13): a compiler mismatch is the walk's precondition, not its first step.
        // The cursor's own version's blob is compiled outside any transaction and its rows are
        // replaced through the §2.1 fence as `(same version, same commit, new compiler)`; the walk
        // runs only once the cursor reads the active compiler version. A refusal is never rebuilt —
        // §2.2's desync rewrites nothing.
        if let Some(cursor) = stored.as_ref() {
            if cursor.compiler != VERSION && !matches!(classified, Plan::Refused { .. }) {
                // The rebuild decides on the cursor as it reads *now*, not on the pass-start
                // snapshot: the seam window above is exactly where a competing writer lands, and
                // a stale decision here would either rebuild on a foreign stamp or refuse a
                // document another writer has moved.
                let unchanged = match decided_on(connection, document, cursor).await {
                    SpokeResult::Ok(unchanged) => unchanged,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if !unchanged {
                    continue;
                }
                // A cursor still naming the compiler this call replaced, at the very version and
                // commit it replaced, has not moved: the rebuild committed and the row is back on
                // a foreign compiler, which is storage out of step with itself. A cursor that did
                // move belongs to a competing writer — an older build rebuilding the document back
                // is a legitimate write through the same fence (§2.1) — and is reclassified like
                // any other race, not refused.
                if rebuilt_at.as_ref() == Some(&(cursor.version, cursor.commit.clone())) {
                    return provider_failed(
                        document,
                        format!(
                            "still names compiler {} at {} after this call rebuilt it",
                            cursor.compiler, cursor.commit,
                        ),
                    );
                }
                match rebuild(connection, store, services, document, cursor).await {
                    SpokeResult::Ok(true) => {
                        rebuilt = true;
                        rebuilt_at = Some((cursor.version, cursor.commit.clone()));
                        continue;
                    }
                    // The fence was lost or the history moved: the cursor still names the old
                    // compiler, so the next pass rebuilds again rather than walking on a foreign
                    // stamp. `retry` keeps that bounded to the one re-plan §2.1 grants.
                    SpokeResult::Ok(false) => {
                        if !retry(&mut losses) {
                            return lost_twice(document);
                        }
                        continue;
                    }
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
        }
        match classified {
            Plan::None => {
                // Answering current is a decision too, and it makes no write whose fence could
                // speak for the snapshot: decide on the cursor as it reads now, and let a
                // competitor's move reclassify rather than answer for a document it moved.
                let unchanged = match stored.as_ref() {
                    // No cursor at either read: the document exists at neither side, so there is
                    // nothing a competitor could have moved under this pass.
                    None => true,
                    Some(cursor) => match decided_on(connection, document, cursor).await {
                        SpokeResult::Ok(unchanged) => unchanged,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    },
                };
                if !unchanged {
                    continue;
                }
                return SpokeResult::Ok(match (advanced.is_empty(), rebuilt) {
                    (true, true) => CatchUpOutcome::Rebuilt,
                    (true, false) => CatchUpOutcome::Current,
                    (false, _) => CatchUpOutcome::Applied { advanced },
                });
            }
            Plan::Refused {
                cursor_commit,
                head_commit,
            } => {
                // A refusal rewrites nothing: the walk stops before any step is compiled (§2.2).
                return SpokeResult::Ok(CatchUpOutcome::Desync {
                    cursor_commit,
                    head_commit,
                });
            }
            Plan::Reindex { version, commit } => {
                let rows =
                    match reindex_rows(connection, store, services, document, version, &commit)
                        .await
                    {
                        SpokeResult::Ok(Some(rows)) => rows,
                        SpokeResult::Ok(None) => {
                            if !retry(&mut losses) {
                                return lost_twice(document);
                            }
                            continue;
                        }
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                let mut rows = rows;
                if rows.vectors.is_empty() {
                    match projection::read_document(
                        connection,
                        &document.collection,
                        &document.entry_id,
                    )
                    .await
                    {
                        SpokeResult::Ok(Some(stored)) => {
                            let live: std::collections::BTreeSet<&str> = rows
                                .sections
                                .iter()
                                .map(|section| section.section_id.as_str())
                                .collect();
                            rows.vectors = stored
                                .vectors
                                .into_iter()
                                .filter(|vector| live.contains(vector.section_id.as_str()))
                                .collect();
                        }
                        SpokeResult::Ok(None) => {}
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    }
                }
                let predecessor = stored.as_ref().map(|cursor| cursor.fence());
                let held = match projection::replace_index(connection, predecessor.as_ref(), &rows)
                    .await
                {
                    SpokeResult::Ok(held) => held,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if !held {
                    if !retry(&mut losses) {
                        return lost_twice(document);
                    }
                    continue;
                }
                return SpokeResult::Ok(if advanced.is_empty() {
                    CatchUpOutcome::Reindexed
                } else {
                    CatchUpOutcome::Applied { advanced }
                });
            }
            Plan::Steps(steps) => {
                let mut predecessor = stored.as_ref().map(|cursor| cursor.fence());
                let mut lost = false;
                for step in &steps {
                    let rows = match step_rows(store, services, document, step).await {
                        SpokeResult::Ok(Some(rows)) => rows,
                        // The history moved under the read: none of it is applied, and the plan
                        // is re-run against the chain as it now stands.
                        SpokeResult::Ok(None) => {
                            lost = true;
                            break;
                        }
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    let held = match projection::replace_document_preserving_vectors(
                        connection,
                        predecessor.as_ref(),
                        &rows,
                    )
                    .await
                    {
                        SpokeResult::Ok(held) => held,
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    if !held {
                        lost = true;
                        break;
                    }
                    advanced.push((document.clone(), step.version));
                    // The next step's fence is the cursor this one just wrote, so a walk applies
                    // its steps in order against no other writer's progress.
                    predecessor = Some(CursorFence {
                        version: step.version,
                        commit: step.commit.clone(),
                        compiler: VERSION.to_owned(),
                    });
                }
                if lost {
                    if !retry(&mut losses) {
                        return lost_twice(document);
                    }
                    continue;
                }
                return SpokeResult::Ok(if advanced.is_empty() {
                    CatchUpOutcome::Current
                } else {
                    CatchUpOutcome::Applied { advanced }
                });
            }
        }
    }
    // Every pass was spent re-planning: a competing writer kept the document moving under the walk.
    // The §2.1 answer — the provider failure, marked — rather than a spin or a bare internal error.
    lost_twice(document)
}

/// What one collection-scope invocation did: its discovery cost and what each head's walk
/// answered (§4.1, §5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CollectionOutcome {
    /// Head refs this invocation enumerated — one ref per document (§4.1). This is the discovery
    /// cost, exposed per invocation so it is reported apart from the replay it triggers (AC5).
    pub enumerated: usize,
    /// What each enumerated head's walk answered, in entry-id order.
    pub documents: Vec<(DocumentRef, CatchUpOutcome)>,
}

/// Ensure a whole collection is projected and its derived evidence refreshed: enumerate its head
/// refs once, adopt every head with no cursor, catch up every lagging one, then refresh the
/// derived lineage for everything the walk advanced (§4.1, §5.2).
///
/// The enumeration is the discovery side and the per-document walk is the replay side; the two are
/// counted apart, so a head published before any cursor row existed is found and replayed from its
/// root (§4.1) without the caller instrumenting anything.
///
/// A document published after this enumeration is not lost: the next invocation enumerates it, and
/// a read that names it catches it up directly (§4.2). A `Desync` is carried in `documents` rather
/// than aborting the collection — §2.2 refuses one document, not the invocation — while a storage
/// refusal propagates, because a listing that failed is not an empty collection.
///
/// The refresh discharges every obligation the walk recorded in `projection_refresh_pending`, so
/// explicit recovery never leaves a pending row behind. An anchor the refresh cannot classify
/// refuses with `evidence_unclassifiable`, as a read's refresh does. The explicit rebuild runs
/// [`catch_up_collection_walk`] instead, because it classifies every document itself and owns its
/// own discharge rules.
pub async fn catch_up_collection(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    collection: &str,
) -> SpokeResult<CollectionOutcome> {
    let outcome = match catch_up_collection_walk(connection, store, collection).await {
        SpokeResult::Ok(outcome) => outcome,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    let mut advanced = Vec::new();
    for (_, answer) in &outcome.documents {
        if let CatchUpOutcome::Applied { advanced: moved } = answer {
            advanced.extend(moved.clone());
        }
    }
    match super::evidence::refresh(connection, store, &advanced, |document, version| {
        let connection = connection.clone();
        let document = document.clone();
        async move { super::evidence::projected_shape(&connection, &document, version).await }
    })
    .await
    {
        SpokeResult::Ok(rebuilt) => match super::evidence::unclassifiable(
            rebuilt
                .iter()
                .flat_map(|rebuilt| rebuilt.unclassifiable.iter()),
        ) {
            Some(reject) => SpokeResult::Reject(reject),
            None => SpokeResult::Ok(outcome),
        },
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The walk half of [`catch_up_collection`], without the derived refresh: enumerate the
/// collection's head refs once, adopt every head with no cursor, and catch up every lagging one
/// (§4.1). The explicit rebuild calls this because its per-document evidence pass and its
/// gap-aware discharge own the refresh obligations.
pub(crate) async fn catch_up_collection_walk(
    connection: &ConnectionHandle,
    store: &GitDocumentStore,
    collection: &str,
) -> SpokeResult<CollectionOutcome> {
    let name = collection.to_owned();
    let heads = match super::git_job(store, move |store| store.heads(&name)).await {
        Ok(Ok(heads)) => heads,
        Ok(Err(error)) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the head inventory of {collection} could not be listed: {error}"),
                None,
            );
        }
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let mut documents = Vec::with_capacity(heads.len());
    for head in &heads {
        match catch_up(connection, store, store.services(), &head.document).await {
            SpokeResult::Ok(outcome) => documents.push((head.document.clone(), outcome)),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    }
    SpokeResult::Ok(CollectionOutcome {
        enumerated: heads.len(),
        documents,
    })
}

/// Whether `stored` is still the cursor as it reads *now*: the complete cursor — version, commit,
/// compiler and `index_ready` — compared at the decision point, so no branch of the walk answers
/// or writes for a snapshot a competing writer has already moved. `false` means any field differs,
/// or the row is gone: reclassify against what the store holds now.
///
/// The rebuild and the `Plan::None` answer decide on this read; a step or a reindex needs it not,
/// because its write carries the §2.1 fence, which is the decision.
async fn decided_on(
    connection: &ConnectionHandle,
    document: &DocumentRef,
    stored: &projection::Cursor,
) -> SpokeResult<bool> {
    match projection::read_cursor(connection, &document.collection, &document.entry_id).await {
        SpokeResult::Ok(Some(fresh)) => SpokeResult::Ok(
            fresh.version == stored.version
                && fresh.commit == stored.commit
                && fresh.compiler == stored.compiler
                && fresh.index_ready == stored.index_ready,
        ),
        // The cursor row is gone: a rebuild or an explicit drop landed under this pass. Nothing
        // this pass read still describes the document.
        SpokeResult::Ok(None) => SpokeResult::Ok(false),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The §3.2 rebuild: replace the cursor's own rows at the active compiler version.
///
/// The version and the commit do not move — a rebuild is not a step — so only the compiler field
/// advances, through the same fence as an apply. `false` is a lost fence or a history that moved
/// under the read, which the caller answers by re-planning rather than writing.
async fn rebuild(
    connection: &ConnectionHandle,
    store: &dyn DocumentStore,
    services: &HostServices,
    document: &DocumentRef,
    cursor: &projection::Cursor,
) -> SpokeResult<bool> {
    let at_cursor = Step {
        version: cursor.version,
        commit: cursor.commit.clone(),
    };
    let rows = match step_rows(store, services, document, &at_cursor).await {
        SpokeResult::Ok(Some(rows)) => rows,
        SpokeResult::Ok(None) => return SpokeResult::Ok(false),
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    projection::replace_document_preserving_vectors(connection, Some(&cursor.fence()), &rows).await
}

/// Count one lost fence (§2.1) and answer whether the invocation may re-plan.
///
/// One retry, shared by a lost step, a lost reindex and a lost rebuild: a second loss on one
/// invocation is a competing writer from a second process, which the tenant's single connection
/// (only then two connections) admits, and spinning would not outlast it.
fn retry(losses: &mut u8) -> bool {
    *losses += 1;
    *losses < 2
}

/// The refusal after a second lost fence: the wire answer carries `InternalError` and the marker
/// (§2.1 — the protocol's `SpokeRejectCode` has no provider-failure variant).
fn lost_twice(document: &DocumentRef) -> SpokeResult<CatchUpOutcome> {
    provider_failed(
        document,
        "lost its cursor fence twice to a competing writer".to_owned(),
    )
}

/// The `KnowledgeError::ProviderFailed` shape on the wire: `InternalError` plus the
/// `projection_fence_lost` marker (§2.1 — the protocol's `SpokeRejectCode` has no such variant).
fn provider_failed(document: &DocumentRef, reason: String) -> SpokeResult<CatchUpOutcome> {
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "provider failed: the projection of {}/{} {reason}",
            document.collection, document.entry_id
        ),
        Some(fence_lost()),
    )
}

/// The `details` marker of a lost-fence refusal, so a competing writer is distinguishable from a
/// torn page without parsing the message.
fn fence_lost() -> serde_json::Map<String, serde_json::Value> {
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_owned(),
        serde_json::Value::String("projection_fence_lost".to_owned()),
    );
    details
}

/// One document's chain, oldest first, with "no head" read from exactly one store answer.
async fn chain_of(
    store: &dyn DocumentStore,
    document: &DocumentRef,
) -> SpokeResult<Vec<ChangeEntry>> {
    chain(store.changes(document).await)
}

/// `DocumentStore::changes` answers `KnowledgeError::NotFound` for a document with no head and an
/// empty chain for nothing else (`store/history.rs:268-275`), so exactly that error is "no head"
/// and becomes the empty chain [`planner::classify`] reads. Every other store refusal propagates:
/// a read that failed is not evidence that the document is absent, and classifying one as an
/// empty chain would let a catch-up skip a live document as if it did not exist.
fn chain(read: Result<Vec<ChangeEntry>, KnowledgeError>) -> SpokeResult<Vec<ChangeEntry>> {
    match read {
        Ok(chain) => SpokeResult::Ok(chain),
        Err(KnowledgeError::NotFound(_)) => SpokeResult::Ok(Vec::new()),
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => SpokeResult::Reject(reject),
            None => spoke_reject(
                SpokeRejectCode::InternalError,
                format!("the document chain could not be read: {error}"),
                None,
            ),
        },
    }
}

/// The classification's view of a stored cursor: the compiler stamp is the walk's precondition
/// (§3.2, compass D13), not a classification input, so it stays out of the table.
fn classified_cursor(stored: &projection::Cursor) -> ClassifiedCursor {
    ClassifiedCursor {
        version: stored.version,
        commit: stored.commit.clone(),
        index_ready: stored.index_ready,
    }
}

/// Whether the store's current history still names `step`'s commit at `step`'s version.
///
/// `blob` resolves a version against the head as it stands when the read runs, and the chain the
/// plan classified was read before it: a replacement landing between the two reads would pair an
/// old commit with new bytes and persist content the commit never carried. So the bytes are read
/// first and the history is asked afterwards whether the version still resolves to the commit the
/// plan names — `log` answers the entry the *current* chain holds, and anything but that exact
/// commit (or `NotFound`, a version the current chain does not reach) is a history this walk must
/// not write.
async fn names_the_commit(
    store: &dyn DocumentStore,
    document: &DocumentRef,
    step: &Step,
) -> SpokeResult<bool> {
    let version = DocumentVersion {
        document: document.clone(),
        version: step.version,
    };
    match store.log(&version, &version).await {
        Ok(entries) => SpokeResult::Ok(
            entries.len() == 1
                && entries[0].version == step.version
                && entries[0].commit.0 == step.commit,
        ),
        Err(KnowledgeError::NotFound(_)) => SpokeResult::Ok(false),
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => SpokeResult::Reject(reject),
            None => spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "version {}'s commit could not be confirmed against the chain: {error}",
                    step.version
                ),
                None,
            ),
        },
    }
}

/// One step's derived set: the version's bytes, read, confirmed against the history that carries
/// the step's commit, and compiled — all before the step is applied.
///
/// `None` means the history moved under the read: no rows are built from it, and the caller
/// re-plans against the chain as it now stands.
async fn step_rows(
    store: &dyn DocumentStore,
    services: &HostServices,
    document: &DocumentRef,
    step: &Step,
) -> SpokeResult<Option<ProjectionRows>> {
    let bytes = match store
        .blob(&DocumentVersion {
            document: document.clone(),
            version: step.version,
        })
        .await
    {
        Ok(bytes) => bytes,
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => return SpokeResult::Reject(reject),
            None => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "version {}'s bytes could not be read: {error}",
                        step.version
                    ),
                    None,
                );
            }
        },
    };
    let agrees = match names_the_commit(store, document, step).await {
        SpokeResult::Ok(agrees) => agrees,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if !agrees {
        return SpokeResult::Ok(None);
    }
    // The compiler is pure work over bytes this call already owns: it runs on the host's worker,
    // like every other finite job, and a worker that did not finish keeps its typed refusal.
    let (compilation, bytes) = match super::compile_on_host(services, bytes).await {
        Ok(compiled) => compiled,
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => return SpokeResult::Reject(reject),
            None => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!(
                        "version {}'s bytes could not be compiled: {error}",
                        step.version
                    ),
                    None,
                )
            }
        },
    };
    SpokeResult::Ok(Some(rows(document, step, &bytes, &compilation)))
}

/// The reindex step's rows: the content set the cursor names carried through unchanged, with the
/// index inputs recovered from the head's own bytes (§3.4).
///
/// The compile is the amended §3.4's accepted cost — the metadata card is not persisted as a row —
/// and it is not a licence to re-derive content: the caller writes the two index tables and
/// nothing else. `None` means the history moved under the read, exactly as for a step.
async fn reindex_rows(
    connection: &ConnectionHandle,
    store: &dyn DocumentStore,
    services: &HostServices,
    document: &DocumentRef,
    version: u64,
    commit: &str,
) -> SpokeResult<Option<ProjectionRows>> {
    let step = Step {
        version,
        commit: commit.to_owned(),
    };
    let bytes = match store
        .blob(&DocumentVersion {
            document: document.clone(),
            version,
        })
        .await
    {
        Ok(bytes) => bytes,
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => return SpokeResult::Reject(reject),
            None => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("version {version}'s bytes could not be read: {error}"),
                    None,
                );
            }
        },
    };
    let agrees = match names_the_commit(store, document, &step).await {
        SpokeResult::Ok(agrees) => agrees,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if !agrees {
        return SpokeResult::Ok(None);
    }
    let (compiled, bytes) = match super::compile_on_host(services, bytes).await {
        Ok(compiled) => compiled,
        Err(error) => match error.host_blocking_refusal() {
            Some(reject) => return SpokeResult::Reject(reject),
            None => {
                return spoke_reject(
                    SpokeRejectCode::InternalError,
                    format!("version {version}'s bytes could not be compiled: {error}"),
                    None,
                )
            }
        },
    };
    // Readiness is coverage of the sections the stored step wrote, and the content rows the cursor
    // names are carried through untouched: only the two index tables are rewritten.
    let stored =
        match projection::read_document(connection, &document.collection, &document.entry_id).await
        {
            SpokeResult::Ok(stored) => stored,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
    let Some(stored) = stored else {
        // A cursor whose content rows are gone is a state no rule writes (§6): the drop and the
        // replay share one transaction, so this is storage out of step with itself.
        return spoke_reject(
            SpokeRejectCode::InternalError,
            format!(
                "the projection of {}/{} has a cursor but no content rows",
                document.collection, document.entry_id
            ),
            None,
        );
    };
    let mut rows = rows(document, &step, &bytes, &compiled);
    rows.document = stored.document;
    rows.sections = stored.sections;
    rows.vectors = stored.vectors;
    SpokeResult::Ok(Some(rows))
}

/// The derived set one compiled version produces (§1.1).
///
/// The card names the document's path, title and summary, and a document with no card is named by
/// its id — the same fallback the served read answers with. `vectors` stays empty: an embedding
/// provider is another plan's input, and this one computes none.
fn rows(
    document: &DocumentRef,
    step: &Step,
    bytes: &[u8],
    compiled: &Compilation,
) -> ProjectionRows {
    let card = compiled.metadata.as_ref();
    let path = card
        .map(|card| card.canonical_path.clone())
        .unwrap_or_else(|| document.entry_id.clone());
    let summary = card.map(|card| card.summary.clone()).unwrap_or_default();
    let document_tokens = tokens(&format!("{} {summary}", path));
    ProjectionRows {
        document: DocumentRow {
            collection: document.collection.clone(),
            entry_id: document.entry_id.clone(),
            path: path.clone(),
            version: step.version,
            commit: step.commit.clone(),
            compiler: VERSION.to_owned(),
            span_digest: compiled.digest.clone(),
        },
        sections: compiled
            .sections
            .iter()
            .map(|section| SectionRow {
                section_id: section.id.clone(),
                kind: section.kind.clone(),
                byte_start: section.span.start as u64,
                byte_end: section.span.end as u64,
                title: section.heading.clone(),
                span_digest: section.span_digest.clone(),
                fingerprint: section.fingerprint.clone(),
            })
            .collect(),
        document_index: Some(DocumentIndexRow {
            title: path.clone(),
            summary,
            tokens: document_tokens,
            kind: card.and_then(|card| card.kind.clone()),
            tags: card.map(|card| card.tags.clone()).unwrap_or_default(),
            byte_size: bytes.len() as u64,
        }),
        section_index: compiled
            .sections
            .iter()
            .map(|section| {
                // Sections exist only for bytes that parsed as UTF-8, so the span's text is the
                // section's own text and never a repaired lossy copy.
                let text = String::from_utf8_lossy(&bytes[section.span.clone()]).into_owned();
                let section_tokens = tokens(&text);
                SectionIndexRow {
                    section_id: section.id.clone(),
                    text,
                    tokens: section_tokens,
                }
            })
            .collect(),
        vectors: Vec::new(),
    }
}

/// The token set with positions: one entry per term, its occurrence indexes in ascending order
/// (§1.1, migration `0005`). `BTreeMap` orders the encoding, which is what makes a rebuilt index
/// row byte-identical to the step that first wrote it.
fn tokens(text: &str) -> String {
    let mut positions: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (position, term) in mindcore_base::tokenize::tokenize(text)
        .into_iter()
        .enumerate()
    {
        positions.entry(term).or_default().push(position);
    }
    serde_json::to_string(&positions).expect("a map of terms to positions serialises")
}

/// The seam a driving test uses to hold a catch-up between its cursor read and the plan it
/// classifies, while a competing writer lands a step, a reindex or a rebuild back onto an older
/// compiler.
///
/// One process-wide slot, taken by the pass that fires it, so a test running beside others can
/// never consume another's step. Installing again arms the next pass. Production builds carry
/// nothing at all.
#[cfg(test)]
pub(crate) mod step_seam {
    use mindcore_sqlite::ConnectionHandle;
    use tokio::sync::mpsc;

    pub(crate) type Pair = (
        mpsc::UnboundedSender<&'static str>,
        mpsc::UnboundedReceiver<&'static str>,
    );

    /// One slot per handle binding: parallel tests drive different handles, so a keyed slot cannot
    /// consume another's step. The handle type offers no identity of its own, and the test and the
    /// driver it spawns borrow the same binding, so that reference is the key.
    static SLOTS: std::sync::Mutex<std::collections::BTreeMap<usize, Pair>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());

    fn key(connection: &ConnectionHandle) -> usize {
        std::ptr::from_ref(connection) as usize
    }

    /// Install the test's channels: the handle's next pass suspends after its cursor read.
    pub(crate) fn install(connection: &ConnectionHandle, pair: Pair) {
        SLOTS
            .lock()
            .expect("step seam lock")
            .insert(key(connection), pair);
    }

    /// Suspend the walk until the test answers, if a test installed a seam.
    pub(crate) async fn interleave(connection: &ConnectionHandle) {
        let installed = SLOTS
            .lock()
            .expect("step seam lock")
            .remove(&key(connection));
        let (to_test, mut from_test) = match installed {
            Some(pair) => pair,
            None => return,
        };
        if to_test.send("at_step_seam").is_err() {
            return;
        }
        let _ = from_test.recv().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::store::GitDocumentStore;
    use mindcore_spi::knowledge::StageRequest;
    use mindcore_sqlite::MindStore;
    use sqlx::Connection as _;

    use tempfile::TempDir;

    const COLLECTION: &str = "c1";
    const ENTRY: &str = "spec.a";

    fn document() -> DocumentRef {
        DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: ENTRY.to_owned(),
        }
    }

    /// One canonical document's bytes whose `version`-th section carries `marker`, so the
    /// section and index inputs of every version are distinct.
    fn bytes(marker: &str) -> Vec<u8> {
        format!(
            "---\ncanonical_path: docs/{ENTRY}.md\nsummary: the {marker} revision\n---\n\n\
             # {ENTRY}\n\n## rule {{#rule kind=policy}}\n\nkeep {marker} days.\n"
        )
        .into_bytes()
    }

    async fn store_on(path: &std::path::Path) -> std::sync::Arc<GitDocumentStore> {
        std::sync::Arc::new(GitDocumentStore::init(path).expect("a bare repository"))
    }

    /// The test's own handle on the store, so a test and the driver it spawns borrow one binding
    /// and the seam keyed by that reference reaches this test's pass and no other's.
    async fn connection_on(path: &std::path::Path) -> ConnectionHandle {
        MindStore::open(path)
            .await
            .expect("a migrated store")
            .connection()
    }

    /// The pair's one authority file, inside a tenant root the second participant can open too.
    fn shared_authority(temp: &TempDir) -> std::path::PathBuf {
        let path = temp.path().join("authority/tenants/acme/authority.sqlite3");
        std::fs::create_dir_all(path.parent().expect("the tenant directory"))
            .expect("create the tenant directory");
        path
    }

    /// One authority connection shared between the competing catch-up driver and the test's
    /// interleaved writer (which lands its fenced update while the driver is paused at `step_seam`,
    /// after releasing the lease).
    async fn competing_connection_from(winner: &ConnectionHandle) -> ConnectionHandle {
        winner.clone()
    }

    /// One acquisition for a fixture statement: the durable state a walk leaves is written
    /// directly, and no fixture statement may hold the connection across a walk.
    async fn lease(connection: &ConnectionHandle) -> mindcore_sqlite::ConnectionLease {
        connection.acquire().await.expect("a connection")
    }

    /// Publish every version from `first` through `last`, each one marker further along.
    async fn publish(store: &GitDocumentStore, document: &DocumentRef, first: u64, last: u64) {
        let attempt = store.begin_attempt().await.expect("an attempt");
        for version in first..=last {
            let staged = store
                .stage(StageRequest {
                    document,
                    path: "docs/spec.a.md",
                    bytes: &bytes(&version.to_string()),
                    expected_base: if version == 1 {
                        None
                    } else {
                        Some(version - 1)
                    },
                    attempt: &attempt,
                })
                .await
                .expect("a staged candidate");
            store.publish(&attempt, &staged).await.expect("a head");
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: rejected with {reject:?}"),
        }
    }

    fn expect_rejected(
        result: SpokeResult<impl std::fmt::Debug>,
        context: &str,
    ) -> spoke_operations::SpokeReject {
        match result {
            SpokeResult::Ok(value) => panic!("{context}: answered {value:?}"),
            SpokeResult::Reject(reject) => reject,
        }
    }

    /// `NotFound` is the store's "no head" and nothing else is: a failed read is not evidence of
    /// absence, so every other refusal propagates as the storage failure it is.
    #[test]
    fn not_found_is_no_head_and_every_other_store_error_propagates() {
        let absent = expect_ok(
            chain(Err(KnowledgeError::NotFound("c1/spec.a".to_owned()))),
            "not found",
        );
        assert!(absent.is_empty(), "not found is the empty chain");

        for error in [
            KnowledgeError::ProviderFailed("a torn object".to_owned()),
            KnowledgeError::InvalidDocument("unreadable".to_owned()),
            KnowledgeError::ViewStale,
        ] {
            let rejected = expect_rejected(chain(Err(error)), "a store failure");
            assert_eq!(
                rejected.code,
                SpokeRejectCode::InternalError,
                "a store failure is never read as no head"
            );
        }

        let carried = expect_ok(
            chain(Ok(vec![ChangeEntry {
                version: 1,
                commit: mindcore_spi::knowledge::CommitRef("a".to_owned()),
                deleted: false,
            }])),
            "a chain",
        );
        assert_eq!(carried.len(), 1, "a read chain is carried unchanged");
    }

    /// The handle holds one connection per tenant (§3.1): while a step's transaction is open no
    /// other read can take one, which is why the walk issues every store read before the step
    /// that needs it. The guard is asserted, never awaited to a hang.
    #[tokio::test]
    async fn a_step_open_on_the_tenant_connection_leaves_none_for_a_read() {
        let temp = TempDir::with_prefix("catchup-guard").expect("a temporary root");
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;

        let mut step = connection.acquire().await.expect("a step's lease");
        let tx = step
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("a step's transaction");
        assert!(
            connection
                .acquire_with_timeout(std::time::Duration::from_millis(25))
                .await
                .is_err(),
            "the guard: a read issued while a step is open finds no connection"
        );
        tx.rollback().await.expect("the step ends");
        drop(step);

        // The connection returns with the step; acquiring it is the same read the walk issues
        // after a step, and it answers rather than hangs.
        assert!(
            connection.acquire().await.is_ok(),
            "the connection returns when the step ends"
        );
    }

    /// Catching up from a cursor two versions behind leaves the same section and index inputs a
    /// replay from root leaves, and reports exactly the versions it moved.
    #[tokio::test]
    async fn a_two_version_catch_up_matches_a_replay_from_root() {
        let temp = TempDir::with_prefix("catchup-lag").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();

        publish(&store, &document, 1, 1).await;
        let first = connection_on(&temp.path().join("lag.sqlite3")).await;
        let outcome = expect_ok(
            catch_up_bare(&first, store.as_ref(), &document).await,
            "first catch-up",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 1)],
            },
        );

        publish(&store, &document, 2, 3).await;
        first.close().await.expect("close the first lag store");
        let lagged = connection_on(&temp.path().join("lag.sqlite3")).await;
        let outcome = expect_ok(
            catch_up_bare(&lagged, store.as_ref(), &document).await,
            "catch-up",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 2), (document.clone(), 3)],
            },
            "the walk is bounded by the lag: one step per version it moved"
        );
        let incremental = expect_ok(
            read_document(&lagged, &document).await,
            "the lag projection",
        )
        .expect("the document is projected");

        // A replay from root, into a database the walk has never touched, over the same commits.
        let fresh = connection_on(&temp.path().join("replay.sqlite3")).await;
        let outcome = expect_ok(
            catch_up_bare(&fresh, store.as_ref(), &document).await,
            "replay",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![
                    (document.clone(), 1),
                    (document.clone(), 2),
                    (document.clone(), 3)
                ],
            },
        );
        let replayed =
            expect_ok(read_document(&fresh, &document).await, "the replay").expect("projected");

        assert_eq!(incremental, replayed, "the same section and index inputs");
    }

    /// A cursor at the head without its index rows is repaired by rewriting the index rows only.
    ///
    /// The observation is the amended §3.4's: triggers abort any statement that writes
    /// `sections` while the reindex runs, so the test sees which tables were written — final
    /// values cannot tell a rewrite of identical bytes from no write at all.
    #[tokio::test]
    async fn a_reindex_rewrites_only_the_index_rows() {
        let temp = TempDir::with_prefix("catchup-reindex").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "project v1",
        );

        // The durable state a step with an incomplete index row set leaves, under triggers that
        // refuse every write to the content rows the reindex may not touch.
        sqlx::query(
            "UPDATE projection_cursors SET index_ready = 0 WHERE collection = ?1 AND entry_id = ?2",
        )
        .bind(COLLECTION)
        .bind(ENTRY)
        .execute(&mut *lease(&connection).await)
        .await
        .expect("the cursor unreadied");
        sqlx::query("DELETE FROM document_index WHERE collection = ?1 AND entry_id = ?2")
            .bind(COLLECTION)
            .bind(ENTRY)
            .execute(&mut *lease(&connection).await)
            .await
            .expect("the document index dropped");
        sqlx::query("DELETE FROM section_index WHERE collection = ?1 AND entry_id = ?2")
            .bind(COLLECTION)
            .bind(ENTRY)
            .execute(&mut *lease(&connection).await)
            .await
            .expect("the section index dropped");
        // Every content table, every event: a same-bytes rewrite is a write, and only a
        // trigger can see one.
        for (name, event) in [
            ("documents_guard_delete", "BEFORE DELETE ON documents"),
            ("documents_guard_insert", "BEFORE INSERT ON documents"),
            ("documents_guard_update", "BEFORE UPDATE ON documents"),
            ("sections_guard_delete", "BEFORE DELETE ON sections"),
            ("sections_guard_insert", "BEFORE INSERT ON sections"),
            ("sections_guard_update", "BEFORE UPDATE ON sections"),
            ("vectors_guard_delete", "BEFORE DELETE ON vectors"),
            ("vectors_guard_insert", "BEFORE INSERT ON vectors"),
            ("vectors_guard_update", "BEFORE UPDATE ON vectors"),
        ] {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "CREATE TRIGGER {name} {event} BEGIN SELECT RAISE(ABORT, 'a reindex wrote `sections`'); END;"
            )))
            .execute(&mut *lease(&connection).await)
            .await
            .expect("the content-row guard armed");
        }
        let before =
            expect_ok(read_document(&connection, &document).await, "before").expect("projected");

        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "reindex",
        );
        assert_eq!(outcome, CatchUpOutcome::Reindexed);
        let after =
            expect_ok(read_document(&connection, &document).await, "after").expect("projected");

        // The reindex committed under the armed triggers, so no `sections` statement ran.
        assert_eq!(
            before.sections, after.sections,
            "`sections` was never written"
        );
        assert_eq!(
            before.document, after.document,
            "`documents` was never written"
        );
        assert_eq!(before.vectors, after.vectors, "`vectors` was never written");
        let cursor = after.cursor.as_ref().expect("a cursor");
        assert!(cursor.index_ready, "the repair leaves the cursor ready");
        assert_eq!(
            after
                .section_index
                .iter()
                .map(|index| index.section_id.as_str())
                .collect::<Vec<_>>(),
            after
                .sections
                .iter()
                .map(|section| section.section_id.as_str())
                .collect::<Vec<_>>(),
            "the rewritten index covers every stored section"
        );
    }

    /// The chain and the bytes can come from different histories: a replacement landing between
    /// the chain read and the blob read must not be applied under the commit the plan named.
    ///
    /// The scripted store answers `changes` with one history and `log` — the read the pairing
    /// check runs after the bytes are in hand — with another, so an apply here would persist the
    /// old commit under the replacement's bytes. The walk refuses instead, and an agreeing
    /// history still applies.
    #[tokio::test]
    async fn a_history_that_moved_under_a_read_is_never_applied() {
        let temp = TempDir::with_prefix("catchup-pairing").expect("a temporary root");
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();

        // The cursor sits at v1, so the plan is the single step v2 -> a2. The schema stores a
        // commit as 40 hex characters, so the scripted commits are spelled that way.
        let id = |name: &str| format!("{name}{}", "0".repeat(40 - name.len()));
        let commits = [id("a1"), id("a2")];
        let v1 = Step {
            version: 1,
            commit: commits[0].clone(),
        };
        let bytes_v1 = bytes("1");
        let compiled_v1 = CanonicalCompiler
            .compile(&bytes_v1)
            .expect("the canonical compiler never refuses bytes");
        expect_ok(
            projection::replace_document(
                &connection,
                None,
                &rows(&document, &v1, &bytes_v1, &compiled_v1),
            )
            .await,
            "seed v1",
        );

        // The replacement history's bytes and its own commit at v2.
        let foreign = bytes("foreign");
        let mut scripted = Scripted {
            chain: vec![change(1, &commits[0]), change(2, &commits[1])],
            blobs: BTreeMap::from([(1, bytes_v1.clone()), (2, foreign.clone())]),
            resolved: BTreeMap::from([(2, id("b2"))]),
        };

        let rejected = expect_rejected(
            catch_up_bare(&connection, &scripted, &document).await,
            "moved",
        );
        assert_eq!(rejected.code, SpokeRejectCode::InternalError,);
        assert!(
            rejected.message.starts_with("provider failed:"),
            "the wire answer carries the KnowledgeError vocabulary, colon included",
        );
        let stored = expect_ok(
            read_document(&connection, &document).await,
            "after the refusal",
        )
        .expect("v1 is still projected");
        assert_eq!(
            stored.document.version, 1,
            "the stale step was never applied"
        );
        assert_eq!(
            stored.document.commit, commits[0],
            "the old commit kept its own bytes"
        );

        // The agreeing history applies: the pairing check must not over-refuse.
        scripted.resolved.insert(2, commits[1].clone());
        let outcome = expect_ok(
            catch_up_bare(&connection, &scripted, &document).await,
            "agreeing",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 2)],
            },
        );
    }

    /// A driver that loses the fence re-plans against the winner's cursor, and `advanced` names
    /// only the versions it applied itself.
    #[tokio::test]
    async fn a_lost_fence_replans_against_the_winner() {
        let temp = TempDir::with_prefix("catchup-race").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        expect_ok(
            catch_up_bare(&winner, store.as_ref(), &document).await,
            "project v1",
        );
        publish(&store, &document, 2, 3).await;

        // Armed before the join: between the driver's cursor read and its first apply, the
        // winner lands v2.
        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let (resume, resume_rx) = tokio::sync::mpsc::unbounded_channel();
        step_seam::install(&loser, (to_test, resume_rx));

        let (walked, _) = tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
            next_seam(&mut at_seam).await;
            let fence = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                .expect("a cursor")
                .fence();
            apply_version(store.as_ref(), &winner, &document, 2, Some(&fence)).await;
            resume.send("resume").expect("the driver is waiting");
        },);
        let outcome = expect_ok(walked, "the re-planned walk");
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 3)],
            },
            "the loser applies only the version the winner had not reached"
        );
    }

    /// A second fence loss in one invocation answers the provider failure, and the losing driver
    /// writes nothing.
    #[tokio::test]
    async fn a_second_fence_loss_answers_the_provider_failure() {
        let temp = TempDir::with_prefix("catchup-race2").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        expect_ok(
            catch_up_bare(&winner, store.as_ref(), &document).await,
            "project v1",
        );
        publish(&store, &document, 2, 3).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let (resume_one, resume_one_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resume_two, resume_two_rx) = tokio::sync::mpsc::unbounded_channel();
        step_seam::install(&loser, (to_test.clone(), resume_one_rx));

        let (walked, settled) =
            tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
                // First loss: the winner lands v2 while the driver holds v1's cursor.
                next_seam(&mut at_seam).await;
                let fence1 = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                    .expect("a cursor")
                    .fence();
                apply_version(store.as_ref(), &winner, &document, 2, Some(&fence1)).await;
                step_seam::install(&loser, (to_test, resume_two_rx));
                resume_one.send("resume").expect("the driver is waiting");

                // Second loss: the winner lands v3 while the driver replans against v2.
                next_seam(&mut at_seam).await;
                let fence2 = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                    .expect("a cursor")
                    .fence();
                apply_version(store.as_ref(), &winner, &document, 3, Some(&fence2)).await;
                let settled =
                    expect_ok(read_document(&winner, &document).await, "the winner's rows")
                        .expect("projected");
                resume_two.send("resume").expect("the driver is waiting");
                settled
            },);
        let rejected = expect_rejected(walked, "the second loss");
        assert_eq!(rejected.code, SpokeRejectCode::InternalError);
        assert!(
            rejected.message.starts_with("provider failed:"),
            "the wire answer carries the KnowledgeError vocabulary, colon included",
        );
        assert_eq!(
            rejected
                .details
                .as_ref()
                .and_then(|details| details.get("reason")),
            Some(&serde_json::Value::String(
                "projection_fence_lost".to_owned()
            )),
        );
        assert_eq!(
            Some(settled),
            expect_ok(read_document(&winner, &document).await, "after the loss"),
            "the losing driver wrote nothing"
        );
    }

    /// Apply one version's derived rows through the statement layer, the way a competing writer
    /// would: its own chain read, its own compile, one transaction.
    async fn apply_version(
        store: &GitDocumentStore,
        connection: &ConnectionHandle,
        document: &DocumentRef,
        version: u64,
        predecessor: Option<&CursorFence>,
    ) {
        let commit = DocumentStore::changes(store, document)
            .await
            .expect("the chain")
            .into_iter()
            .find(|entry| entry.version == version)
            .map(|entry| entry.commit.0)
            .expect("the version is on the chain");
        let body = bytes(&version.to_string());
        let compiled = CanonicalCompiler
            .compile(&body)
            .expect("the canonical compiler never refuses bytes");
        let step = Step { version, commit };
        expect_ok(
            projection::replace_document(
                connection,
                predecessor,
                &rows(document, &step, &body, &compiled),
            )
            .await,
            "the competing apply",
        );
    }

    fn change(version: u64, commit: &str) -> ChangeEntry {
        ChangeEntry {
            version,
            commit: mindcore_spi::knowledge::CommitRef(commit.to_owned()),
            deleted: false,
        }
    }

    /// A store whose reads are scripted, so a test can hold the chain and the bytes apart.
    ///
    /// The seam reads `changes`, `blob` and `log`; nothing else is named by a catch-up, and every
    /// other method answers the provider failure a fixture cannot produce.
    struct Scripted {
        chain: Vec<ChangeEntry>,
        blobs: BTreeMap<u64, Vec<u8>>,
        /// What `log(version, version)` answers: the commit the *current* history holds.
        resolved: BTreeMap<u64, String>,
    }

    fn unscripted<T>() -> Result<T, KnowledgeError> {
        Err(KnowledgeError::ProviderFailed(
            "this fixture scripts reads only".to_owned(),
        ))
    }

    #[async_trait::async_trait]
    impl DocumentStore for Scripted {
        fn capabilities(&self) -> mindcore_spi::knowledge::StoreCapabilities {
            mindcore_spi::knowledge::StoreCapabilities {
                atomic_multi_publish: true,
            }
        }

        async fn begin_attempt(
            &self,
        ) -> Result<mindcore_spi::knowledge::AttemptCredential, KnowledgeError> {
            unscripted()
        }

        async fn head(
            &self,
            _document: &DocumentRef,
        ) -> Result<Option<mindcore_spi::knowledge::DocumentHead>, KnowledgeError> {
            unscripted()
        }

        async fn blob(&self, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
            self.blobs
                .get(&version.version)
                .cloned()
                .ok_or_else(|| KnowledgeError::NotFound(format!("version {}", version.version)))
        }

        async fn stage(
            &self,
            _request: StageRequest<'_>,
        ) -> Result<mindcore_spi::knowledge::StagedCandidate, KnowledgeError> {
            unscripted()
        }

        async fn publish(
            &self,
            _attempt: &mindcore_spi::knowledge::AttemptCredential,
            _candidate: &mindcore_spi::knowledge::StagedCandidate,
        ) -> Result<DocumentVersion, KnowledgeError> {
            unscripted()
        }

        async fn publish_batch(
            &self,
            _operation_id: &str,
            _attempt: &mindcore_spi::knowledge::AttemptCredential,
            _candidates: &[mindcore_spi::knowledge::StagedCandidate],
            _lineage: Option<&mindcore_spi::knowledge::LineageRecord>,
            _require_atomic: bool,
        ) -> Result<mindcore_spi::knowledge::BatchOutcome, KnowledgeError> {
            unscripted()
        }

        async fn discard(
            &self,
            _attempt: &mindcore_spi::knowledge::AttemptCredential,
        ) -> Result<(), KnowledgeError> {
            unscripted()
        }

        async fn lineage(
            &self,
            _operation_id: &str,
        ) -> Result<Option<mindcore_spi::knowledge::LineageRecord>, KnowledgeError> {
            unscripted()
        }

        async fn write_lineage(
            &self,
            _record: &mindcore_spi::knowledge::LineageRecord,
        ) -> Result<(), KnowledgeError> {
            unscripted()
        }

        async fn changes(
            &self,
            _document: &DocumentRef,
        ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
            Ok(self.chain.clone())
        }

        async fn log(
            &self,
            from: &DocumentVersion,
            _to: &DocumentVersion,
        ) -> Result<Vec<ChangeEntry>, KnowledgeError> {
            Ok(vec![change(from.version, &self.resolved[&from.version])])
        }

        async fn diff(
            &self,
            _from: &DocumentVersion,
            _to: &DocumentVersion,
        ) -> Result<mindcore_spi::knowledge::DocumentDiff, KnowledgeError> {
            unscripted()
        }
    }

    /// A cursor naming a commit the chain does not carry is refused, and the refusal persists
    /// nothing: the cursor row and every derived row for the document are byte-identical before
    /// and after.
    #[tokio::test]
    async fn a_desync_writes_nothing() {
        let temp = TempDir::with_prefix("catchup-desync").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 2).await;
        expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "project v2",
        );

        // The durable state ref surgery leaves: the cursor names the head's version with a
        // commit this chain does not carry (§2.2).
        let foreign = "f".repeat(40);
        sqlx::query(
            "UPDATE projection_cursors SET projected_commit = ?1 WHERE collection = ?2 AND entry_id = ?3",
        )
        .bind(&foreign)
        .bind(COLLECTION)
        .bind(ENTRY)
        .execute(&mut *lease(&connection).await)
        .await
        .expect("the cursor rewritten");
        let before =
            expect_ok(read_document(&connection, &document).await, "before").expect("projected");

        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "refused",
        );
        let after =
            expect_ok(read_document(&connection, &document).await, "after").expect("projected");
        assert_eq!(
            outcome,
            CatchUpOutcome::Desync {
                cursor_commit: foreign,
                head_commit: Some(after.document.commit.clone()),
            },
        );
        assert_eq!(before, after, "the refusal wrote nothing");
    }

    /// A walk that commits a step and then refuses the next one leaves the advance behind — and
    /// the obligation to refresh it, in the same commit that advanced the cursor. Nothing in the
    /// call stack survives the refusal, so this row is the only thing a later access can find.
    ///
    /// Mutation: record the pending row outside `replace_document`'s transaction, or not at all,
    /// and the target advanced while no refresh is ever owed.
    #[tokio::test]
    async fn a_partial_walk_that_refuses_still_records_its_advance() {
        let temp = TempDir::with_prefix("catchup-partial").expect("a temporary root");
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();

        let id = |name: &str| format!("{name}{}", "0".repeat(40 - name.len()));
        let commits = [id("a1"), id("a2"), id("a3")];
        let v1 = Step {
            version: 1,
            commit: commits[0].clone(),
        };
        let bytes_v1 = bytes("1");
        let compiled_v1 = CanonicalCompiler
            .compile(&bytes_v1)
            .expect("the canonical compiler never refuses bytes");
        expect_ok(
            projection::replace_document(
                &connection,
                None,
                &rows(&document, &v1, &bytes_v1, &compiled_v1),
            )
            .await,
            "seed v1",
        );
        // v1's own seed owes a refresh nobody ran; clear it so the assertion below can only see the
        // row this walk records.
        expect_ok(
            projection::clear_refreshes(
                &connection,
                &[(COLLECTION.to_owned(), ENTRY.to_owned(), 1)],
            )
            .await,
            "clear the seed's obligation",
        );

        // Two steps are planned; the second one's bytes cannot be read, so the walk refuses after
        // the first has committed.
        let scripted = Scripted {
            chain: vec![
                change(1, &commits[0]),
                change(2, &commits[1]),
                change(3, &commits[2]),
            ],
            blobs: BTreeMap::from([(1, bytes_v1), (2, bytes("2"))]),
            resolved: BTreeMap::from([(2, commits[1].clone()), (3, commits[2].clone())]),
        };
        expect_rejected(
            catch_up_bare(&connection, &scripted, &document).await,
            "the refused second step",
        );

        let cursor = expect_ok(read_cursor(&connection, &document).await, "the cursor")
            .expect("v2 committed");
        assert_eq!(cursor.version, 2, "the first step's advance stands");
        assert_eq!(
            expect_ok(
                projection::read_pending_refreshes(&connection).await,
                "the pending rows"
            ),
            vec![(COLLECTION.to_owned(), ENTRY.to_owned(), 2)],
            "the refused walk left the advance's refresh owed"
        );
    }

    /// The obligation and the advance are one commit: a failing obligation write rolls the cursor
    /// back with it, so an advance can never exist without the debt that funds its refresh.
    ///
    /// A trigger refuses the pending-table write, and the step's own transaction is what unwinds:
    /// the cursor must still read the version it read before.
    ///
    /// Mutation: move `record_refresh` outside `replace_document`'s transaction (or after its
    /// commit), and the cursor advances while the obligation write fails.
    #[tokio::test]
    async fn a_failing_obligation_write_rolls_the_advance_back() {
        let temp = TempDir::with_prefix("catchup-obligation").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 2).await;

        // The obligation table refuses every write this step attempts.
        sqlx::query(
            "CREATE TRIGGER refuse_pending BEFORE INSERT ON projection_refresh_pending \
             BEGIN SELECT RAISE(ABORT, 'the obligation write is refused'); END",
        )
        .execute(&mut *lease(&connection).await)
        .await
        .expect("the failing obligation write");

        expect_rejected(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "the walk",
        );

        assert!(
            expect_ok(read_cursor(&connection, &document).await, "the cursor read").is_none(),
            "the cursor did not commit without its obligation"
        );
        assert!(
            expect_ok(
                read_document(&connection, &document).await,
                "the projection read"
            )
            .is_none(),
            "no projection row was written either"
        );

        // With the trigger gone the same walk commits both together.
        sqlx::query("DROP TRIGGER refuse_pending")
            .execute(&mut *lease(&connection).await)
            .await
            .expect("the obligation writes again");
        expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "the walk",
        );
        assert_eq!(
            expect_ok(read_cursor(&connection, &document).await, "the cursor read")
                .map(|cursor| cursor.version),
            Some(2),
            "the cursor advanced once the obligation could be recorded"
        );
        assert!(
            expect_ok(
                projection::read_pending_refreshes(&connection).await,
                "the pending rows",
            )
            .contains(&(COLLECTION.to_owned(), ENTRY.to_owned(), 2)),
            "the advance's obligation is recorded in the same commit"
        );
    }

    /// Write one version's rows under a named compiler, the way a competing older build would:
    /// its own compile, applied through the fence another writer left.
    #[allow(clippy::too_many_arguments)]
    async fn apply_at_compiler(
        store: &GitDocumentStore,
        connection: &ConnectionHandle,
        document: &DocumentRef,
        version: u64,
        compiler: &str,
        predecessor: Option<&CursorFence>,
    ) -> ProjectionRows {
        let commit = commit_of(store, document, version).await;
        let body = bytes(&version.to_string());
        let compiled = CanonicalCompiler
            .compile(&body)
            .expect("the canonical compiler never refuses bytes");
        let step = Step { version, commit };
        let mut applied = rows(document, &step, &body, &compiled);
        applied.document.compiler = compiler.to_owned();
        expect_ok(
            projection::replace_document(connection, predecessor, &applied).await,
            "the competing apply",
        );
        applied
    }

    /// Arm the connection's next pass and answer the sender whose drop releases it: the walk is parked at
    /// the seam the moment it has delivered its signal, so the test's write lands before the walk
    /// reads again, and dropping the sender is what lets it go on.
    /// The next seam signal, or a failure: a walk that finishes without parking must fail the test
    /// with a message rather than hang the suite on a sender nobody will drop.
    async fn next_seam(at_seam: &mut tokio::sync::mpsc::UnboundedReceiver<&'static str>) {
        const PATIENCE: std::time::Duration = std::time::Duration::from_secs(10);
        match tokio::time::timeout(PATIENCE, at_seam.recv()).await {
            Ok(Some("at_step_seam")) => {}
            other => panic!("the walk never parked at the seam: {other:?}"),
        }
    }

    fn arm(
        connection: &ConnectionHandle,
        signal: &tokio::sync::mpsc::UnboundedSender<&'static str>,
    ) -> tokio::sync::mpsc::UnboundedSender<&'static str> {
        let (release, resume_rx) = tokio::sync::mpsc::unbounded_channel();
        step_seam::install(connection, (signal.clone(), resume_rx));
        release
    }

    /// A competing writer rebuilding the document back onto the old compiler, at the very version
    /// and commit this call just rebuilt, is a legitimate write through the same fence (§2.1, §3.2)
    /// — and it leaves the cursor where this call's rebuild left it, so the walk made no progress.
    /// The answer is the §2.1 provider failure with its marker, never an unmarked internal error.
    #[tokio::test]
    async fn a_competing_rebuild_back_at_the_same_cursor_answers_the_provider_failure() {
        let temp = TempDir::with_prefix("catchup-stamp-race").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        seed_older_compiler(&winner, store.as_ref(), &document, 1).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let walked = {
            // `release` parks the walk at its seam; dropping it lets the pass go on. It is owned by
            // this scope, so the walk is never left parked by a handler that has already finished.
            let mut release = arm(&loser, &to_test);
            let (walked, _) =
                tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
                    // Pass 1: the loser has read the old-compiler cursor and is about to rebuild.
                    // Arm the next pass and let it go, so the walk parks again only after the
                    // rebuild committed.
                    next_seam(&mut at_seam).await;
                    release = arm(&loser, &to_test);
                    // Pass 2: the rebuild is on the cursor now. The competitor rebuilds the
                    // document back onto the old compiler through the fence the loser just wrote,
                    // then releases the walk to the refusal the no-progress state earns.
                    next_seam(&mut at_seam).await;
                    let fence =
                        expect_ok(read_cursor(&winner, &document).await, "the winner's cursor")
                            .expect("a cursor")
                            .fence();
                    assert_eq!(fence.compiler, VERSION, "the loser's rebuild landed first");
                    apply_at_compiler(
                        store.as_ref(),
                        &winner,
                        &document,
                        1,
                        OLD_COMPILER,
                        Some(&fence),
                    )
                    .await;
                    release = tokio::sync::mpsc::unbounded_channel().0;
                });
            walked
        };

        let rejected = expect_rejected(walked, "no progress");
        assert_eq!(rejected.code, SpokeRejectCode::InternalError);
        assert!(
            rejected.message.starts_with("provider failed:"),
            "the amended §2.1 vocabulary, not a bare internal error: {}",
            rejected.message
        );
        assert_eq!(
            rejected
                .details
                .as_ref()
                .and_then(|details| details.get("reason")),
            Some(&serde_json::Value::String(
                "projection_fence_lost".to_owned()
            )),
            "the marker names the competing writer"
        );
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(
            settled.document.compiler, OLD_COMPILER,
            "the refusal rewrote nothing: the competitor's write stands"
        );
    }

    /// The same competing writer, but its rebuild lands on a version and commit this call has not
    /// touched: the cursor moved, so the walk reclassifies and rebuilds again rather than refusing,
    /// and finishes at the active version.
    #[tokio::test]
    async fn a_moved_cursor_with_a_foreign_compiler_is_rebuilt_again() {
        let temp = TempDir::with_prefix("catchup-stamp-moved").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 2).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        seed_older_compiler(&winner, store.as_ref(), &document, 1).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let walked = {
            let mut release = arm(&loser, &to_test);
            let (walked, _) =
                tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
                    // Pass 1: park the walk on the cursor its rebuild wrote.
                    next_seam(&mut at_seam).await;
                    release = arm(&loser, &to_test);
                    // Pass 2: the competitor moves the cursor — an older build publishes v2 and
                    // rebuilds it onto the old compiler through the fence the loser wrote — then
                    // releases the walk to rebuild the moved cursor and walk to the head unseamed.
                    next_seam(&mut at_seam).await;
                    let fence =
                        expect_ok(read_cursor(&winner, &document).await, "the winner's cursor")
                            .expect("a cursor")
                            .fence();
                    assert_eq!(fence.compiler, VERSION, "the rebuild landed first");
                    apply_at_compiler(
                        store.as_ref(),
                        &winner,
                        &document,
                        2,
                        OLD_COMPILER,
                        Some(&fence),
                    )
                    .await;
                    release = tokio::sync::mpsc::unbounded_channel().0;
                });
            walked
        };

        // Four passes: the rebuild, the moved cursor's rebuild, and the re-plan that finds the
        // document current again. Exactly the bound, and no refusal.
        let outcome = expect_ok(walked, "the moved cursor is rebuilt again");
        assert_eq!(outcome, CatchUpOutcome::Rebuilt, "no version advanced");
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(settled.document.version, 2);
        assert_eq!(settled.document.compiler, VERSION);
    }

    /// A competing writer that writes inside every pass's decision window: each pass's fresh
    /// decision read sees a cursor the pass had not read, so every pass reclassifies and none
    /// rebuilds — zero lost fences — and the pass bound, not a fence, is what ends the invocation
    /// with the §2.1 provider failure and its marker.
    #[tokio::test]
    async fn a_competing_writer_that_never_lets_the_walk_settle_ends_with_the_marker() {
        let temp = TempDir::with_prefix("catchup-stamp-thrash").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 3).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        seed_older_compiler(&winner, store.as_ref(), &document, 1).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let mut release = arm(&loser, &to_test);
        let (walked, _) = tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
            // One round per pass: a rebuild onto the old compiler at a version the pass had not
            // read, so the pass's decision read differs from its snapshot and reclassifies.
            // Alternating versions keeps every decision read fresh.
            for version in [2u64, 3, 2, 3] {
                next_seam(&mut at_seam).await;
                let fence = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                    .expect("a cursor")
                    .fence();
                apply_at_compiler(
                    store.as_ref(),
                    &winner,
                    &document,
                    version,
                    OLD_COMPILER,
                    Some(&fence),
                )
                .await;
                release = arm(&loser, &to_test);
            }
        });

        let rejected = expect_rejected(walked, "the exhausted pass bound");
        assert_eq!(rejected.code, SpokeRejectCode::InternalError);
        assert!(
            rejected.message.starts_with("provider failed:"),
            "the amended §2.1 vocabulary: {}",
            rejected.message
        );
        assert_eq!(
            rejected
                .details
                .as_ref()
                .and_then(|details| details.get("reason")),
            Some(&serde_json::Value::String(
                "projection_fence_lost".to_owned()
            )),
            "the bound's exit carries the same marker as a lost fence"
        );
        // The walk never rebuilt: the competitor's last write stands.
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(
            settled.document.compiler, OLD_COMPILER,
            "zero losses means zero rebuilds by this call"
        );
    }

    /// A competing writer that moves only `index_ready` — same version, same commit, same
    /// compiler — is a change the complete-cursor decision read must see: the walk reclassifies
    /// instead of answering current off its snapshot, and the repair is the reindex §3.4 names.
    #[tokio::test]
    async fn a_competitor_moving_only_index_ready_is_reindexed_not_answered() {
        let temp = TempDir::with_prefix("catchup-stamp-ready").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        expect_ok(
            catch_up_bare(&winner, store.as_ref(), &document).await,
            "project v1",
        );

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let release = arm(&loser, &to_test);
        let (walked, _) = tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
            // Pass 1: the walk reads a current cursor; the competitor un-readies it inside the
            // window, so the decision read differs in `index_ready` alone.
            next_seam(&mut at_seam).await;
            sqlx::query(
                "UPDATE projection_cursors SET index_ready = 0 \
                 WHERE collection = ?1 AND entry_id = ?2",
            )
            .bind(COLLECTION)
            .bind(ENTRY)
            .execute(&mut *lease(&winner).await)
            .await
            .expect("the index readiness moved");
            drop(release);
        });

        let outcome = expect_ok(walked, "the readiness move is reclassified");
        assert_eq!(
            outcome,
            CatchUpOutcome::Reindexed,
            "a moved readiness is repaired by the reindex, never answered current"
        );
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(
            settled.cursor.as_ref().map(|cursor| cursor.index_ready),
            Some(true),
            "the repair leaves the cursor ready"
        );
    }

    /// The interleaving that separates the rebuild's decision read from the `Plan::None` one.
    /// This call rebuilds v1; a competitor puts v1 back onto the old compiler, which the walk's
    /// `Plan::None` decision read sees and reclassifies; and inside the *mismatch* decision window
    /// the competitor moves the document to v2 on the active compiler. Deciding the mismatch on
    /// the pass-start snapshot would refuse a document whose cursor had already moved to the
    /// active compiler; deciding on the fresh read reclassifies and the walk answers success.
    #[tokio::test]
    async fn a_rebuild_back_then_a_move_to_the_active_version_recovers() {
        let temp = TempDir::with_prefix("catchup-stamp-recover").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        seed_older_compiler(&winner, store.as_ref(), &document, 1).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let mut release = arm(&loser, &to_test);
        let walked = {
            let (walked, _) =
                tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
                    // Pass 1: this call rebuilds v1 onto the active compiler.
                    next_seam(&mut at_seam).await;
                    release = arm(&loser, &to_test);

                    // Pass 2's decision window: the competitor puts v1 back onto the old compiler, and
                    // the walk's `Plan::None` decision read sees the move and reclassifies.
                    next_seam(&mut at_seam).await;
                    let fence = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                        .expect("a cursor")
                        .fence();
                    assert_eq!(fence.compiler, VERSION, "the rebuild landed first");
                    apply_at_compiler(
                        store.as_ref(),
                        &winner,
                        &document,
                        1,
                        OLD_COMPILER,
                        Some(&fence),
                    )
                    .await;
                    release = arm(&loser, &to_test);

                    // Pass 3's mismatch decision window: the cursor reads v1 on the old compiler, and
                    // the competitor moves the document to v2 on the active compiler — publishing the
                    // version first, so the head the next pass classifies against carries it.
                    next_seam(&mut at_seam).await;
                    publish(&store, &document, 2, 2).await;
                    let fence = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                        .expect("a cursor")
                        .fence();
                    assert_eq!(
                        fence.compiler, OLD_COMPILER,
                        "the rebuild-back is what reads"
                    );
                    apply_at_compiler(store.as_ref(), &winner, &document, 2, VERSION, Some(&fence))
                        .await;
                    // Released with no seam armed behind it: the walk classifies v2 as current and
                    // answers, unseamed. The release is the assignment — the sender it held drops
                    // here, and the scope cannot drop it for the walk before the join completes.
                    release = tokio::sync::mpsc::unbounded_channel().0;
                });
            walked
        };

        let outcome = expect_ok(walked, "the recovery answers success, not a refusal");
        assert_eq!(
            outcome,
            CatchUpOutcome::Rebuilt,
            "no version advanced by this call"
        );
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(
            settled.document.version, 2,
            "the walk carried the competitor's move"
        );
        assert_eq!(settled.document.compiler, VERSION);
    }

    /// Rebuild, then lose a fence: the rebuild's pass does not consume the §2.1 retry, so the walk
    /// still re-plans and finishes. Order matters — the counters must not starve each other.
    #[tokio::test]
    async fn a_rebuild_then_a_lost_fence_still_finishes() {
        let temp = TempDir::with_prefix("catchup-stamp-then-lose").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 3).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        seed_older_compiler(&winner, store.as_ref(), &document, 1).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let walked = {
            let mut release = arm(&loser, &to_test);
            let (walked, _) =
                tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
                    // Pass 1: the rebuild's pass. Park the walk on the cursor it wrote.
                    next_seam(&mut at_seam).await;
                    release = arm(&loser, &to_test);
                    // Pass 2: the rebuild has landed; the winner takes v2 before the loser's step
                    // does, then releases the walk to lose that fence and re-plan.
                    next_seam(&mut at_seam).await;
                    let fence = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                        .expect("a cursor")
                        .fence();
                    assert_eq!(fence.compiler, VERSION, "the rebuild already landed");
                    apply_version(store.as_ref(), &winner, &document, 2, Some(&fence)).await;
                    release = tokio::sync::mpsc::unbounded_channel().0;
                });
            walked
        };

        let outcome = expect_ok(walked, "rebuilt, then lost, then finished");
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 3)],
            },
            "the rebuild spent its own pass and the retry still applied v3"
        );
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(settled.document.version, 3);
        assert_eq!(settled.document.compiler, VERSION);
    }

    /// Lose a fence, then rebuild: the retry's pass can still carry the compiler rebuild, and the
    /// walk finishes at the active version.
    #[tokio::test]
    async fn a_lost_fence_then_a_rebuild_still_finishes() {
        let temp = TempDir::with_prefix("catchup-lose-then-stamp").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        let shared = shared_authority(&temp);
        let winner = connection_on(&shared).await;
        let loser = competing_connection_from(&winner).await;
        // v1 is projected at the active compiler and the head is two versions on, so the loser's
        // first pass is a plain walk — the pass that will lose its fence.
        expect_ok(
            catch_up_bare(&winner, store.as_ref(), &document).await,
            "project v1",
        );
        publish(&store, &document, 2, 3).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let walked = {
            let mut release = arm(&loser, &to_test);
            let (walked, _) =
                tokio::join!(catch_up_bare(&loser, store.as_ref(), &document), async {
                    // Pass 1: the walk's step is about to lose its fence — the winner rebuilds v1
                    // onto the old compiler, so the loser's next pass sees a compiler mismatch, not
                    // a step. No seam is armed for the walk's later passes: it rebuilds on the next
                    // one and walks to the head on the one after.
                    next_seam(&mut at_seam).await;
                    let fence = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                        .expect("a cursor")
                        .fence();
                    apply_at_compiler(
                        store.as_ref(),
                        &winner,
                        &document,
                        1,
                        OLD_COMPILER,
                        Some(&fence),
                    )
                    .await;
                    release = tokio::sync::mpsc::unbounded_channel().0;
                });
            walked
        };

        let outcome = expect_ok(walked, "lost, then rebuilt, then finished");
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 2), (document.clone(), 3)],
            },
            "the retry's pass carried the rebuild and then the walk"
        );
        let settled =
            expect_ok(read_document(&loser, &document).await, "the rows").expect("projected");
        assert_eq!(settled.document.compiler, VERSION);
        assert_eq!(settled.document.version, 3, "no version was lost either");
    }

    /// A document with no head writes nothing: the store's `NotFound` is the empty chain, the
    /// classification answers nothing to project, and no row appears.
    #[tokio::test]
    async fn a_document_with_no_head_writes_nothing() {
        let temp = TempDir::with_prefix("catchup-absent").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        publish(&store, &document(), 1, 1).await; // a head for a different entry only

        let other = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: "spec.b".to_owned(),
        };
        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &other).await,
            "absent",
        );
        assert_eq!(outcome, CatchUpOutcome::Current);
        assert!(
            expect_ok(read_cursor(&connection, &other).await, "the cursor").is_none(),
            "an absent document is never projected"
        );
    }

    /// A catch-up with no lag performs no write: the same invocation again answers current and
    /// leaves every row as it was.
    ///
    /// The equality of the rows cannot tell a rewrite of identical bytes from no write at all, so
    /// the second invocation runs under triggers that abort any write to the derived tables: an
    /// implementation that replayed a current document aborts here instead of passing silently.
    #[tokio::test]
    async fn a_current_document_is_not_written_again() {
        let temp = TempDir::with_prefix("catchup-current").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "project",
        );
        let before =
            expect_ok(read_document(&connection, &document).await, "before").expect("projected");

        const GUARDED: &[&str] = &[
            "documents",
            "sections",
            "document_index",
            "section_index",
            "vectors",
            "projection_cursors",
        ];
        guard(&connection, GUARDED).await;
        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "again",
        );
        unguard(&connection, GUARDED).await;

        assert_eq!(outcome, CatchUpOutcome::Current);
        assert_eq!(
            Some(before),
            expect_ok(read_document(&connection, &document).await, "after"),
            "no compile, no write"
        );
    }

    /// A head published before any cursor row existed is adopted by the next enumeration: the
    /// collection invocation finds it and replays its whole chain from the root (§4.1, AC5).
    ///
    /// The observation is the step list, not only the final version: an adoption that started at
    /// the head would answer one advanced version, and the two-version chain answers two.
    #[tokio::test]
    async fn a_head_with_no_cursor_is_adopted_from_its_root_by_the_next_enumeration() {
        let temp = TempDir::with_prefix("catchup-adopt").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 2).await;
        assert!(
            expect_ok(read_cursor(&connection, &document).await, "the cursor").is_none(),
            "the fixture publishes with no projection row"
        );

        let outcome = expect_ok(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "the enumeration",
        );
        assert_eq!(outcome.enumerated, 1, "one head, one ref read");
        assert_eq!(
            outcome.documents,
            vec![(
                document.clone(),
                CatchUpOutcome::Applied {
                    advanced: vec![(document.clone(), 1), (document.clone(), 2)],
                },
            )],
            "a cursorless head is replayed from its root, not from its head"
        );
        let cursor = expect_ok(read_cursor(&connection, &document).await, "the cursor")
            .expect("the adoption wrote a cursor");
        assert_eq!(cursor.version, 2, "the cursor names the head it adopted");
        assert!(cursor.index_ready, "the adoption wrote the index rows too");
    }

    /// A document published after an enumeration is found by the next one and is never lost
    /// silently (§4.2): the first invocation cannot see it, the second enumerates and adopts it,
    /// and the document already projected answers current.
    #[tokio::test]
    async fn a_document_published_after_an_enumeration_is_found_by_the_next_one() {
        let temp = TempDir::with_prefix("catchup-window").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let first = document();
        publish(&store, &first, 1, 1).await;

        let before = expect_ok(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "the enumeration that precedes the publication",
        );
        assert_eq!(before.enumerated, 1);

        // Published strictly after that enumeration, so this invocation's listing could not carry
        // it. The durable state is the §6 window "first head published, no cursor row".
        let second = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: "spec.b".to_owned(),
        };
        publish(&store, &second, 1, 1).await;
        assert!(
            expect_ok(
                read_cursor(&connection, &second).await,
                "the unenumerated cursor"
            )
            .is_none(),
            "the missed enumeration projected nothing, and nothing failed either"
        );

        let after = expect_ok(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "the next enumeration",
        );
        assert_eq!(after.enumerated, 2, "both heads are in the inventory");
        assert_eq!(
            after.documents,
            vec![
                (first.clone(), CatchUpOutcome::Current,),
                (
                    second.clone(),
                    CatchUpOutcome::Applied {
                        advanced: vec![(second.clone(), 1)],
                    },
                ),
            ],
            "the late document is adopted, the projected one is not rewritten"
        );
        assert!(
            expect_ok(
                read_cursor(&connection, &second).await,
                "the adopted cursor"
            )
            .is_some_and(|cursor| cursor.version == 1),
            "the document found by the next enumeration is projected"
        );
    }

    /// The count is the enumeration, not the replay: three heads answer three even when only one
    /// of them needed a write. A counter taken from the walk would answer one, and the discovery
    /// cost AC5 reports would be the replay cost it must be measured apart from.
    #[tokio::test]
    async fn the_enumerated_count_is_the_head_inventory_not_the_walk() {
        let temp = TempDir::with_prefix("catchup-count").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let current = document();
        let lagging = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: "spec.b".to_owned(),
        };
        let waiting = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: "spec.c".to_owned(),
        };
        for document in [&current, &lagging, &waiting] {
            publish(&store, document, 1, 1).await;
        }
        // One head projected to its head, one behind its head, one with no cursor at all.
        expect_ok(
            catch_up_bare(&connection, store.as_ref(), &current).await,
            "current",
        );
        expect_ok(
            catch_up_bare(&connection, store.as_ref(), &lagging).await,
            "lag one",
        );
        publish(&store, &lagging, 2, 2).await;

        let outcome = expect_ok(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "the enumeration",
        );
        assert_eq!(
            outcome.enumerated, 3,
            "one enumeration read per head, whatever each walk decided"
        );
        assert_eq!(
            outcome
                .documents
                .iter()
                .map(|(_, outcome)| outcome.clone())
                .collect::<Vec<_>>(),
            vec![
                CatchUpOutcome::Current,
                CatchUpOutcome::Applied {
                    advanced: vec![(lagging.clone(), 2)],
                },
                CatchUpOutcome::Applied {
                    advanced: vec![(waiting.clone(), 1)],
                },
            ],
            "each head was decided on its own cursor"
        );
    }

    /// A collection with no head is enumerable and projects nothing: the inventory is empty, not an
    /// error, so a search over a collection nobody published to answers zero rather than refusing.
    #[tokio::test]
    async fn an_empty_collection_enumerates_nothing_and_writes_nothing() {
        let temp = TempDir::with_prefix("catchup-empty").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;

        let outcome = expect_ok(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "an empty collection",
        );
        assert_eq!(
            outcome.enumerated, 0,
            "no head means no ref read, and the count is the enumeration"
        );
        assert!(
            outcome.documents.is_empty(),
            "nothing to walk: an empty inventory is an empty answer, not a refusal"
        );
    }

    /// A listing that fails is not an empty collection: the refusal propagates with the store's
    /// reason, so a search over an unreadable repository fails loudly instead of ranking nothing.
    ///
    /// The fixture plants a head ref naming an object the repository does not hold, so the
    /// enumeration — one ref listing plus one commit read per head (`store/history.rs:423`) —
    /// refuses on that head, and the seam must answer `InternalError` rather than the
    /// `enumerated: 0` an empty collection answers.
    #[tokio::test]
    async fn a_listing_failure_is_not_an_empty_collection() {
        let temp = TempDir::with_prefix("catchup-listing").expect("a temporary root");
        let root = temp.path().join("knowledge.git");
        let store = store_on(&root).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        publish(&store, &document(), 1, 1).await;

        // The ref name `heads` reads, naming one object id the repository does not hold.
        let head = root
            .join("refs/mindcore/docs")
            .join("c1")
            .join("spec.dangling")
            .join("head");
        std::fs::create_dir_all(head.parent().expect("a parent"))
            .expect("the ref directory is created");
        std::fs::write(&head, format!("{}\n", "d".repeat(40))).expect("the dangling ref written");

        let rejected = expect_rejected(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "a dangling head ref",
        );
        assert_eq!(
            rejected.code,
            SpokeRejectCode::InternalError,
            "a listing that failed is never read as an empty collection"
        );
        assert!(
            rejected.message.contains(COLLECTION),
            "the refusal names the collection whose inventory could not be listed: {}",
            rejected.message
        );
    }

    /// One document's `Desync` refuses that document only: the invocation keeps enumerating and
    /// projecting the other heads, so ref surgery on one document does not blind a whole search.
    ///
    /// `documents` carries the refusal as data and the healthy head as its applied step, and the
    /// refused document's cursor is left exactly as the surgery wrote it.
    #[tokio::test]
    async fn one_desync_leaves_the_other_documents_processed() {
        let temp = TempDir::with_prefix("catchup-desync-collection").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let good = document();
        let broken = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: "spec.b".to_owned(),
        };
        publish(&store, &good, 1, 1).await;
        publish(&store, &broken, 1, 2).await;
        expect_ok(
            catch_up_bare(&connection, &*store, &broken).await,
            "project the future desync",
        );

        // The durable state ref surgery leaves on one document: a cursor naming a commit its chain
        // does not carry (§2.2).
        let foreign = "f".repeat(40);
        sqlx::query(
            "UPDATE projection_cursors SET projected_commit = ?1 WHERE collection = ?2 AND entry_id = ?3",
        )
        .bind(&foreign)
        .bind(COLLECTION)
        .bind("spec.b")
        .execute(&mut *lease(&connection).await)
        .await
        .expect("the cursor rewritten");

        let outcome = expect_ok(
            catch_up_collection(&connection, store.as_ref(), COLLECTION).await,
            "one refused document does not abort the invocation",
        );
        assert_eq!(outcome.enumerated, 2, "both heads are still enumerated");
        assert_eq!(
            outcome.documents,
            vec![
                (
                    good.clone(),
                    CatchUpOutcome::Applied {
                        advanced: vec![(good.clone(), 1)],
                    },
                ),
                (
                    broken.clone(),
                    CatchUpOutcome::Desync {
                        cursor_commit: foreign.clone(),
                        head_commit: Some(
                            expect_ok(
                                read_document(&connection, &broken).await,
                                "the refused rows"
                            )
                            .expect("a projection")
                            .document
                            .commit,
                        ),
                    },
                ),
            ],
            "the healthy head is projected and the refused one is reported, not thrown"
        );
        assert_eq!(
            expect_ok(
                read_cursor(&connection, &broken).await,
                "the refused cursor"
            )
            .expect("a cursor")
            .commit,
            foreign,
            "the refusal rewrote nothing"
        );
    }

    async fn read_document(
        connection: &ConnectionHandle,
        document: &DocumentRef,
    ) -> SpokeResult<Option<projection::StoredProjection>> {
        projection::read_document(connection, &document.collection, &document.entry_id).await
    }

    async fn read_cursor(
        connection: &ConnectionHandle,
        document: &DocumentRef,
    ) -> SpokeResult<Option<projection::Cursor>> {
        projection::read_cursor(connection, &document.collection, &document.entry_id).await
    }

    /// The compiler version a previous release wrote, so a fixture can build the state §3.2
    /// detects without a second compiler binary.
    const OLD_COMPILER: &str = "canonical-knowledge/1";

    async fn commit_of(store: &GitDocumentStore, document: &DocumentRef, version: u64) -> String {
        DocumentStore::changes(store, document)
            .await
            .expect("the chain")
            .into_iter()
            .find(|entry| entry.version == version)
            .map(|entry| entry.commit.0)
            .expect("the version is on the chain")
    }

    /// The section id the previous compiler emitted, and the index token it produced: neither can
    /// be produced by the active compiler from the same bytes, so their survival after a rebuild is
    /// a surviving row from the old compiler's build.
    const OLD_SECTION: &str = "old-compiler-section";
    const OLD_TOKEN: &str = "legacytoken";
    const FOREIGN_DIGEST: &str = "55555555555555555555555555555555";

    /// The durable state an older release leaves: `version` projected at its real commit, its
    /// content rows compiled under the previous compiler's vocabulary, and both its document row and
    /// its cursor naming that compiler.
    ///
    /// The content is not a relabelled active-version build: §3.2's guarantee is that no row of the
    /// document survives from the foreign build, so the fixture must carry rows a rebuild has to
    /// remove — section ids and an index token the active compiler would never emit.
    async fn seed_older_compiler(
        connection: &ConnectionHandle,
        store: &GitDocumentStore,
        document: &DocumentRef,
        version: u64,
    ) {
        let bytes = store
            .blob(&DocumentVersion {
                document: document.clone(),
                version,
            })
            .await
            .expect("the version's bytes");
        let compiled = CanonicalCompiler
            .compile(&bytes)
            .expect("the canonical compiler never refuses bytes");
        let step = Step {
            version,
            commit: commit_of(store, document, version).await,
        };
        let mut rows = rows(document, &step, &bytes, &compiled);
        rows.document.compiler = OLD_COMPILER.to_owned();
        rows.document.span_digest = FOREIGN_DIGEST.to_owned();
        for (position, section) in rows.sections.iter_mut().enumerate() {
            section.section_id = format!("{OLD_SECTION}-{position}");
            section.kind = "legacy-kind".to_owned();
            section.fingerprint = FOREIGN_DIGEST.to_owned();
        }
        rows.section_index = rows
            .sections
            .iter()
            .enumerate()
            .map(|(position, section)| SectionIndexRow {
                section_id: section.section_id.clone(),
                text: format!("the previous compiler's own reading {position}"),
                tokens: format!(r#"{{"{OLD_TOKEN}":[{position}]}}"#),
            })
            .collect();
        rows.document_index = Some(DocumentIndexRow {
            title: "the previous compiler's card".to_owned(),
            summary: "written by a compiler that no longer runs".to_owned(),
            tokens: format!(r#"{{"{OLD_TOKEN}":[0]}}"#),
            kind: None,
            tags: Vec::new(),
            byte_size: 0,
        });
        expect_ok(
            projection::replace_document(connection, None, &rows).await,
            "the previous release's projection",
        );
        // A row the active compiler could never produce, so the rebuild's replacement — not a
        // primary-key collision — is what has to remove it.
        sqlx::query(
            "INSERT INTO sections (collection, entry_id, section_id, kind, byte_start, byte_end, \
             title, span_digest, fingerprint) \
             VALUES (?1, ?2, 'planted-legacy', 'legacy-kind', 0, 1, 'planted', ?3, ?3)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(FOREIGN_DIGEST)
        .execute(&mut *lease(connection).await)
        .await
        .expect("the planted row written");
        sqlx::query(
            "INSERT INTO section_index (collection, entry_id, section_id, text, tokens) \
             VALUES (?1, ?2, 'planted-legacy', 'the previous compiler', ?3)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(format!(r#"{{"{OLD_TOKEN}":[9]}}"#))
        .execute(&mut *lease(connection).await)
        .await
        .expect("the planted index row written");
        // The embedding the previous compiler's provider wrote: one f32, under its own identity.
        let legacy_hash = expect_ok(
            mindcore_sqlite::vectors::identity_hash("legacy-provider", "legacy-model", "1", 1),
            "legacy identity hash",
        );
        sqlx::query(
            "INSERT INTO vectors (collection, entry_id, section_id, section_fingerprint, \
             identity_hash, provider, model, model_version, dimensions, embedding) \
             VALUES (?1, ?2, 'planted-legacy', ?3, ?4, 'legacy-provider', 'legacy-model', '1', \
             1, ?5)",
        )
        .bind(&document.collection)
        .bind(&document.entry_id)
        .bind(FOREIGN_DIGEST)
        .bind(legacy_hash)
        .bind(0f32.to_le_bytes().to_vec())
        .execute(&mut *lease(connection).await)
        .await
        .expect("the planted vector row written");
        stamp(connection, OLD_COMPILER).await;
    }

    /// Every section id, index token and span digest the previous compiler left behind, so a test
    /// can assert that none of them survived the rebuild.
    async fn foreign_rows_left(
        connection: &ConnectionHandle,
        document: &DocumentRef,
    ) -> Vec<String> {
        let mut left = Vec::new();
        for (select, what) in [
            (
                "SELECT section_id FROM sections WHERE collection = ?1 AND entry_id = ?2",
                "section",
            ),
            (
                "SELECT kind FROM sections WHERE collection = ?1 AND entry_id = ?2",
                "kind",
            ),
            (
                "SELECT fingerprint FROM sections WHERE collection = ?1 AND entry_id = ?2",
                "fingerprint",
            ),
            (
                "SELECT span_digest FROM documents WHERE collection = ?1 AND entry_id = ?2",
                "document digest",
            ),
            (
                "SELECT text FROM section_index WHERE collection = ?1 AND entry_id = ?2",
                "index text",
            ),
            (
                "SELECT tokens FROM section_index WHERE collection = ?1 AND entry_id = ?2",
                "section tokens",
            ),
            (
                "SELECT title FROM document_index WHERE collection = ?1 AND entry_id = ?2",
                "document title",
            ),
            (
                "SELECT tokens FROM document_index WHERE collection = ?1 AND entry_id = ?2",
                "document tokens",
            ),
            (
                "SELECT section_id FROM vectors WHERE collection = ?1 AND entry_id = ?2",
                "vector",
            ),
            (
                "SELECT provider FROM vectors WHERE collection = ?1 AND entry_id = ?2",
                "vector provider",
            ),
        ] {
            let values: Vec<String> = sqlx::query_scalar(select)
                .bind(&document.collection)
                .bind(&document.entry_id)
                .fetch_all(&mut *lease(connection).await)
                .await
                .expect("the derived rows read");
            for value in values {
                if value.starts_with(OLD_SECTION)
                    || value == "planted-legacy"
                    || value == "legacy-provider"
                    || value == "legacy-kind"
                    || value == FOREIGN_DIGEST
                    || value.contains(OLD_TOKEN)
                    || value.starts_with("the previous compiler's")
                {
                    left.push(format!("{what}: {value}"));
                }
            }
        }
        left
    }

    /// Write `projection_meta` the way a previous release left it.
    async fn stamp(connection: &ConnectionHandle, compiler: &str) {
        sqlx::query(
            "INSERT INTO projection_meta (key, value, updated_at) \
             VALUES ('compiler', ?1, 'now') \
             ON CONFLICT (key) DO UPDATE SET value = excluded.value, updated_at = 'now'",
        )
        .bind(compiler)
        .execute(&mut *lease(connection).await)
        .await
        .expect("the stamp written");
    }

    async fn stamp_value(connection: &ConnectionHandle) -> Option<String> {
        sqlx::query_scalar("SELECT value FROM projection_meta WHERE key = 'compiler'")
            .fetch_optional(&mut *lease(connection).await)
            .await
            .expect("the stamp read")
    }

    /// Record every write of the stamp and of the `documents` row, so "rebuilt exactly once, and
    /// before any step" is observed as an order rather than inferred from a final value two
    /// different orders would leave identical.
    async fn log_writes(connection: &ConnectionHandle) {
        for statement in [
            "CREATE TABLE write_log (seq INTEGER PRIMARY KEY AUTOINCREMENT, what TEXT NOT NULL)",
            "CREATE TRIGGER log_stamp_insert AFTER INSERT ON projection_meta \
             BEGIN INSERT INTO write_log (what) VALUES ('stamp:' || NEW.value); END",
            "CREATE TRIGGER log_stamp_update AFTER UPDATE ON projection_meta \
             BEGIN INSERT INTO write_log (what) VALUES ('stamp:' || NEW.value); END",
            "CREATE TRIGGER log_document_insert AFTER INSERT ON documents \
             BEGIN INSERT INTO write_log (what) VALUES ('documents'); END",
        ] {
            sqlx::query(statement)
                .execute(&mut *lease(connection).await)
                .await
                .expect("the write log armed");
        }
    }

    async fn writes(connection: &ConnectionHandle) -> Vec<String> {
        sqlx::query_scalar("SELECT what FROM write_log ORDER BY seq")
            .fetch_all(&mut *lease(connection).await)
            .await
            .expect("the write log read")
    }

    /// Refuse every write to the named tables for the duration of a statement, so "not written" is
    /// observed as an abort rather than as an unchanged value (the reindex test's shape).
    async fn guard(connection: &ConnectionHandle, tables: &[&str]) {
        for table in tables {
            for (name, event) in [
                (format!("{table}_guard_delete"), "BEFORE DELETE ON"),
                (format!("{table}_guard_insert"), "BEFORE INSERT ON"),
                (format!("{table}_guard_update"), "BEFORE UPDATE ON"),
            ] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "CREATE TRIGGER {name} {event} {table} \
                     BEGIN SELECT RAISE(ABORT, 'a write reached `{table}`'); END;"
                )))
                .execute(&mut *lease(connection).await)
                .await
                .expect("the write guard armed");
            }
        }
    }

    async fn unguard(connection: &ConnectionHandle, tables: &[&str]) {
        for table in tables {
            for suffix in ["delete", "insert", "update"] {
                sqlx::query(sqlx::AssertSqlSafe(format!(
                    "DROP TRIGGER {table}_guard_{suffix}"
                )))
                .execute(&mut *lease(connection).await)
                .await
                .expect("the write guard disarmed");
            }
        }
    }

    /// A lagging document whose cursor names another compiler is rebuilt at its cursor before its
    /// next step: one stamp write, the step applied on top of the rebuild, and no derived row left
    /// from the foreign build (§3.2, compass D13).
    ///
    /// Two mutations this refuses. Skipping the rebuild applies v2 straight onto the old-compiler
    /// cursor, so the write log reads `["documents", "stamp:…/2"]` — one row replacement, and the
    /// stamp moves only because the mutant's step is itself a compiler change. Replacing the stamp
    /// without replacing the rows is refused by the caller, which reports that the cursor still
    /// names the old compiler at the version and commit it rebuilt.
    #[tokio::test]
    async fn an_older_compiler_is_rebuilt_before_the_next_step() {
        let temp = TempDir::with_prefix("catchup-stamp").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 2).await;
        seed_older_compiler(&connection, store.as_ref(), &document, 1).await;
        assert_eq!(
            stamp_value(&connection).await.as_deref(),
            Some(OLD_COMPILER),
            "before the rebuild the stamp names the previous version"
        );
        assert!(
            !foreign_rows_left(&connection, &document).await.is_empty(),
            "the fixture carries rows only the previous compiler produced"
        );
        log_writes(&connection).await;

        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "catch up",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 2)],
            },
            "the rebuild is a precondition, not a step: only v2 advanced"
        );
        assert_eq!(
            writes(&connection).await,
            vec![
                "documents".to_string(),
                format!("stamp:{VERSION}"),
                "documents".to_string(),
            ],
            "one write of `documents` per commit, and the stamp moves on the first: the rebuild's \
             row replacement precedes the step's, and no stamp write accompanies the step"
        );
        assert_eq!(
            stamp_value(&connection).await.as_deref(),
            Some(VERSION),
            "after the rebuild the stamp names the active version"
        );

        let stored =
            expect_ok(read_document(&connection, &document).await, "the rows").expect("projected");
        assert_eq!(
            stored.document.compiler, VERSION,
            "`documents` carries the active version"
        );
        assert_eq!(
            stored
                .cursor
                .as_ref()
                .map(|cursor| cursor.compiler.as_str()),
            Some(VERSION),
            "the cursor carries the active version"
        );
        for (select, table) in [
            ("SELECT DISTINCT compiler FROM documents", "documents"),
            (
                "SELECT DISTINCT compiler_version FROM projection_cursors",
                "projection_cursors",
            ),
        ] {
            let versions: Vec<String> = sqlx::query_scalar(select)
                .fetch_all(&mut *lease(&connection).await)
                .await
                .expect("the distinct versions");
            assert_eq!(
                versions,
                vec![VERSION.to_owned()],
                "no row of `{table}` carries a second compiler version"
            );
        }

        // §3.2's structural guarantee: the rebuild replaces every row kind of the document rather
        // than annotating them, so nothing the previous compiler wrote is still reachable.
        assert_eq!(
            foreign_rows_left(&connection, &document).await,
            Vec::<String>::new(),
            "no section, digest or index row of the foreign build survived the rebuild"
        );

        // The walk's result equals a replay from root at the active version.
        let fresh = connection_on(&temp.path().join("replay.sqlite3")).await;
        expect_ok(
            catch_up_bare(&fresh, store.as_ref(), &document).await,
            "replay",
        );
        assert_eq!(
            stored,
            expect_ok(read_document(&fresh, &document).await, "the replay").expect("projected"),
            "one version's rows, whether rebuilt and walked or replayed"
        );
    }

    /// A cursor already at its head with another compiler is rebuilt in place: the derived rows are
    /// replaced at that same version and commit, and no version advances.
    ///
    /// This is the observation "writing the stamp without rebuilding" fails, though not on the row
    /// assertion: the caller sees a cursor still naming the old compiler at the version and commit
    /// it just rebuilt and answers the §2.1 provider failure, so the `catch_up` call is refused
    /// before any row is compared.
    #[tokio::test]
    async fn a_head_version_cursor_with_an_older_compiler_is_rebuilt_in_place() {
        let temp = TempDir::with_prefix("catchup-stamp-head").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        seed_older_compiler(&connection, store.as_ref(), &document, 1).await;
        log_writes(&connection).await;

        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "rebuild",
        );
        assert_eq!(outcome, CatchUpOutcome::Rebuilt, "no version advanced");
        let rebuilt =
            expect_ok(read_document(&connection, &document).await, "the rows").expect("projected");
        assert_eq!(
            rebuilt.document.version, 1,
            "the rebuild stays at the cursor"
        );
        assert_eq!(
            rebuilt.document.compiler, VERSION,
            "the rows were replaced, not just annotated"
        );
        assert_eq!(
            writes(&connection).await,
            vec!["documents".to_string(), format!("stamp:{VERSION}")],
            "one rebuild: one row replacement and one stamp write"
        );
        assert_eq!(
            foreign_rows_left(&connection, &document).await,
            Vec::<String>::new(),
            "the in-place rebuild replaced the rows: nothing the previous compiler wrote survived"
        );

        // A document already at the active version is never rebuilt: every write to the derived
        // rows and to the stamp aborts, and the invocation still answers current.
        guard(&connection, &["documents", "sections", "projection_meta"]).await;
        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "current",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Current,
            "no compiler mismatch, no rebuild"
        );
        unguard(&connection, &["documents", "sections", "projection_meta"]).await;
    }

    /// An interrupted rebuild rolls back: the cursor still names the old compiler and every row is
    /// as it was, and the next access rebuilds again. That is §6's existing lag window, not a new
    /// crash window (compass D13).
    #[tokio::test]
    async fn an_interrupted_rebuild_leaves_the_cursor_and_is_retried() {
        let temp = TempDir::with_prefix("catchup-stamp-interrupted").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let connection = connection_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        seed_older_compiler(&connection, store.as_ref(), &document, 1).await;
        let before =
            expect_ok(read_document(&connection, &document).await, "before").expect("projected");

        // The rebuild writes `sections` after it advances the fence, so aborting there is a failure
        // inside the rebuild's transaction — the crash window §6's second row names.
        guard(&connection, &["sections"]).await;
        let rejected = expect_rejected(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "aborted",
        );
        assert_eq!(
            rejected.code,
            SpokeRejectCode::InternalError,
            "a failed rebuild is a storage failure, not a refusal"
        );
        unguard(&connection, &["sections"]).await;

        assert_eq!(
            Some(before),
            expect_ok(
                read_document(&connection, &document).await,
                "after the abort"
            ),
            "the interrupted rebuild rolled back to the rows and cursor it found"
        );
        assert_eq!(
            stamp_value(&connection).await.as_deref(),
            Some(OLD_COMPILER),
            "the stamp did not move with the rolled-back transaction"
        );

        let outcome = expect_ok(
            catch_up_bare(&connection, store.as_ref(), &document).await,
            "retry",
        );
        assert_eq!(outcome, CatchUpOutcome::Rebuilt, "the next access rebuilds");
        assert_eq!(
            stamp_value(&connection).await.as_deref(),
            Some(VERSION),
            "the retried rebuild stamped the active version"
        );
    }
}

/// Q01-AC15: the catch-up walk's chain and history reads are Git jobs, so they run on the host's
/// worker and never on the task that awaits the read.
#[cfg(test)]
mod offload_tests {
    use super::*;
    use mindcore_spi::knowledge::{StageRequest, StagedCandidate};
    use tempfile::TempDir;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_catch_up_reads_its_chain_on_the_host_worker() {
        let temp = TempDir::new().expect("temporary root");
        let path = temp.path().join("knowledge.git");
        let store = GitDocumentStore::init(&path).expect("a bare repository");
        let document = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.a".to_owned(),
        };
        let bytes = b"---\ncanonical_path: docs/spec.a.md\nsummary: one\n---\n\n# spec.a\n\n## rule {#rule kind=policy}\n\nkeep one days.\n";
        let attempt = store.begin_attempt().await.expect("an attempt");
        let staged: StagedCandidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.a.md",
                bytes,
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged candidate");
        store
            .publish(&attempt, &staged)
            .await
            .expect("a published version");

        let connection = mindcore_sqlite::MindStore::open(&temp.path().join("minds.db"))
            .await
            .expect("a migrated store")
            .connection();
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let watched = store.with_host_services(services);
        let awaiting = std::thread::current().id();
        let outcome = match catch_up_bare(&connection, &watched, &document).await {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => panic!("the catch-up: {reject:?}"),
        };
        assert!(
            matches!(outcome, CatchUpOutcome::Applied { .. }),
            "the published head is walked: {outcome:?}"
        );
        let ran = ran_on.lock().expect("worker record");
        assert!(!ran.is_empty(), "the chain read ran on the host's worker");
        assert!(
            ran.iter().all(|id| *id != awaiting),
            "the chain was read off the awaiting task: {ran:?}"
        );
    }
}

/// Q01-AC39: the compiler runs as finite host work too — it is pure over bytes the walk already
/// owns — and a worker that did not finish keeps its typed refusal through the walk.
#[cfg(test)]
mod compile_tests {
    use super::*;
    use mindcore_spi::knowledge::{StageRequest, StagedCandidate};
    use tempfile::TempDir;

    async fn published(
        store: &GitDocumentStore,
    ) -> (DocumentRef, StagedCandidate, tokio::task::JoinHandle<()>) {
        let document = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.a".to_owned(),
        };
        let bytes = b"---\ncanonical_path: docs/spec.a.md\nsummary: one\n---\n\n# spec.a\n\n## rule {#rule kind=policy}\n\nkeep one days.\n";
        let attempt = store.begin_attempt().await.expect("an attempt");
        let staged: StagedCandidate = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.a.md",
                bytes,
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged candidate");
        store
            .publish(&attempt, &staged)
            .await
            .expect("a published version");
        (document, staged, tokio::spawn(async move { drop(attempt) }))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_catch_up_compiles_on_the_host_worker() {
        let temp = TempDir::new().expect("temporary root");
        let path = temp.path().join("knowledge.git");
        let store = GitDocumentStore::init(&path).expect("a bare repository");
        let (document, _staged, _attempt) = published(&store).await;
        let connection = mindcore_sqlite::MindStore::open(&temp.path().join("minds.db"))
            .await
            .expect("a migrated store")
            .connection();
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let watched = store.with_host_services(services.clone());
        let awaiting = std::thread::current().id();
        let _ = crate::spoke::entry::compile_probe::take();
        let outcome = match catch_up(&connection, &watched, &services, &document).await {
            SpokeResult::Ok(outcome) => outcome,
            SpokeResult::Reject(reject) => panic!("the catch-up: {reject:?}"),
        };
        assert!(
            matches!(outcome, CatchUpOutcome::Applied { .. }),
            "the published head is walked: {outcome:?}"
        );
        let compiled_on = crate::spoke::entry::compile_probe::take();
        assert!(!compiled_on.is_empty(), "the walk compiled the version");
        assert!(
            compiled_on.iter().all(|id| *id != awaiting),
            "the compile ran off the awaiting task: {compiled_on:?}"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_compile_worker_failure_keeps_its_typed_refusal() {
        let temp = TempDir::new().expect("temporary root");
        let path = temp.path().join("knowledge.git");
        let store = GitDocumentStore::init(&path).expect("a bare repository");
        let (document, _staged, _attempt) = published(&store).await;
        let connection = mindcore_sqlite::MindStore::open(&temp.path().join("minds.db"))
            .await
            .expect("a migrated store")
            .connection();
        // The chain reads pass and the compile does not: the walk's own read count is what this
        // composition fails after.
        let services = crate::spoke::entry::host_fixture::fail_after(2);
        let watched = store.with_host_services(services.clone());
        let reject = match catch_up(&connection, &watched, &services, &document).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(outcome) => panic!("the walk must refuse: {outcome:?}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the fixed details");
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

/// Q01-AC18: a Git read whose blocking job did not finish keeps the host's own refusal — the exact
/// message and the `blocking_join_failed`/`retryable` details — through the catch-up boundary.
#[cfg(test)]
mod refusal_tests {
    use super::*;
    use mindcore_spi::StageRequest;
    use tempfile::TempDir;

    /// Q01-AC21: the chain read succeeds and the *blob* job then fails; the blob's context must not
    /// overwrite the host's own refusal.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_later_blob_failure_keeps_the_hosts_refusal() {
        let temp = TempDir::new().expect("temporary root");
        let store = GitDocumentStore::init(temp.path().join("knowledge.git")).expect("a store");
        let document = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.a".to_owned(),
        };
        let attempt = store.begin_attempt().await.expect("an attempt");
        let bytes = b"---\ncanonical_path: docs/spec.a.md\nsummary: one\n---\n\n# spec.a\n\n## rule {#rule kind=policy}\n\nkeep one days.\n";
        let staged = store
            .stage(StageRequest {
                document: &document,
                path: "docs/spec.a.md",
                bytes,
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("a staged candidate");
        store
            .publish(&attempt, &staged)
            .await
            .expect("a published version");
        let connection = mindcore_sqlite::MindStore::open(&temp.path().join("minds.db"))
            .await
            .expect("a migrated store")
            .connection();

        // One job passes (the chain), the next (the blob) refuses.
        let watched = store.with_host_services(crate::spoke::entry::host_fixture::fail_after(1));
        let reject = match catch_up_bare(&connection, &watched, &document).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(outcome) => panic!("a failed blob cannot answer: {outcome:?}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }

    #[tokio::test]
    async fn a_join_failure_keeps_the_hosts_refusal() {
        let temp = TempDir::new().expect("temporary root");
        let store = GitDocumentStore::init(temp.path().join("knowledge.git"))
            .expect("a store")
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        let connection = mindcore_sqlite::MindStore::open(&temp.path().join("minds.db"))
            .await
            .expect("a migrated store")
            .connection();
        let document = DocumentRef {
            collection: "c1".to_owned(),
            entry_id: "spec.a".to_owned(),
        };
        let reject = match catch_up_bare(&connection, &store, &document).await {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(outcome) => panic!("a failed worker cannot answer: {outcome:?}"),
        };
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        let details = reject.details.expect("the frozen details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }

    #[test]
    fn tokens_uses_shared_cjk_and_ascii_tokenizer() {
        let encoded = tokens("Route A-lite 并发写入 发布策略 策");
        let parsed: BTreeMap<String, Vec<usize>> =
            serde_json::from_str(&encoded).expect("valid token map");
        assert_eq!(parsed.get("route"), Some(&vec![0]));
        assert_eq!(parsed.get("a"), Some(&vec![1]));
        assert_eq!(parsed.get("lite"), Some(&vec![2]));
        assert_eq!(parsed.get("并发"), Some(&vec![3]));
        assert_eq!(parsed.get("发写"), Some(&vec![4]));
        assert_eq!(parsed.get("写入"), Some(&vec![5]));
        assert_eq!(parsed.get("发布"), Some(&vec![6]));
        assert_eq!(parsed.get("布策"), Some(&vec![7]));
        assert_eq!(parsed.get("策略"), Some(&vec![8]));
        assert_eq!(parsed.get("策"), Some(&vec![9]));
        assert_eq!(VERSION, "canonical-knowledge/3");
    }
}
