//! The read discipline's catch-up seam: bring one named document's projection to its head.
//!
//! `projection-engine.md` §3.1–§3.4, §5.1. [`planner`] classifies the cursor against the chain
//! and names the steps; this module drives them. Every store read and every compile happens
//! before the step that needs it is applied, and each step is one
//! [`projection::replace_document`] transaction, so no file-store call is ever issued while the
//! tenant's single pool connection is held (§5.4, compass D19).
//!
//! The seam opens no repository of its own (compass D11): its caller resolves the tenant's warmed
//! store through `TenantRepos` once it knows a head exists, so a document with no head is
//! never the reason a leaf is created. And nothing here calls the derived plan (compass D16):
//! [`CatchUpOutcome`] is the whole answer, and `Applied` carries every `(document, version)` the
//! walk moved, which is the list the derived refresh hangs off.

use std::collections::BTreeMap;

use mindcore_knowledge::projection::{self as planner, Cursor as ClassifiedCursor, Plan, Step};
use mindcore_knowledge::{CanonicalCompiler, VERSION};
use mindcore_spi::knowledge::{
    ChangeEntry, Compilation, Compiler, DocumentRef, DocumentStore, DocumentVersion, KnowledgeError,
};
use mindcore_sqlite::projection::{
    self, CursorFence, DocumentIndexRow, DocumentRow, ProjectionRows, SectionIndexRow, SectionRow,
};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};
use sqlx::SqlitePool;

/// What one catch-up did with one document, for its caller and the derived refresh (compass D16).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatchUpOutcome {
    /// No write: the cursor already names the head, or the document exists at neither side.
    Current,
    /// Every step the walk committed, oldest first, naming each `(document, version)` it moved.
    Applied { advanced: Vec<(DocumentRef, u64)> },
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

/// Ensure one document is projected to its head.
///
/// `pool` is the tenant's authority pool and `store` the tenant's document store, both resolved by
/// the caller from one tenant selection. The answer is the walk's outcome; a `Desync` is not a
/// storage failure — it is the corruption §2.2 refuses, and the caller decides what serving means
/// for a document whose projection disagrees with its head.
pub async fn catch_up(
    pool: &SqlitePool,
    store: &dyn DocumentStore,
    document: &DocumentRef,
) -> SpokeResult<CatchUpOutcome> {
    let mut advanced = Vec::new();
    // A lost fence or a history that moved under the walk is a race, not a desync (§2.1): the
    // chain and the cursor are re-read and the plan is re-run, at most once. A second loss is a
    // persistent competing writer, which the single-connection tenant pool only admits from a
    // second process, so the invocation answers the provider failure rather than spinning.
    for _ in 0..2 {
        // One chain read per pass, outside any transaction: the classification and the walk share
        // it (§2.2), and a re-plan must classify against the winner's history, not a stale one.
        let chain = match chain_of(store, document).await {
            SpokeResult::Ok(chain) => chain,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let stored =
            match projection::read_cursor(pool, &document.collection, &document.entry_id).await {
                SpokeResult::Ok(stored) => stored,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
        let classified = planner::plan(stored.as_ref().map(classified_cursor).as_ref(), &chain);
        match classified {
            Plan::None => {
                return SpokeResult::Ok(if advanced.is_empty() {
                    CatchUpOutcome::Current
                } else {
                    CatchUpOutcome::Applied { advanced }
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
                let rows = match reindex_rows(pool, store, document, version, &commit).await {
                    SpokeResult::Ok(Some(rows)) => rows,
                    SpokeResult::Ok(None) => continue,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                let predecessor = stored.as_ref().map(|cursor| cursor.fence());
                let held = match projection::replace_index(pool, predecessor.as_ref(), &rows).await
                {
                    SpokeResult::Ok(held) => held,
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                };
                if !held {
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
                // The race window this pass drives: the cursor is read, the steps are named, and
                // nothing is applied yet.
                #[cfg(test)]
                step_seam::interleave(pool).await;
                let mut lost = false;
                for step in &steps {
                    let rows = match step_rows(store, document, step).await {
                        SpokeResult::Ok(Some(rows)) => rows,
                        // The history moved under the read: none of it is applied, and the plan
                        // is re-run against the chain as it now stands.
                        SpokeResult::Ok(None) => {
                            lost = true;
                            break;
                        }
                        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                    };
                    let held = match projection::replace_document(pool, predecessor.as_ref(), &rows)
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
    spoke_reject(
        SpokeRejectCode::InternalError,
        format!(
            "provider failed: the projection of {}/{} lost its cursor fence twice to a competing \
             writer",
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
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!("the document chain could not be read: {error}"),
            None,
        ),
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
        Err(error) => spoke_reject(
            SpokeRejectCode::InternalError,
            format!(
                "version {}'s commit could not be confirmed against the chain: {error}",
                step.version
            ),
            None,
        ),
    }
}

/// One step's derived set: the version's bytes, read, confirmed against the history that carries
/// the step's commit, and compiled — all before the step is applied.
///
/// `None` means the history moved under the read: no rows are built from it, and the caller
/// re-plans against the chain as it now stands.
async fn step_rows(
    store: &dyn DocumentStore,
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
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "version {}'s bytes could not be read: {error}",
                    step.version
                ),
                None,
            );
        }
    };
    let agrees = match names_the_commit(store, document, step).await {
        SpokeResult::Ok(agrees) => agrees,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if !agrees {
        return SpokeResult::Ok(None);
    }
    let compilation = match CanonicalCompiler.compile(&bytes) {
        Ok(compilation) => compilation,
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!(
                    "version {}'s bytes could not be compiled: {error}",
                    step.version
                ),
                None,
            );
        }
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
    pool: &SqlitePool,
    store: &dyn DocumentStore,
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
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("version {version}'s bytes could not be read: {error}"),
                None,
            );
        }
    };
    let agrees = match names_the_commit(store, document, &step).await {
        SpokeResult::Ok(agrees) => agrees,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    if !agrees {
        return SpokeResult::Ok(None);
    }
    let compiled = match CanonicalCompiler.compile(&bytes) {
        Ok(compilation) => compilation,
        Err(error) => {
            return spoke_reject(
                SpokeRejectCode::InternalError,
                format!("version {version}'s bytes could not be compiled: {error}"),
                None,
            );
        }
    };
    // Readiness is coverage of the sections the stored step wrote, and the content rows the cursor
    // names are carried through untouched: only the two index tables are rewritten.
    let stored =
        match projection::read_document(pool, &document.collection, &document.entry_id).await {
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
    for (position, term) in text
        .split(|character: char| !character.is_alphanumeric())
        .filter(|term| !term.is_empty())
        .enumerate()
    {
        positions
            .entry(term.to_lowercase())
            .or_default()
            .push(position);
    }
    serde_json::to_string(&positions).expect("a map of terms to positions serialises")
}

/// The seam a driving test uses to hold a catch-up between its cursor read and its first apply,
/// while a competing writer lands a step.
///
/// One process-wide slot, taken by the read that fires it, so a test running beside others can
/// never consume another's step. Production builds carry nothing at all.
#[cfg(test)]
pub(crate) mod step_seam {
    use sqlx::SqlitePool;
    use tokio::sync::mpsc;

    pub(crate) type Pair = (
        mpsc::UnboundedSender<&'static str>,
        mpsc::UnboundedReceiver<&'static str>,
    );

    /// One slot per pool: parallel tests drive different tenants, so a keyed slot cannot consume
    /// another's step.
    static SLOTS: std::sync::Mutex<std::collections::BTreeMap<usize, Pair>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());

    fn key(pool: &SqlitePool) -> usize {
        std::ptr::from_ref(pool) as usize
    }

    /// Install the test's channels: the pool's next pass suspends before its first apply.
    pub(crate) fn install(pool: &SqlitePool, pair: Pair) {
        SLOTS
            .lock()
            .expect("step seam lock")
            .insert(key(pool), pair);
    }

    /// Suspend the walk until the test answers, if a test installed a seam.
    pub(crate) async fn interleave(pool: &SqlitePool) {
        let installed = SLOTS.lock().expect("step seam lock").remove(&key(pool));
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
    use mindcore_knowledge::store::GitDocumentStore;
    use mindcore_spi::knowledge::StageRequest;
    use mindcore_sqlite::MindStore;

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

    /// The pool behind an `Arc`, so a test and the driver it spawns key the same pool: a
    /// moved `SqlitePool` lives inside its future, and a pointer key would not survive the move.
    async fn pool_on(path: &std::path::Path) -> std::sync::Arc<SqlitePool> {
        std::sync::Arc::new(
            MindStore::open(path)
                .await
                .expect("a migrated store")
                .pool(),
        )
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

    /// The pool holds one connection per tenant (§3.1): while a step's transaction is open no
    /// other read can take one, which is why the walk issues every store read before the step
    /// that needs it. The guard is asserted, never awaited to a hang.
    #[tokio::test]
    async fn a_step_open_on_the_tenant_pool_leaves_no_connection_for_a_read() {
        let temp = TempDir::with_prefix("catchup-guard").expect("a temporary root");
        let pool = pool_on(&temp.path().join("authority.sqlite3")).await;

        let tx = pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .expect("a step's transaction");
        assert!(
            pool.try_acquire().is_none(),
            "the guard: a read issued while a step is open finds no connection"
        );
        tx.rollback().await.expect("the step ends");

        // The connection returns with the step; acquiring it is the same read the walk issues
        // after a step, and it answers rather than hangs.
        assert!(
            pool.acquire().await.is_ok(),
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
        let outcome = expect_ok(
            catch_up(
                pool_on(&temp.path().join("lag.sqlite3")).await.as_ref(),
                store.as_ref(),
                &document,
            )
            .await,
            "first catch-up",
        );
        assert_eq!(
            outcome,
            CatchUpOutcome::Applied {
                advanced: vec![(document.clone(), 1)],
            },
        );

        publish(&store, &document, 2, 3).await;
        let lag_pool = pool_on(&temp.path().join("lag.sqlite3")).await;
        let outcome = expect_ok(
            catch_up(&lag_pool, store.as_ref(), &document).await,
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
            read_document(&lag_pool, &document).await,
            "the lag projection",
        )
        .expect("the document is projected");

        // A replay from root, into a database the walk has never touched, over the same commits.
        let fresh = pool_on(&temp.path().join("replay.sqlite3")).await;
        let outcome = expect_ok(catch_up(&fresh, store.as_ref(), &document).await, "replay");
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
        let pool = pool_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        expect_ok(
            catch_up(&pool, store.as_ref(), &document).await,
            "project v1",
        );

        // The durable state a step with an incomplete index row set leaves, under triggers that
        // refuse every write to the content rows the reindex may not touch.
        sqlx::query(
            "UPDATE projection_cursors SET index_ready = 0 WHERE collection = ?1 AND entry_id = ?2",
        )
        .bind(COLLECTION)
        .bind(ENTRY)
        .execute(pool.as_ref())
        .await
        .expect("the cursor unreadied");
        sqlx::query("DELETE FROM document_index WHERE collection = ?1 AND entry_id = ?2")
            .bind(COLLECTION)
            .bind(ENTRY)
            .execute(pool.as_ref())
            .await
            .expect("the document index dropped");
        sqlx::query("DELETE FROM section_index WHERE collection = ?1 AND entry_id = ?2")
            .bind(COLLECTION)
            .bind(ENTRY)
            .execute(pool.as_ref())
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
            .execute(pool.as_ref())
            .await
            .expect("the content-row guard armed");
        }
        let before = expect_ok(read_document(&pool, &document).await, "before").expect("projected");

        let outcome = expect_ok(catch_up(&pool, store.as_ref(), &document).await, "reindex");
        assert_eq!(outcome, CatchUpOutcome::Reindexed);
        let after = expect_ok(read_document(&pool, &document).await, "after").expect("projected");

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
        let pool = pool_on(&temp.path().join("authority.sqlite3")).await;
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
                &pool,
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

        let rejected = expect_rejected(catch_up(&pool, &scripted, &document).await, "moved");
        assert_eq!(rejected.code, SpokeRejectCode::InternalError,);
        assert!(
            rejected.message.starts_with("provider failed:"),
            "the wire answer carries the KnowledgeError vocabulary, colon included",
        );
        let stored = expect_ok(read_document(&pool, &document).await, "after the refusal")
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
        let outcome = expect_ok(catch_up(&pool, &scripted, &document).await, "agreeing");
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
        let shared = temp.path().join("authority.sqlite3");
        let winner = pool_on(&shared).await;
        let loser = pool_on(&shared).await;
        expect_ok(
            catch_up(&winner, store.as_ref(), &document).await,
            "project v1",
        );
        publish(&store, &document, 2, 3).await;

        // Armed before the join: between the driver's cursor read and its first apply, the
        // winner lands v2.
        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let (resume, resume_rx) = tokio::sync::mpsc::unbounded_channel();
        step_seam::install(&loser, (to_test, resume_rx));

        let (walked, _) = tokio::join!(catch_up(&loser, store.as_ref(), &document), async {
            assert_eq!(at_seam.recv().await, Some("at_step_seam"));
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
        let shared = temp.path().join("authority.sqlite3");
        let winner = pool_on(&shared).await;
        let loser = pool_on(&shared).await;
        expect_ok(
            catch_up(&winner, store.as_ref(), &document).await,
            "project v1",
        );
        publish(&store, &document, 2, 3).await;

        let (to_test, mut at_seam) = tokio::sync::mpsc::unbounded_channel();
        let (resume_one, resume_one_rx) = tokio::sync::mpsc::unbounded_channel();
        let (resume_two, resume_two_rx) = tokio::sync::mpsc::unbounded_channel();
        step_seam::install(&loser, (to_test.clone(), resume_one_rx));

        let (walked, settled) = tokio::join!(catch_up(&loser, store.as_ref(), &document), async {
            // First loss: the winner lands v2 while the driver holds v1's cursor.
            assert_eq!(at_seam.recv().await, Some("at_step_seam"));
            let fence1 = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                .expect("a cursor")
                .fence();
            apply_version(store.as_ref(), &winner, &document, 2, Some(&fence1)).await;
            step_seam::install(&loser, (to_test, resume_two_rx));
            resume_one.send("resume").expect("the driver is waiting");

            // Second loss: the winner lands v3 while the driver replans against v2.
            assert_eq!(at_seam.recv().await, Some("at_step_seam"));
            let fence2 = expect_ok(read_cursor(&winner, &document).await, "the cursor")
                .expect("a cursor")
                .fence();
            apply_version(store.as_ref(), &winner, &document, 3, Some(&fence2)).await;
            let settled = expect_ok(read_document(&winner, &document).await, "the winner's rows")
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
        pool: &SqlitePool,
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
                pool,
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
        let pool = pool_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 2).await;
        expect_ok(
            catch_up(&pool, store.as_ref(), &document).await,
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
        .execute(pool.as_ref())
        .await
        .expect("the cursor rewritten");
        let before = expect_ok(read_document(&pool, &document).await, "before").expect("projected");

        let outcome = expect_ok(catch_up(&pool, store.as_ref(), &document).await, "refused");
        let after = expect_ok(read_document(&pool, &document).await, "after").expect("projected");
        assert_eq!(
            outcome,
            CatchUpOutcome::Desync {
                cursor_commit: foreign,
                head_commit: Some(after.document.commit.clone()),
            },
        );
        assert_eq!(before, after, "the refusal wrote nothing");
    }

    /// A document with no head writes nothing: the store's `NotFound` is the empty chain, the
    /// classification answers nothing to project, and no row appears.
    #[tokio::test]
    async fn a_document_with_no_head_writes_nothing() {
        let temp = TempDir::with_prefix("catchup-absent").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let pool = pool_on(&temp.path().join("authority.sqlite3")).await;
        publish(&store, &document(), 1, 1).await; // a head for a different entry only

        let other = DocumentRef {
            collection: COLLECTION.to_owned(),
            entry_id: "spec.b".to_owned(),
        };
        let outcome = expect_ok(catch_up(&pool, store.as_ref(), &other).await, "absent");
        assert_eq!(outcome, CatchUpOutcome::Current);
        assert!(
            expect_ok(read_cursor(&pool, &other).await, "the cursor").is_none(),
            "an absent document is never projected"
        );
    }

    /// A catch-up with no lag performs no write: the same invocation again answers current and
    /// leaves every row as it was.
    #[tokio::test]
    async fn a_current_document_is_not_written_again() {
        let temp = TempDir::with_prefix("catchup-current").expect("a temporary root");
        let store = store_on(&temp.path().join("knowledge.git")).await;
        let pool = pool_on(&temp.path().join("authority.sqlite3")).await;
        let document = document();
        publish(&store, &document, 1, 1).await;
        expect_ok(catch_up(&pool, store.as_ref(), &document).await, "project");
        let before = expect_ok(read_document(&pool, &document).await, "before").expect("projected");

        let outcome = expect_ok(catch_up(&pool, store.as_ref(), &document).await, "again");
        assert_eq!(outcome, CatchUpOutcome::Current);
        assert_eq!(
            Some(before),
            expect_ok(read_document(&pool, &document).await, "after"),
            "no compile, no write"
        );
    }

    async fn read_document(
        pool: &SqlitePool,
        document: &DocumentRef,
    ) -> SpokeResult<Option<projection::StoredProjection>> {
        projection::read_document(pool, &document.collection, &document.entry_id).await
    }

    async fn read_cursor(
        pool: &SqlitePool,
        document: &DocumentRef,
    ) -> SpokeResult<Option<projection::Cursor>> {
        projection::read_cursor(pool, &document.collection, &document.entry_id).await
    }
}
