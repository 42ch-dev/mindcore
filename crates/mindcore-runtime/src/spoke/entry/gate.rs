//! The write gate: `tenant-authority.md` §2.1's seven steps over one tenant's authority.
//!
//! This module is the only caller of `DocumentStore::publish` and `DocumentStore::publish_batch`
//! (AC11): every head move in this process happens here, after the fence, the validation and the
//! dependency check have each had their chance to refuse.
//!
//! Steps, each with the durable effect §2.1 assigns it:
//!
//! 1. admit and resolve — the label, the request id, the attribution grammar, the activation
//!    marker, the dependency declaration, and each target's claim: a `legacy_occupied` claim and
//!    another request's `reserved` claim both refuse here.
//!
//! 1b. I1 — the intent row and one `reserved` claim per target, by [`intent::admit`].
//!
//! 2. fence — every target's head, then the create/update/delete rules.
//!
//! 3. validate — the compiler, then the validator, over each candidate against its base.
//!
//! 4a. `begin_attempt`; 4b. `stage_attributed` per target, then the witness rows.
//!
//! 5. the declared dependencies, read once after the last stage.
//!
//! 6. one `publish` or one `publish_batch`, chosen from the target count.
//!
//! 6b. `settle_pending` for a related set.
//!
//! 7. I2 — the claims, the receipt and the dependency findings, by [`settle_intent`].
//!
//! 8. the published documents' metadata rows ([`super::review`]), after I2 and outside the fence.
//!
//! Every refusal after I1 leaves through the ADR's release (R1/R2/R3), which is
//! [`sweep::release`] — the same code the sweeper runs, so the two cannot drift. Nothing else in
//! this module deletes a reservation.
//!
//! **Admission is already done.** §2.3's first row (no tenant, no grant, an unknown Mind) refuses
//! in the served face's own guard, before a gate call exists: this function receives an admitted
//! principal, its selected tenant's connection and that tenant's store.
//!
//! The answers are the receipt's: a fresh write that published answers `Committed` or `Incomplete`,
//! a replayed request answers the receipt its durable records name, and a decided-but-unsettled
//! batch answers `InFlight` with its claims still reserved (§2.3 step 6b).

use std::num::NonZeroU64;

use serde_json::{Map, Value};
use spoke_schemas::knowledge_entry::{
    KnowledgeEntryBody, KnowledgeEntryCanonicalName, SourceAnchor,
};
use spoke_schemas::KnowledgeEntry;

use crate::knowledge::compiler;
use crate::knowledge::lineage::{IdHistory, NamedDocument, ParentCompilation, WriteCandidate};
use crate::knowledge::store::{
    operation_id, Attribution, Dependency as TrailerDependency, OperationId,
};
use crate::knowledge::store::{GitDocumentStore, SettledRecord};
use crate::knowledge::validator;
use mindcore_spi::knowledge::{
    AttemptCredential, BatchOutcome, Compilation, DocumentRef, DocumentVersion, KnowledgeError,
    PublishOutcome, StageRequest, UnpublishedReason, Violation,
};
use mindcore_spi::HostServices;
use mindcore_sqlite::entry::{
    read_claim, read_intent_in, record_staged_commits_on, settle_intent_with_metadata,
    AdmittedTarget, ClaimState, ClaimTarget, Dependency, DependencyMove, FindingRow, IntentState,
    IntentTarget, MetadataRow, NewIntent, ReceiptState, Settlement, StagedCommit, TargetOperation,
    WriteIntent, CLAIM_RESERVED, LEGACY_OCCUPIED, REQUEST_ID_REQUIRED,
};
use spoke_operations::{spoke_reject, SpokeReject, SpokeRejectCode, SpokeResult};

use super::receipt::{Outcome, Receipt};
use super::split::{DOCUMENT_LABEL_INVALID, DOCUMENT_PREFIX, DOCUMENT_TYPE};
use super::sweep::Release;
use super::{activation, deps, intent, receipt, sweep};

macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// `details.reason` of a stage refused because its attempt was released.
pub const ATTEMPT_REVOKED: &str = "ATTEMPT_REVOKED";

/// `details.reason` of a stage refused because its credential no longer resolves.
pub const STAGING_EXPIRED: &str = "STAGING_EXPIRED";

/// `details.reason` of a create or an update that named a tombstone.
pub const DOCUMENT_DELETED: &str = "DOCUMENT_DELETED";

/// `details.reason` of a write whose host-attested tuple is outside §3.2's grammar.
pub const ATTRIBUTION_UNENCODABLE: &str = "ATTRIBUTION_UNENCODABLE";

/// `details.reason` of a put that published nothing and holds no receipt: `unknown` is a
/// receipt-lookup state, never a successful write, so the answer is a retryable refusal.
pub const WRITE_UNSETTLED: &str = "WRITE_UNSETTLED";

/// A one-shot failure injected at this gate's I2 write, so the test that drives it proves the
/// recovery and not the fault.
///
/// The same shape `receipt::gate` and `sweep::gate` use for their interleavings: armed by a test,
/// consumed on first read, and compiled out of every non-test build. The key is the request's,
/// so two tests cannot disarm each other.
#[cfg(any(test, feature = "test-gates"))]
pub(crate) mod faults {
    use std::sync::{LazyLock, Mutex};

    static ARMED: LazyLock<Mutex<Vec<String>>> = LazyLock::new(|| Mutex::new(Vec::new()));

    /// Arm one failure at `key`; the next [`fires`] for it answers `true` and no later one does.
    pub(crate) fn arm(key: &str) {
        ARMED.lock().expect("gate faults").push(key.to_string());
    }

    /// A park between step 8's head observation and its metadata mutation: the fence is held there,
    /// so a test can prove that a publish cannot land inside it.
    #[cfg(test)]
    type Park = (
        tokio::sync::mpsc::UnboundedSender<()>,
        tokio::sync::mpsc::UnboundedReceiver<()>,
    );
    #[cfg(test)]
    static PARKS: LazyLock<Mutex<std::collections::BTreeMap<String, Park>>> =
        LazyLock::new(|| Mutex::new(std::collections::BTreeMap::new()));

    /// Arm the next step 8 of `root`'s tenant: `arrived` fires after the head read, `release` lets it
    /// go. The key is the store's own root, so two tests in one process cannot trigger each other.
    #[cfg(test)]
    pub(crate) fn arm_metadata_park(
        root: &str,
        arrived: tokio::sync::mpsc::UnboundedSender<()>,
        release: tokio::sync::mpsc::UnboundedReceiver<()>,
    ) {
        PARKS
            .lock()
            .expect("the metadata park")
            .insert(root.to_string(), (arrived, release));
    }

    /// Park the calling step 8 of `root` when armed, once. A test that panics while a call is parked
    /// drops its sender, so the park returns instead of holding the process.
    #[cfg(test)]
    pub(crate) async fn park_metadata(root: &str) {
        let taken = PARKS.lock().expect("the metadata park").remove(root);
        let Some((arrived, mut release)) = taken else {
            return;
        };
        let _ = arrived.send(());
        let _ = release.recv().await;
    }

    /// Whether `key` is armed, consuming the arm.
    pub(crate) fn fires(key: &str) -> bool {
        let mut armed = ARMED.lock().expect("gate faults");
        match armed.iter().position(|armed| armed == key) {
            Some(index) => {
                armed.remove(index);
                true
            }
            None => false,
        }
    }
}

/// One document a write names, with the version the writer read and the bytes it submits.
pub struct Target {
    pub collection: String,
    pub entry_id: String,
    /// The version the writer read, or `None` for a create.
    pub base: Option<u64>,
    /// The submitted bytes. Empty is a tombstone, which is a delete.
    pub bytes: Vec<u8>,
}

/// One document's declared source anchor, addressed by the document it declares.
///
/// The anchor is not part of [`Target`]: a target is every caller's write, while only a declaration
/// that carries display metadata has an anchor to keep. Step 8 records it on the published
/// document's own metadata row, so metadata the declaration carried — the display path of the new
/// source contract — survives reopening instead of living only in the response.
pub(crate) struct DeclaredAnchor {
    pub collection: String,
    pub entry_id: String,
    pub anchor: SourceAnchor,
}

/// One write, as the gate admits it.
pub struct GateRequest<'a> {
    pub principal_id: &'a str,
    pub session_id: &'a str,
    pub request_id: &'a str,
    /// The digest of the operation request object the caller submitted (§1.3).
    pub request_digest: &'a str,
    /// The calling surface's own name; not caller-supplied.
    pub tool: &'a str,
    pub targets: Vec<Target>,
    /// `entry.extensions.mindcore.dependencies` as it arrived, or `None` for none.
    pub dependencies: Option<&'a Value>,
    pub lease_expires_at: &'a str,
}

/// One target's step-2 answer: the head and what the write does to it.
struct Fenced {
    /// The head commit the attempt stages against: the publication witness's `base`.
    head: Option<String>,
}

/// What one publication call answered, held while the fence is up so the two shapes share one
/// release point: the caller decides what a refusal means only after the connection is its own.
enum Published {
    /// The job's own answer; a submission refusal returns before this point.
    Single(Result<DocumentVersion, KnowledgeError>),
    Batch(Result<BatchOutcome, KnowledgeError>),
}

/// One target resolved through the fence and the validator.
struct Resolved {
    document: DocumentRef,
    base: Option<u64>,
    /// The head commit the attempt stages against: the publication witness's `base`.
    head: Option<String>,
    /// The declared canonical path, which the validator proved ends in the entry id.
    path: String,
    /// The position in the request's target list this resolution answers.
    index: usize,
}

/// Run the seven steps for one write and answer its receipt.
///
/// `unknown` never leaves this function: it is the decider's "no durable record proves this request
/// published" state, which is a receipt lookup, not a put result. Any path that would answer it —
/// the lost I1′ install race, a retry whose row moved under it, a replayed batch that is not this
/// request's — published nothing through this call, so the answer is a named retryable refusal
/// instead of an `Ok` a caller could mistake for a write that moved a head.
pub async fn write(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
) -> SpokeResult<Receipt> {
    match write_with_replay(connection, store, request, services).await {
        SpokeResult::Ok((receipt, _)) => SpokeResult::Ok(receipt),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Test seam: skip step 8 for one request, so a regression can prove the declaration's metadata is
/// durable at I2 without it. Compiled out of every build that does not opt in.
#[cfg(any(test, feature = "test-gates"))]
pub fn skip_step_eight_for(request_id: &str) {
    faults::arm(&format!("gate-metadata-skip:{request_id}"));
}

/// [`write`] for a caller that still holds the declarations: each published document's metadata
/// row keeps the source anchor its declaration carried. Kept for the gate's own tests; the
/// production paths take [`write_declared_with_replay`] so the replay verdict is not discarded.
#[cfg(test)]
pub(crate) async fn write_declared(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<Receipt> {
    match write_declared_with_replay(connection, store, request, services, anchors).await {
        SpokeResult::Ok((receipt, _)) => SpokeResult::Ok(receipt),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The same write, carrying whether **this call** replayed a persisted receipt instead of writing.
///
/// A replay is a request id whose terminal receipt already stood when the call arrived: the gate
/// answered it and staged nothing, so `true` is never reported for the call that wrote the row. A
/// retry that settled its own pending attempt reports `false`; the next same-key resend of that
/// terminal receipt reports `true`, and a `Receipt::InFlight` answer is never a replay.
pub async fn write_with_replay(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
) -> SpokeResult<(Receipt, bool)> {
    write_declared_with_replay(connection, store, request, services, &[]).await
}

/// [`write_with_replay`] carrying the declarations the caller still holds: each published
/// document's metadata row keeps the source anchor its declaration carried.
pub(crate) async fn write_declared_with_replay(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<(Receipt, bool)> {
    // A direct gate call is an assembly point too: the store it mutates and the seams it was handed
    // must name one composition, or the same write would run deadlines and Git jobs on two hosts.
    if !store.services().same_composition(services) {
        return SpokeResult::Reject(super::composition_refusal());
    }
    match steps(connection, store, request, services, anchors).await {
        SpokeResult::Ok((Receipt::Unknown, _)) => unsettled(),
        SpokeResult::Ok((receipt, replayed)) => {
            let published = matches!(
                &receipt,
                Receipt::Committed(outcomes) | Receipt::Incomplete(outcomes)
                    if outcomes.iter().any(|outcome| outcome.published)
            );
            if published {
                if let Some(collection) = request
                    .targets
                    .first()
                    .map(|target| target.collection.as_str())
                {
                    // Best-effort: the publication is already committed, so a refused catch-up
                    // never changes the answer; the next read surfaces the stale projection and
                    // explicit recovery repairs it.
                    let _ = crate::spoke::served_knowledge::catch_up_and_refresh(
                        connection, store, collection,
                    )
                    .await;
                }
            }
            SpokeResult::Ok((receipt, replayed))
        }
        other => other,
    }
}

/// What the publication worker observed, by request id (test evidence only).
#[cfg(test)]
mod publication_trace {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::sweep::Release;

    #[derive(Clone, Debug)]
    pub(super) struct Trace {
        pub cancelled: bool,
        pub answer_ok: bool,
        pub already_exists: bool,
        pub completion_ok: bool,
        pub release: Option<Release>,
    }

    static LAST: Mutex<BTreeMap<String, Trace>> = Mutex::new(BTreeMap::new());

    pub(super) fn record(request_id: &str, trace: Trace) {
        LAST.lock()
            .expect("the publication trace")
            .insert(request_id.to_owned(), trace);
    }

    pub(super) fn take(request_id: &str) -> Option<Trace> {
        LAST.lock()
            .expect("the publication trace")
            .remove(request_id)
    }
}

/// One completed publication: the job's own answer, the worker-owned release and the I2 that
/// worker wrote on the lease it still held.
struct PublishedJob<T> {
    /// The job's own answer. The fence that carries it completed, so it is always present.
    answer: Result<T, KnowledgeError>,
    release: Option<SpokeResult<sweep::Release>>,
    /// The single document's post-commit I2, written before the worker dropped the lease.
    i2: Option<SpokeResult<()>>,
}

/// The post-commit step one publication worker runs on the lease it still holds.
type PublishedAfterCommit<T> = Box<
    dyn FnOnce(
            &mut mindcore_sqlite::ConnectionLease,
            &T,
            &[(String, KnowledgeEntry)],
        ) -> SpokeResult<()>
        + Send,
>;

/// What a fence may still use of the window its acquisition was handed.
///
/// The acquisition's own wait is spent, not refunded: the fence that follows gets the remainder,
/// and acquisition plus fence therefore fit the one window the handle handed out. A wait that
/// already used the whole window — or a zero window — leaves nothing, which the fence answers with
/// its deadline rather than a restarted one.
///
/// `doc(hidden)` for the regressions that pin the rule; it is not consumer API.
#[doc(hidden)]
pub fn remaining_fence_window(
    window: std::time::Duration,
    acquire_started: std::time::Instant,
) -> std::time::Duration {
    window.saturating_sub(acquire_started.elapsed())
}

/// The state one publication's worker owns: the tenant's leased connection and its exclusion.
///
/// Both travel into the job together, and the accepted job opens the fence on that lease. A
/// submission the host refuses drops the unopened lease before the exclusion, so the connection
/// returns to the handle before the cleanup gives up the tenant.
struct PublicationGuard {
    lease: mindcore_sqlite::ConnectionLease,
    /// The tenant exclusion and drain registration this write already holds.
    ownership: crate::knowledge::store::StoreOwnership,
    /// What the lease's acquisition left of its window. The accepted job starts it when it runs, so
    /// the host's queue is not charged, while the wait the acquisition itself did spend is: the two
    /// together never exceed the window the handle handed out.
    fence_window: std::time::Duration,
    /// The declared metadata rows this write may yet settle, so the receipt transaction writes them
    /// whichever path settles it — the worker's own I2 or its release cleanup.
    metadata: Vec<(String, KnowledgeEntry)>,
}

/// Publish under the fence with worker-owned cleanup.
///
/// The worker owns the lease, the durable intent, the tenant's writer exclusion and the unwind
/// inputs: it opens `BEGIN IMMEDIATE` on the lease before the head it protects, commits on a
/// standing publication, rolls back and runs the ordered release when the publication was refused
/// or its caller was cancelled, and keeps the exclusion through that release's last statement. A
/// durable commit never unwinds. A panic takes the same rollback/release path before it leaves the
/// worker. The submission itself is guarded too: a host that refuses it before running the job
/// drops the unopened lease and releases the same ownership once.
///
/// A committed publication runs `after_commit` on the same lease before the ownership goes, so its
/// receipt cannot be left to a caller that disappears after the head moved.
///
/// A fence that never completes is an `Err`, never a job answer: no caller can read an answer the
/// fence did not produce, and a cleanup that itself refused is that `Err`, because it describes the
/// row the fence left behind.
async fn publish_guarded<T: Send + 'static>(
    services: &HostServices,
    store: GitDocumentStore,
    observed: WriteIntent,
    guard: PublicationGuard,
    after_commit: Option<PublishedAfterCommit<T>>,
    job: impl FnOnce() -> Result<T, KnowledgeError> + Send + 'static,
) -> Result<PublishedJob<T>, SpokeReject> {
    let abandon_store = store.clone();
    let abandon_observed = observed.clone();
    mindcore_spi::off_caller_guarded(
        services,
        guard,
        move |guard| {
            // The host refused the job before it ran, so no transaction was opened. The release
            // I1's intent still owes runs on the connection this guard already owns, then the
            // exclusion goes.
            let PublicationGuard {
                mut lease,
                ownership,
                metadata,
                ..
            } = guard;
            let _ = sweep::release_owned(
                &mut lease,
                &abandon_store,
                &abandon_observed,
                ownership,
                sweep::FenceWait::Wait,
                &metadata,
            );
        },
        move |cancelled: mindcore_spi::Cancelled, guard: PublicationGuard| {
            let PublicationGuard {
                mut lease,
                ownership,
                fence_window,
                metadata,
            } = guard;
            #[cfg(test)]
            receipt::gate::park_armed(
                store.repository_path(),
                &format!("publication-worker:{}", observed.request_id),
            );
            #[cfg(test)]
            let panic_key = format!(
                "gate-publish-panic:{}/{}",
                observed.principal_id, observed.request_id
            );
            // The accepted job owns the panic path: `fenced` rolls the transaction back and
            // observes that rollback before the unwind leaves this worker, so the release below
            // runs only on a connection the database proved.
            // The rest of the window starts here: the host's queue is not charged, and a fence that
            // inherited a frame's deadline would refuse a write on an idle database.
            let deadline = std::time::Instant::now() + fence_window;
            let mut answered: Option<Result<T, KnowledgeError>> = None;
            let fenced = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                lease.fenced_until_observed(
                    deadline,
                    |_fence| {
                        #[cfg(test)]
                        if faults::fires(&panic_key) {
                            panic!("the publication job panicked");
                        }
                        // The Git phase's own entry: the fence opened, so a test parked here has
                        // observed the `BEGIN` complete and the publication's Git work not yet run.
                        #[cfg(test)]
                        receipt::gate::park_armed(
                            store.repository_path(),
                            &format!(
                                "publication-git:{}/{}",
                                observed.principal_id, observed.request_id
                            ),
                        );
                        let answer = job();
                        let stands = answer.is_ok();
                        answered = Some(answer);
                        stands
                    },
                    |stands| {
                        // The terminal decision's own entry: the Git work returned and the fence's
                        // commit or rollback has not been issued yet.
                        #[cfg(test)]
                        receipt::gate::park_armed(
                            store.repository_path(),
                            &format!(
                                "publication-terminal:{}/{}",
                                observed.principal_id, observed.request_id
                            ),
                        );
                        *stands && !cancelled.is_cancelled()
                    },
                )
            }));
            match fenced {
                Ok(Ok((_, terminal))) => {
                    let answer = answered
                        .take()
                        .expect("a completed fence carries its job's answer");
                    // Q01: post-commit work belongs to the worker only when the database proved a
                    // commit *and* the caller it works for is still there. A fence that rolled back,
                    // or one that committed after the caller was cancelled, is the worker's release
                    // — never a receipt the caller could not read.
                    let committed = terminal == mindcore_sqlite::FenceTerminal::Committed
                        && !cancelled.is_cancelled();
                    // The receipt phase's own entry: the fence stands and the worker's I2 has not
                    // run yet, so a test parked here has observed both.
                    #[cfg(test)]
                    if committed {
                        receipt::gate::park_armed(
                            store.repository_path(),
                            &format!(
                                "publication-i2:{}/{}",
                                observed.principal_id, observed.request_id
                            ),
                        );
                    }
                    // The post-commit I2 runs here, on the lease and the ownership this worker still
                    // holds: the fence has committed and neither guard has been dropped, so no
                    // caller cancellation or competing writer can enter between them.
                    let i2 = match (&answer, after_commit) {
                        (Ok(value), Some(after_commit)) if committed => {
                            Some(after_commit(&mut lease, value, &metadata))
                        }
                        _ => None,
                    };
                    // A replay's `AlreadyExists` is settled by the caller, never unwound. Every
                    // other refusal or cancellation releases the intent: after a rollback, and also
                    // when a caller that went away left a batch with no one to write its receipt.
                    let abandoned_batch = i2.is_none() && cancelled.is_cancelled();
                    let release = if (!committed || abandoned_batch)
                        && !matches!(answer, Err(KnowledgeError::AlreadyExists(_)))
                    {
                        Some(sweep::release_owned(
                            &mut lease,
                            &store,
                            &observed,
                            ownership,
                            sweep::FenceWait::Wait,
                            &metadata,
                        ))
                    } else {
                        None
                    };
                    #[cfg(test)]
                    publication_trace::record(
                        &observed.request_id,
                        publication_trace::Trace {
                            cancelled: cancelled.is_cancelled(),
                            answer_ok: answer.is_ok(),
                            already_exists: matches!(answer, Err(KnowledgeError::AlreadyExists(_))),
                            completion_ok: true,
                            release: release.as_ref().and_then(|answer| match answer {
                                SpokeResult::Ok(release) => Some(*release),
                                SpokeResult::Reject(_) => None,
                            }),
                        },
                    );
                    Ok(PublishedJob {
                        answer,
                        release,
                        i2,
                    })
                }
                Ok(Err(error)) => {
                    // A failed `BEGIN` starts no transaction and leaves the lease usable, so the
                    // ordered release still runs on this connection. A failed commit or rollback
                    // retired it, and nothing may run there. Either way the job has no answer, so
                    // this is a refusal to report and never an answer to unwrap.
                    let release = if answered.is_none() && !lease.is_retired() {
                        Some(sweep::release_owned(
                            &mut lease,
                            &store,
                            &observed,
                            ownership,
                            sweep::FenceWait::Wait,
                            &metadata,
                        ))
                    } else {
                        None
                    };
                    #[cfg(test)]
                    publication_trace::record(
                        &observed.request_id,
                        publication_trace::Trace {
                            cancelled: cancelled.is_cancelled(),
                            answer_ok: answered.as_ref().is_some_and(|answer| answer.is_ok()),
                            already_exists: answered.as_ref().is_some_and(|answer| {
                                matches!(answer, Err(KnowledgeError::AlreadyExists(_)))
                            }),
                            completion_ok: false,
                            release: release.as_ref().and_then(|answer| match answer {
                                SpokeResult::Ok(release) => Some(*release),
                                SpokeResult::Reject(_) => None,
                            }),
                        },
                    );
                    // The cleanup's own refusal describes the row the fence left behind, so it is
                    // the answer; otherwise the fence's failure is.
                    match release {
                        Some(SpokeResult::Reject(reject)) => Err(reject),
                        _ => Err(receipt::internal_reject(&format!(
                            "the publication fence could not be completed: {error}"
                        ))),
                    }
                }
                Err(payload) => {
                    // A retired lease already proved nothing can run on it; the connection closes
                    // when it returns. Otherwise the ordered release runs before the panic leaves
                    // this worker, exactly as a refusal's does.
                    if !lease.is_retired() {
                        let _ = sweep::release_owned(
                            &mut lease,
                            &store,
                            &observed,
                            ownership,
                            sweep::FenceWait::Wait,
                            &metadata,
                        );
                    }
                    std::panic::resume_unwind(payload);
                }
            }
        },
    )
    .await
    .map_err(super::host_failure)?
}

async fn steps(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<(Receipt, bool)> {
    // Step 1: the members this gate owns, in the order §2.3's rows name them.
    ok!(label_grammar(request));
    ok!(request_id_domain(request.request_id));
    ok!(attribution_grammar(request));
    ok!(activation::require_activated(connection).await);
    // The declarations' own metadata rows, so every settlement that can prove this request's
    // publication writes them: the publication worker's I2, the batch settlement, and the release
    // cleanup a refusal or a retry runs while this call still holds the declaration.
    let declared_rows = declared_metadata_for(&request.targets, anchors);

    // One write is one Mind's operation: the intent key is scoped by the collection the targets
    // name, so another Mind reusing this caller's request id is a different write, not a conflict.
    let Some(collection) = request
        .targets
        .first()
        .map(|target| target.collection.as_str())
    else {
        return SpokeResult::Reject(refusal(
            SpokeRejectCode::InvalidInput,
            "a write names no target",
            None,
        ));
    };
    if request
        .targets
        .iter()
        .any(|target| target.collection != collection)
    {
        return SpokeResult::Reject(refusal(
            SpokeRejectCode::InvalidInput,
            "a write names more than one Mind's collection",
            None,
        ));
    }

    let named: Vec<IntentTarget> = request.targets.iter().map(intent_target).collect();
    let declared = ok!(deps::declare(request.dependencies, &named));

    // Step 1, the replay half **before** the claim half: a request id already holding an intent
    // with different bytes is a reused id whatever its targets' claims now say, so the digest is
    // judged here and never masked by a claim conflict below. The transactional collision check
    // stays in I1, which is what decides a request racing a *new* id.
    if let Some(existing) = ok!(read_intent_in(
        connection,
        collection,
        request.principal_id,
        request.request_id
    )
    .await)
    {
        if existing.request_digest != request.request_digest {
            return SpokeResult::Reject(refusal(
                SpokeRejectCode::IdempotencyConflict,
                "this request id already holds an intent for a different payload",
                Some(details(intent::REQUEST_DIGEST_MISMATCH)),
            ));
        }
    }

    // Step 1, the claim half: what each target's claim says, and the two states that refuse
    // before I1 can.
    let mut operations = Vec::with_capacity(request.targets.len());
    for target in &request.targets {
        let claim = ok!(read_claim(connection, &target.collection, &target.entry_id).await);
        let operation = match claim {
            None => TargetOperation::Create,
            Some(claim) => match claim.state {
                ClaimState::LegacyOccupied => {
                    return SpokeResult::Reject(refusal(
                        SpokeRejectCode::KnowledgeEntryAlreadyExists,
                        "an existing entry owns this document id",
                        Some(details(LEGACY_OCCUPIED)),
                    ))
                }
                ClaimState::Reserved
                    if claim.principal_id.as_deref() != Some(request.principal_id)
                        || claim.request_id.as_deref() != Some(request.request_id) =>
                {
                    return SpokeResult::Reject(refusal(
                        SpokeRejectCode::RevisionConflict,
                        "another write holds this document id",
                        Some(details(CLAIM_RESERVED)),
                    ))
                }
                // A `published` claim belongs to the document: an update or a delete keeps it,
                // and a create reaching one is refused by I1 exactly as before.
                ClaimState::Published if target.bytes.is_empty() => TargetOperation::Delete,
                ClaimState::Published => TargetOperation::Update,
                // This request's own reservation: re-admitting it is idempotent.
                ClaimState::Reserved => TargetOperation::Create,
            },
        };
        operations.push(operation);
    }

    let admitted: Vec<AdmittedTarget<'_>> = request
        .targets
        .iter()
        .zip(&operations)
        .map(|(target, operation)| AdmittedTarget {
            collection: &target.collection,
            entry_id: &target.entry_id,
            operation: *operation,
        })
        .collect();

    // Step 1b: I1. A taken key is answered by the row it collided with — the same bytes are a
    // replay, different bytes are a reused id (§1.3).
    let admitted_fresh = match ok!(intent::admit(
        connection,
        &NewIntent {
            collection,
            principal_id: request.principal_id,
            request_id: request.request_id,
            session_id: request.session_id,
            request_digest: request.request_digest,
            tool: request.tool,
            compiler: compiler::VERSION,
            targets: &admitted,
            dependencies: &declared,
            lease_expires_at: request.lease_expires_at,
        },
    )
    .await)
    {
        intent::Admission::Fresh => true,
        intent::Admission::Replay => false,
    };

    let Some(mut observed) = (ok!(read_intent_in(
        connection,
        collection,
        request.principal_id,
        request.request_id
    )
    .await)) else {
        return internal("the admitted write intent vanished inside its own transaction");
    };

    // A replay stages nothing unless its records say nothing was published: `unknown` is the one
    // answer that authorizes a resend (§2.4).
    if !admitted_fresh {
        match ok!(decide(connection, store, request, services, anchors).await) {
            // §2.4: a retry makes the previous attempt unable to publish before it re-fences.
            // The release has to have happened for that to hold: `Skipped` means a ref lock was busy,
            // so the old attempt is still live and the claims are still reserved — advancing now
            // would leave two live attempts for one request and orphan the first one's staging set.
            (Receipt::Unknown, _) => {
                if observed.attempt.is_some() && observed.state == IntentState::Staging {
                    let _registration = store
                        .mutating_work_registry()
                        .map(|registry| registry.register());
                    match ok!(sweep::release_holding(
                        connection,
                        store,
                        &observed,
                        None,
                        sweep::FenceWait::Wait,
                        None,
                        &declared_rows,
                    )
                    .await)
                    {
                        Release::Released | Release::Settled | Release::NotReleased => {}
                        Release::Skipped | Release::NeedsDecision => {
                            // No terminal receipt stands for this request, so nothing replays.
                            return SpokeResult::Ok((Receipt::InFlight, false));
                        }
                    }
                }
            }
            (answer, replayed) => {
                // A replay is the repair path: a call that committed its receipt and then lost the
                // process — or whose metadata row write failed — answers the same receipt and
                // re-runs step 8 here. The flag is `decide`'s: only a terminal receipt that stood
                // on arrival is a replay. A declared path this call could not secure refuses the
                // answer instead of reporting a success whose path is not durable.
                ok!(ensure_metadata_for(connection, store, request, &answer, anchors).await);
                return SpokeResult::Ok((answer, replayed));
            }
        }
    }

    // The guards one write holds from the attempt it installs to the SQL cleanup that releases it.
    // They are passed to `unwind` when it runs, and to the publication job when one is submitted, so
    // no path re-acquires (and self-deadlocks) or drops them before the cleanup needs them.
    let mut held: Option<crate::knowledge::store::StoreOwnership> = None;

    // Steps 2 and 3. §2.1 allocates one fence for **every** target before validation runs, so the
    // two are separate passes: a malformed candidate on target A can never report itself in place
    // of target B's version conflict, and the refusal class does not depend on the input order.
    // A refusal in either pass leaves through I3, because I1 already reserved every target and no
    // attempt exists yet (§2.3 steps 2 and 3).
    let mut fenced = Vec::with_capacity(request.targets.len());
    for target in &request.targets {
        match fence(store, target).await {
            SpokeResult::Ok(fence) => fenced.push(fence),
            SpokeResult::Reject(reject) => {
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return SpokeResult::Reject(reject);
            }
        }
    }
    let mut resolved = Vec::with_capacity(request.targets.len());
    for (index, target) in request.targets.iter().enumerate() {
        let resolution = match validate(store, index, target, &fenced[index]).await {
            SpokeResult::Ok(resolution) => resolution,
            SpokeResult::Reject(reject) => {
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return SpokeResult::Reject(reject);
            }
        };
        resolved.push(resolution);
    }

    // Step 4a: the attempt. Every refusal from here releases through R1/R2/R3.
    let attempt = match super::begin_attempt_owned(store).await {
        Ok(Ok(attempt)) => attempt,
        Ok(Err(error)) => {
            ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
            return SpokeResult::Reject(store_refusal(error, "the attempt"));
        }
        Err(reject) => {
            ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
            return SpokeResult::Reject(reject);
        }
    };

    #[cfg(test)]
    receipt::gate::park_armed(
        store.repository_path(),
        &format!(
            "gate-install:{}/{}",
            request.principal_id, request.request_id
        ),
    );

    // I1′ installs the attempt on the row. A fresh write takes the same guarded update a retry
    // does — `staging → staging` under the sequence this call read, which only this call holds.
    //
    // A row that moved or a refused install leaves this attempt live and unreferenced: the
    // sweeper selects intent rows and can only release the attempt a row names, so an attempt the
    // row does not name is revoked here — never handed to a pass that cannot see it.
    let installed = match intent::retry(
        connection,
        &observed,
        &attempt.credential().0,
        request.lease_expires_at,
        &admitted,
    )
    .await
    {
        SpokeResult::Ok(sequence) => sequence,
        SpokeResult::Reject(reject) => {
            // The guard revokes the uninstalled attempt nonblockingly when it drops here.
            return SpokeResult::Reject(reject);
        }
    };
    // A lost install race is the one interleaving no deterministic fixture can drive — the winner
    // needs the tenant's single connection, which a parked loser holds — so a test arms it here.
    #[cfg(test)]
    let installed = if faults::fires(&format!(
        "gate-lost-install:{}/{}",
        request.principal_id, request.request_id
    )) {
        None
    } else {
        installed
    };
    let Some(sequence) = installed else {
        // The row moved under this call, so nothing will ever release this attempt: revoke it here,
        // before the settlement below, and never hand it to a detached abandon that settlement
        // would then wait on. `revoke` holds the exclusion until the marker is rewritten and
        // releases it before this call's next statement.
        match super::git_job(store, move |_| attempt.revoke()).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                return SpokeResult::Reject(store_refusal(error, "the uninstalled attempt"))
            }
            Err(reject) => return SpokeResult::Reject(reject),
        }
        // The row moved under this call: a concurrent retry, a release or a settlement owns it,
        // so its receipt is the answer. This call's I1 was fresh, so no terminal receipt stood when
        // it arrived: whatever settles here is this call's work, never a replay. `unknown` says no
        // durable record proves this request published — the put boundary refuses it rather than
        // echo the submitted entry.
        return match settle_receipt(connection, store, request, services, anchors).await {
            SpokeResult::Ok(receipt) => SpokeResult::Ok((receipt, false)),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        };
    };
    // Confirmed installation: ownership moves from the guard to the row's recovery path, and the
    // guards the mint job held stay with this write through its publication cleanup.
    let (attempt, ownership) = attempt.install();
    held = Some(ownership);
    observed = advanced(observed, &attempt, sequence);

    #[cfg(test)]
    receipt::gate::park_armed(
        store.repository_path(),
        &format!("gate-stage:{}", request.request_id),
    );

    // Step 4b: the candidates. Each stage job also records that candidate's witness before it
    // returns: the Git write and the SQL witness of the same target are one surviving step, so a
    // cancelled caller can never leave a staged ref without the row that outlives a crash before I2.
    let attribution = attribution(request, &declared);
    let mut candidates = Vec::with_capacity(resolved.len());
    for target in &resolved {
        let document = target.document.clone();
        let path = target.path.clone();
        let bytes = request.targets[target.index].bytes.clone();
        let expected_base = target.base;
        let witness = StagedCommit {
            collection: target.document.collection.clone(),
            entry_id: target.document.entry_id.clone(),
            base: target.head.clone(),
            commit: String::new(),
        };
        // The stage mutates refs, so the tenant ownership travels into the job and comes back with
        // it: a caller that disappears mid-stage cannot empty the drain registry or release the
        // exclusion while the worker still writes the candidate — or its witness.
        let ownership = held
            .take()
            .expect("an installed attempt holds the write's ownership");
        // The witness is SQL on the tenant's one connection, and the lease is taken here — in the
        // frame, before the job — rather than inside it: a blocking take there queues behind every
        // caller already waiting on the handle, and the caller this job blocks is the one that has
        // to run them. It travels into the job with the ownership, so the staged ref and its row
        // stay one surviving step, and it returns to be dropped before the next target.
        let mut lease = match super::acquire(connection).await {
            SpokeResult::Ok(lease) => lease,
            SpokeResult::Reject(reject) => {
                ok!(unwind(
                    connection,
                    store,
                    &observed,
                    Some(ownership),
                    &declared_rows
                )
                .await);
                return SpokeResult::Reject(reject);
            }
        };
        let (staged, ownership, lease) = match super::git_job(store, {
            let attribution = attribution.clone();
            let attempt = attempt.clone();
            let principal = request.principal_id.to_owned();
            let request_id = request.request_id.to_owned();
            let attempt_seq = observed.attempt_seq;
            move |store| {
                let staged = match store.stage_attributed_sync(
                    StageRequest {
                        document: &document,
                        path: &path,
                        bytes: &bytes,
                        expected_base,
                        attempt: &attempt,
                    },
                    &attribution,
                ) {
                    Ok(candidate) => candidate,
                    Err(error) => {
                        return (SpokeResult::Reject(stage_refusal(error)), ownership, lease)
                    }
                };
                #[cfg(test)]
                super::receipt::gate::park_armed(
                    store.repository_path(),
                    &format!("stage-witness:{principal}/{request_id}"),
                );
                let row = StagedCommit {
                    commit: staged.commit.0.clone(),
                    ..witness.clone()
                };
                // The witness is SQL on the lease this job was handed: the worker drives the
                // future on this thread while SQLx runs it on the connection's worker, so the
                // candidate is answerable only once the row is durable and no host round trip is
                // needed.
                let written = mindcore_sqlite::LocalExecutor::run(record_staged_commits_on(
                    &mut lease,
                    &principal,
                    &request_id,
                    attempt_seq,
                    &[row],
                ));
                let answer = match written {
                    SpokeResult::Ok(true) => SpokeResult::Ok(staged),
                    SpokeResult::Ok(false) => SpokeResult::Reject(receipt::internal_reject(
                        "this attempt no longer owns the witness of its own staging",
                    )),
                    SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
                };
                (answer, ownership, lease)
            }
        })
        .await
        {
            Ok(triple) => triple,
            Err(reject) => {
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return SpokeResult::Reject(reject);
            }
        };
        held = Some(ownership);
        drop(lease);
        let candidate = match staged {
            SpokeResult::Ok(candidate) => candidate,
            SpokeResult::Reject(reject) => {
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return SpokeResult::Reject(reject);
            }
        };
        candidates.push(candidate);
    }

    // Step 5: the declared dependencies, once, after the last stage. The check and the revocation
    // a moved set needs are Git work, so they run on the worker that already carries this call's
    // tenant ownership; a second acquisition here would deadlock the call against itself.
    let checked = match super::git_job(store, {
        let observed = observed.clone();
        move |store| deps::check_dependencies_sync(store, &observed)
    })
    .await
    {
        Ok(result) => result,
        Err(reject) => {
            ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
            return SpokeResult::Reject(reject);
        }
    };
    if let SpokeResult::Reject(reject) = checked {
        ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
        return SpokeResult::Reject(reject);
    }

    #[cfg(test)]
    receipt::gate::park_armed(
        store.repository_path(),
        &format!(
            "gate-publish:{}/{}",
            request.principal_id, request.request_id
        ),
    );

    // Step 6: the publish-or-batch choice is the target count, and both take the tenant's
    // publication fence. A failure before the fence releases like every other post-I1 refusal:
    // leaving the attempt installed would keep its claims reserved against every other writer
    // until the lease expires.
    let operation = match operation_id_of(request) {
        SpokeResult::Ok(operation) => operation,
        SpokeResult::Reject(reject) => {
            ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
            return SpokeResult::Reject(reject);
        }
    };
    // A batch decided before the Mind-scoped operation id migration carries its durable decision
    // under the legacy id. Reads follow the existing decision, so the batch is recognized and
    // never decided twice; new batches keep the scoped id.
    let legacy_operation = match operation_id(request.principal_id, request.request_id) {
        Ok(operation) => operation,
        Err(error) => {
            ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
            return SpokeResult::Reject(store_refusal(error, "the legacy operation id"));
        }
    };
    let reads = receipt::ProofReads::Offloaded(store);
    let operation =
        match receipt::decided_operation(&reads, operation, legacy_operation, collection).await {
            SpokeResult::Ok(operation) => operation,
            SpokeResult::Reject(reject) => {
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return SpokeResult::Reject(reject);
            }
        };
    // The fence covers the Git head move only. The tenant's writer exclusion was taken before the
    // attempt was minted and travels with it, so a competing writer stays out until the release's
    // last SQL statement, and the leased connection itself stays with the same accepted job from
    // `BEGIN IMMEDIATE` through that release's SQL.
    #[cfg(test)]
    receipt::gate::park_armed(
        store.repository_path(),
        &format!("gate-fence:{}/{}", request.principal_id, request.request_id),
    );
    // One window covers the fence that opens on the lease: a writer holding SQLite's write lock
    // past it answers the fence's own timeout instead of stalling this call. The moved set is Git,
    // so the single document's is read here, before the fence, and carried into the worker that
    // writes it with that document's receipt on the lease it already holds. The window starts in
    // that worker, when it runs, so an observation, a queued job or a wait for the lease cannot
    // spend it.
    let single = candidates.len() == 1;
    let moves = if single {
        match deps::observe_dependency_moves(store, &observed).await {
            SpokeResult::Ok(moves) => moves,
            // A refused observation is a pre-publication refusal like the ones above: its ordered
            // release runs while the attempt is still this frame's.
            SpokeResult::Reject(reject) => {
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return SpokeResult::Reject(reject);
            }
        }
    } else {
        Vec::new()
    };
    let window = connection.acquire_timeout();
    let (published, release, i2) = {
        // The lease is taken here, in the frame, under the handle's own acquisition deadline. What
        // that wait spends stays spent: the fence behind it gets the remainder, started inside the
        // job, so acquisition plus fence never exceed the one window and a queued job spends none.
        let started = std::time::Instant::now();
        let lease = match connection.acquire_with_timeout(window).await {
            Ok(lease) => lease,
            Err(_) => {
                // Nothing was submitted: the ownership is still this frame's, and no lease was
                // taken, so the unwind takes it back.
                ok!(unwind(connection, store, &observed, held.take(), &declared_rows).await);
                return internal("the tenant's publication fence could not be taken");
            }
        };
        let owned = store.clone();
        let ownership = held
            .take()
            .expect("an installed attempt holds the write's ownership");
        // The worker's own I2 and its release cleanup take the same rows: a crash after the
        // receipt cannot lose them, and a caller that disappears is still covered.
        let declared = declared_rows.clone();
        let guard = PublicationGuard {
            lease,
            ownership,
            fence_window: remaining_fence_window(window, started),
            metadata: declared,
        };
        if let [candidate] = &candidates[..] {
            let attempt = attempt.clone();
            let candidate = candidate.clone();
            let after_commit = Some(Box::new({
                let observed = observed.clone();
                let moves = moves.clone();
                let candidate = candidate.clone();
                move |lease: &mut mindcore_sqlite::ConnectionLease,
                      version: &DocumentVersion,
                      declared: &[(String, KnowledgeEntry)]| {
                    let outcome = Outcome {
                        collection: candidate.document.collection.clone(),
                        entry_id: candidate.document.entry_id.clone(),
                        published: true,
                        version: Some(version.version),
                        commit: Some(candidate.commit.0.clone()),
                        reason: None,
                    };
                    let metadata: Vec<MetadataRow<'_>> = declared
                        .iter()
                        .map(|(collection, entry)| MetadataRow { collection, entry })
                        .collect();
                    settle_publication_i2(lease, &observed, &[outcome], &moves, &metadata)
                }
            }) as PublishedAfterCommit<DocumentVersion>);
            let done = match publish_guarded(
                services,
                store.clone(),
                observed.clone(),
                guard,
                after_commit,
                move || owned.publish_sync(&attempt, &candidate),
            )
            .await
            {
                Ok(done) => done,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            (Published::Single(done.answer), done.release, done.i2)
        } else {
            let operation = operation.clone();
            let attempt = attempt.clone();
            let candidates = candidates.clone();
            let done = match publish_guarded(
                services,
                store.clone(),
                observed.clone(),
                guard,
                None,
                move || {
                    owned.publish_batch_typed_sync(&operation, &attempt, &candidates, None, false)
                },
            )
            .await
            {
                Ok(done) => done,
                Err(reject) => return SpokeResult::Reject(reject),
            };
            (Published::Batch(done.answer), done.release, done.i2)
        }
    };
    // The worker's own I2 answer decides this call: a failed durable write must surface, never hide
    // behind a Git head that moved.
    if let Some(SpokeResult::Reject(reject)) = i2 {
        return SpokeResult::Reject(reject);
    }
    let outcomes = match published {
        Published::Single(Err(error)) => {
            if let Some(SpokeResult::Reject(reject)) = release {
                return SpokeResult::Reject(reject);
            }
            return SpokeResult::Reject(store_refusal(error, "the publication"));
        }
        // A decision already exists for this operation id, so an unsettled batch is completed
        // before the receipt answers. This call's I1 was fresh, so no terminal receipt stood when
        // it arrived: the settlement it runs is its own work, never a replay.
        Published::Batch(Err(KnowledgeError::AlreadyExists(_))) => {
            return match settle_receipt(connection, store, request, services, anchors).await {
                SpokeResult::Ok(receipt) => SpokeResult::Ok((receipt, false)),
                SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
            };
        }
        Published::Batch(Err(error)) => {
            if let Some(SpokeResult::Reject(reject)) = release {
                return SpokeResult::Reject(reject);
            }
            return SpokeResult::Reject(store_refusal(error, "the publication"));
        }
        Published::Batch(Ok(batch)) => {
            #[cfg(test)]
            receipt::gate::park_armed(
                store.repository_path(),
                &format!(
                    "gate-settle:{}/{}",
                    request.principal_id, request.request_id
                ),
            );
            // Step 6b. A busy target leaves the batch decided, so the decision ref read is what
            // separates `settled` from `in_flight`. A decision that is now settled is read back as
            // the **authoritative** outcome: settlement can publish a target this call's pass
            // reported busy, and carrying the stale candidate outcome into I2 would record
            // `incomplete` for a document that has a head — and delete its claim.
            // The settled batch's own row, so the settlement worker submits its I2 itself.
            let decided = match read_intent_in(
                connection,
                collection,
                request.principal_id,
                request.request_id,
            )
            .await
            {
                SpokeResult::Ok(row) => row,
                SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
            };
            ok!(settle_own_batch(
                connection,
                store,
                &operation,
                services,
                decided.as_ref(),
                &declared_rows,
            )
            .await);
            match super::git_job(store, {
                let operation = operation.clone();
                move |store| store.has_batch(&operation)
            })
            .await
            {
                Ok(Ok(false)) => {}
                Ok(Ok(true)) => return SpokeResult::Ok((Receipt::InFlight, false)),
                Ok(Err(error)) => return SpokeResult::Reject(store_refusal(error, "the decision")),
                Err(reject) => return SpokeResult::Reject(reject),
            }
            match super::git_job(store, {
                let operation = operation.clone();
                move |store| store.settled_outcome(&operation)
            })
            .await
            {
                Ok(Ok(Some(record))) => ok!(settled_outcomes(&resolved, &record)),
                Ok(Ok(None)) => batch.outcomes.iter().map(published_outcome).collect(),
                Ok(Err(error)) => {
                    return SpokeResult::Reject(store_refusal(error, "the settled record"))
                }
                Err(reject) => return SpokeResult::Reject(reject),
            }
        }
        Published::Single(Ok(version)) => vec![Outcome {
            collection: candidates[0].document.collection.clone(),
            entry_id: candidates[0].document.entry_id.clone(),
            published: true,
            version: Some(version.version),
            commit: Some(candidates[0].commit.0.clone()),
            reason: None,
        }],
    };

    let state = if outcomes.iter().all(|outcome| outcome.published) {
        ReceiptState::Committed
    } else {
        ReceiptState::Incomplete
    };
    // Step 7: I2. The single document's ran in its publication worker, on the lease that worker held
    // through the commit and before it gave the ownership up; a batch's runs here, and its moved set
    // is observed before this transaction opens so the tenant's single connection is never held
    // across a Git read.
    //
    // §2.3 gives this row `INTERNAL_ERROR`: the commit and the settlement stand, and the answer is
    // the refusal this call got — never a success a caller could not tell from a clean write. The
    // row is repaired by the **next** receipt read, which is why the read-repair path has a real
    // caller; nothing here retries or masks the failure.
    if !single {
        let moves = ok!(deps::observe_dependency_moves(store, &observed).await);
        ok!(terminal(connection, request, state, &outcomes, &moves, anchors).await);
    }
    if candidates.len() == 1 {
        // The discard mutates refs after I2. It runs as one registered cleanup job: the drain
        // registration lives inside the job, so a shutdown or a cancelled caller cannot have the
        // registry empty — and its store lock released — while this discard is still writing.
        let registration = store
            .mutating_work_registry()
            .map(|registry| registry.register());
        let _ = super::git_job(store, {
            let attempt = attempt.clone();
            let _principal = request.principal_id.to_owned();
            let _request_id = request.request_id.to_owned();
            move |store| {
                let _registration = registration;
                #[cfg(test)]
                super::receipt::gate::park_armed(
                    store.repository_path(),
                    &format!("publication-discard:{_principal}/{_request_id}"),
                );
                store.discard_sync(&attempt)
            }
        })
        .await;
    }
    // Step 8: the published documents' metadata rows. The review face admits a document by its
    // disclosure record, and this publish is what gave the document its identity, so the publish
    // ensures one. It runs after I2 — the claim is `published` only then — and outside the
    // publication fence: the row write takes the tenant's write lock, which the fence held for the
    // Git move.
    ok!(ensure_metadata_rows(connection, store, &outcomes, request, anchors).await);
    SpokeResult::Ok((outcome_receipt(state, outcomes), false))
}

/// Step 8 for a receipt that already carries outcomes: the publish is the first write, every replay
/// after it is the repair.
async fn ensure_metadata_for(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    receipt: &Receipt,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<()> {
    match receipt {
        Receipt::Committed(outcomes) | Receipt::Incomplete(outcomes) => {
            ensure_metadata_rows(connection, store, outcomes, request, anchors).await
        }
        Receipt::InFlight | Receipt::Unknown => SpokeResult::Ok(()),
    }
}

/// One document's metadata row, serialized with every publish.
///
/// The fence holds the head read and the row write together, so a background pass and a publish
/// cannot interleave: a stale reader cannot recreate a deleted document's row, and a pass cannot
/// remove the row a republish just earned. The fence's transaction is the row write's own — a second
/// acquire would wait on the connection the fence holds. Idempotent by construction: a live head
/// writes the row (an existing one answers `KNOWLEDGE_ENTRY_ALREADY_EXISTS`), a tombstoned or absent
/// one removes it.
/// What one document's metadata reconciliation did, so a background pass can report it instead of
/// deferring silently.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reconciled {
    /// The row was created, confirmed or removed.
    Done,
    /// The fence was busy past the caller's patience: the document waits for the next pass.
    Skipped,
    /// The head or the row could not be read or written: one document's refusal, retried next pass.
    Failed,
}

pub(crate) async fn reconcile_document_metadata(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    collection: &str,
    entry_id: &str,
    wait: super::sweep::FenceWait,
    key: &str,
) -> Reconciled {
    reconcile_document_metadata_with(connection, store, collection, entry_id, None, wait, key).await
}

/// [`reconcile_document_metadata`] for a call that still holds the declaration: the anchor the
/// write declared is written onto the row this call creates, and onto a row that already exists
/// without one — a backfill that won the race, or a first write that lost the declaration. The
/// anchor is fill-only: the first admitted declaration is the one the document keeps.
pub(crate) async fn reconcile_document_metadata_with(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    collection: &str,
    entry_id: &str,
    source_anchor: Option<SourceAnchor>,
    wait: super::sweep::FenceWait,
    key: &str,
) -> Reconciled {
    // A caller that owes an answer waits; the background pass waits the same patience its
    // settlement does and leaves this document to the next pass, so a held fence never stalls the
    // pass or the daemon's shutdown. The patience is the acquisition deadline: the whole head read
    // and row write run inside one accepted job on one lease.
    let document = DocumentRef {
        collection: collection.to_string(),
        entry_id: entry_id.to_string(),
    };
    let mut metadata_entry = document_metadata_entry(entry_id);
    metadata_entry.source_anchor = source_anchor.clone();
    let collection = collection.to_string();
    let entry_id = entry_id.to_string();
    let key = key.to_owned();
    let patience = match wait {
        super::sweep::FenceWait::Wait => None,
        super::sweep::FenceWait::Skip => Some(super::sweep::SETTLEMENT_FENCE_WAIT),
    };
    // The lease is taken here, in the frame, before the job: a blocking take inside it would queue
    // behind every caller already waiting on the handle, and the caller this job blocks is the one
    // that has to run them. The window travels with it and starts in the job, so neither the wait
    // for the lease nor the host's queue spends the fence a writer holding SQLite's lock answers.
    let window = patience.unwrap_or_else(|| connection.acquire_timeout());
    let started = std::time::Instant::now();
    let mut lease = match connection.acquire_with_timeout(window).await {
        Ok(lease) => lease,
        Err(_) if patience.is_some() => return Reconciled::Skipped,
        Err(_) => return Reconciled::Failed,
    };
    // What the wait for this lease spent stays spent: its fence gets only the remainder, started
    // when the job runs, so the host's queue is free and acquisition plus fence fit one window.
    let fence_window = remaining_fence_window(window, started);
    let answer = super::git_job(store, move |store| {
        let deadline = std::time::Instant::now() + fence_window;
        // The fence holds the head read and the row write together: a stale reader cannot recreate
        // a deleted document's row, and a pass cannot remove the row a republish just earned.
        let fused = lease.fenced_until(
            deadline,
            |fence| {
                let head = match store.head_sync(&document) {
                    Ok(head) => head,
                    Err(_) => return Reconciled::Failed,
                };
                // The key is the caller's own synchronization identity — a write's request id, the
                // pass's tenant root — so a test's park is never met by another test's call.
                #[cfg(test)]
                mindcore_sqlite::LocalExecutor::run(faults::park_metadata(&key));
                #[cfg(not(test))]
                let _ = &key;
                if !entry_id.starts_with(super::split::DOCUMENT_PREFIX) {
                    // Only a reserved-prefix document carries a metadata row: a claim on any other
                    // id owes none, and there is nothing here to create or remove.
                    return Reconciled::Done;
                }
                let deleted = head.as_ref().is_none_or(|head| head.deleted);
                let refused = if deleted {
                    matches!(
                        mindcore_sqlite::LocalExecutor::run(
                            super::review::remove_document_metadata_in(
                                fence,
                                &collection,
                                &entry_id
                            )
                        ),
                        SpokeResult::Reject(_)
                    )
                } else {
                    // The row writer I2 shares: a create, or the declaration's anchor filled onto
                    // a row that is already there without one. A row that already carries a path
                    // keeps the first admitted declaration, the idempotent answer every pass
                    // after the first meets — never a failure.
                    match mindcore_sqlite::LocalExecutor::run(
                        super::review::write_document_metadata_in(
                            fence,
                            &collection,
                            metadata_entry,
                        ),
                    ) {
                        SpokeResult::Ok(()) => false,
                        SpokeResult::Reject(_) => true,
                    }
                };
                // A row that could not be written rolls the fence back; the publish this call made
                // is already the answer it owes.
                if refused {
                    Reconciled::Failed
                } else {
                    Reconciled::Done
                }
            },
            |answer| *answer == Reconciled::Done,
        );
        match fused {
            Ok(answer) => answer,
            // A fence the deadline stopped is the contention a lease it could not take already
            // answers `Skipped` for: nothing moved, and the next pass reads the head again.
            Err(mindcore_sqlite::StoreError::FenceTimeout) if patience.is_some() => {
                Reconciled::Skipped
            }
            // A terminal statement the database did not answer leaves this document to the next
            // pass, on a connection the handle now closes instead of reusing.
            Err(_) => Reconciled::Failed,
        }
    })
    .await;
    match answer {
        Ok(answer) => answer,
        Err(_) => Reconciled::Failed,
    }
}

/// Step 8: ensure each published document has its metadata row.
///
/// The row says nothing the gate decides: the claim stays `published`, the head stays where the
/// publish put it, and the receipt is already written. A document that already has one answers
/// `KnowledgeEntryAlreadyExists` on every publish after the first, so the first write is the only
/// one that creates. A row that still cannot be written is the next write's to ensure when the
/// declaration carried no path; a declaration that did carry one is a claim about the caller's
/// own path, so a row step 8 could not secure refuses the answer — the receipt stays committed and
/// the retry repairs the row. A tombstone keeps none: the document is deleted, and its disclosure
/// record would outlive it.
async fn ensure_metadata_rows(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    outcomes: &[Outcome],
    request: &GateRequest<'_>,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<()> {
    // Test seam: the write's step 8 never runs, so a regression can prove I2 alone kept the row.
    #[cfg(any(test, feature = "test-gates"))]
    if faults::fires(&format!("gate-metadata-skip:{}", request.request_id)) {
        return SpokeResult::Ok(());
    }
    // Each published document takes the anchor its own declaration carried, matched by the
    // document both name: a declaration never lends its anchor to another target's row.
    for outcome in outcomes.iter().filter(|outcome| outcome.published) {
        let source_anchor = anchors
            .iter()
            .find(|anchors| {
                anchors.collection == outcome.collection && anchors.entry_id == outcome.entry_id
            })
            .map(|anchors| anchors.anchor.clone());
        let declared = source_anchor.is_some();
        let reconciled = reconcile_document_metadata_with(
            connection,
            store,
            &outcome.collection,
            &outcome.entry_id,
            source_anchor,
            super::sweep::FenceWait::Wait,
            request.request_id,
        )
        .await;
        // `Wait` never answers `Skipped`: both non-`Done` answers mean the row is still owed.
        match reconciled {
            Reconciled::Done => {}
            Reconciled::Skipped | Reconciled::Failed if declared => {
                return internal("the declared document display path could not be written")
            }
            // A pathless declaration owes no path: its row stays the next write's to ensure, as
            // before, so v1 and pathless publishes inherit no new admission failure.
            Reconciled::Skipped | Reconciled::Failed => {}
        }
    }
    SpokeResult::Ok(())
}

/// The metadata row one published document's declaration earns, when it declared an anchor.
///
/// The row is built for I2, so the declaration is durable in the transaction that makes the
/// receipt terminal; step 8 remains the fallback for a publish whose caller did not carry one.
fn declared_metadata_row(
    collection: &str,
    entry_id: &str,
    anchors: &[DeclaredAnchor],
) -> Option<(String, KnowledgeEntry)> {
    let anchor = anchors
        .iter()
        .find(|anchor| anchor.collection == collection && anchor.entry_id == entry_id)?;
    let mut entry = document_metadata_entry(entry_id);
    entry.source_anchor = Some(anchor.anchor.clone());
    Some((collection.to_owned(), entry))
}

/// The metadata rows a request's declarations earn, before its settlement has outcomes: the rows
/// a batch's own I2 writes with the receipt that proves it.
fn declared_metadata_for(
    targets: &[Target],
    anchors: &[DeclaredAnchor],
) -> Vec<(String, KnowledgeEntry)> {
    targets
        .iter()
        .filter_map(|target| declared_metadata_row(&target.collection, &target.entry_id, anchors))
        .collect()
}

/// The metadata rows of the published outcomes, each matched to its own declaration.
fn declared_metadata_rows(
    outcomes: &[Outcome],
    anchors: &[DeclaredAnchor],
) -> Vec<(String, KnowledgeEntry)> {
    outcomes
        .iter()
        .filter(|outcome| outcome.published)
        .filter_map(|outcome| {
            declared_metadata_row(&outcome.collection, &outcome.entry_id, anchors)
        })
        .collect()
}

/// The row a published document carries: the reserved document type under its own id, with no
/// disclosure narrowing, so review admission reads the document's own record rather than a copy.
fn document_metadata_entry(entry_id: &str) -> KnowledgeEntry {
    KnowledgeEntry {
        adoption_anchor: None,
        body: KnowledgeEntryBody::default(),
        canonical_name: KnowledgeEntryCanonicalName::try_from(entry_id.to_owned())
            .expect("a document id is a non-empty canonical name"),
        created_at: None,
        disclosure: None,
        entry_id: entry_id.to_owned(),
        entry_type: super::split::DOCUMENT_TYPE.to_owned(),
        extensions: Default::default(),
        modules: Default::default(),
        owner: None,
        revision: None,
        schema_version: NonZeroU64::new(1).expect("a non-zero schema version"),
        source_anchor: None,
        status: "confirmed".to_owned(),
        updated_at: None,
    }
}

/// Step 2 for one target: the head, and the create/update/delete rules.
///
/// One read supplies the version, the deleted flag and the commit the attempt stages against, so
/// the fence can never pair a version from one head with a parent from another.
async fn fence(store: &GitDocumentStore, target: &Target) -> SpokeResult<Fenced> {
    let document = DocumentRef {
        collection: target.collection.clone(),
        entry_id: target.entry_id.clone(),
    };
    let label = format!("{}/{}", document.collection, document.entry_id);
    let head = match super::git_job(store, {
        let document = document.clone();
        move |store| store.head_attribution(&document)
    })
    .await
    {
        Ok(Ok(head)) => head,
        Ok(Err(error)) => return SpokeResult::Reject(store_refusal(error, "the head")),
        Err(reject) => return SpokeResult::Reject(reject),
    };
    match (target.base, &head) {
        // A create names no version, so an existing head — a tombstone included — occupies the id.
        (None, Some(_)) => {
            return SpokeResult::Reject(refusal(
                SpokeRejectCode::KnowledgeEntryAlreadyExists,
                format!("a document already exists at {label}"),
                None,
            ))
        }
        (None, None) => {}
        (Some(named), None) => {
            return SpokeResult::Reject(refusal(
                SpokeRejectCode::RevisionConflict,
                format!("{label} has no head, so version {named} does not exist"),
                Some(version_details(&label, named, 0)),
            ))
        }
        (Some(_), Some(head)) if head.head.deleted => {
            return SpokeResult::Reject(refusal(
                SpokeRejectCode::InvalidInput,
                format!("{label} is deleted at version {}", head.head.version),
                Some(details(DOCUMENT_DELETED)),
            ))
        }
        (Some(named), Some(head)) if head.head.version != named => {
            return SpokeResult::Reject(refusal(
                SpokeRejectCode::RevisionConflict,
                format!("{label} is at version {}, not {named}", head.head.version),
                Some(version_details(&label, named, head.head.version)),
            ))
        }
        (Some(_), Some(_)) => {}
    }
    SpokeResult::Ok(Fenced {
        head: head.map(|head| head.commit),
    })
}

/// Step 3 for one target: the two compilations, then the validator over the pair.
async fn validate(
    store: &GitDocumentStore,
    index: usize,
    target: &Target,
    fenced: &Fenced,
) -> SpokeResult<Resolved> {
    let document = DocumentRef {
        collection: target.collection.clone(),
        entry_id: target.entry_id.clone(),
    };
    let parent = match target.base {
        None => None,
        Some(base) => {
            let version = DocumentVersion {
                document: document.clone(),
                version: base,
            };
            let bytes = match super::git_job(store, {
                let version = version.clone();
                move |store| store.blob_sync(&version)
            })
            .await
            {
                Ok(Ok(bytes)) => bytes,
                Ok(Err(error)) => return SpokeResult::Reject(store_refusal(error, "the parent")),
                Err(reject) => return SpokeResult::Reject(reject),
            };
            Some(ParentCompilation {
                version,
                compilation: compiler::compile(&bytes),
            })
        }
    };
    // A tombstone is never byte-compiled: it is the canonical empty compilation, and only its
    // declared lineage would be validated against the parent.
    let candidate = if target.bytes.is_empty() {
        Compilation {
            metadata: None,
            sections: Vec::new(),
            outline: Vec::new(),
            digest: "0".repeat(32),
            violations: Vec::new(),
        }
    } else {
        compiler::compile(&target.bytes)
    };

    // The document-local rules refuse before the validator runs: a dirty compilation never formed
    // a document, so there is no write to judge.
    if !candidate.violations.is_empty() {
        return SpokeResult::Reject(violations_refusal(&document, &candidate.violations));
    }

    let carried = ok!(carried_ids(store, &document).await);
    // `targeted` would come from every retained lineage record naming this document; the store
    // reads records by operation id and this iteration's request declares no manifest, so no
    // record can name a target of this write.
    let history = IdHistory {
        carried,
        targeted: Vec::new(),
    };
    let named = [NamedDocument {
        document: &document,
        parent: parent.as_ref(),
        candidate: &candidate,
    }];
    let validation = validator::validate_write(&WriteCandidate {
        document: &document,
        expected_path: None,
        compilation: &candidate,
        parent: parent.as_ref(),
        manifest: None,
        named_documents: &named,
        id_history: &history,
    });
    if !validation.violations.is_empty() {
        return SpokeResult::Reject(violations_refusal(&document, &validation.violations));
    }

    SpokeResult::Ok(Resolved {
        path: candidate
            .metadata
            .as_ref()
            .map_or_else(String::new, |metadata| metadata.canonical_path.clone()),
        document,
        base: target.base,
        head: fenced.head.clone(),
        index,
    })
}

/// Every section id an ancestor version of `document` carried, oldest first, deduplicated.
///
/// `lineage-validator.md`'s supplier row: `changes()` oldest first, `blob()` each version, compile
/// with the same compiler. The cost is linear in the chain, which is the input the rule needs; a
/// cache would have to be invalidated on every head advance.
async fn carried_ids(store: &GitDocumentStore, document: &DocumentRef) -> SpokeResult<Vec<String>> {
    let changes = match super::git_job(store, {
        let document = document.clone();
        move |store| store.changes_sync(&document)
    })
    .await
    {
        Ok(Ok(changes)) => changes,
        // A create has no history at all.
        Ok(Err(KnowledgeError::NotFound(_))) => return SpokeResult::Ok(Vec::new()),
        Ok(Err(error)) => return SpokeResult::Reject(store_refusal(error, "the history")),
        Err(reject) => return SpokeResult::Reject(reject),
    };
    let mut carried = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for change in changes {
        let version = DocumentVersion {
            document: document.clone(),
            version: change.version,
        };
        let bytes = match super::git_job(store, {
            let version = version.clone();
            move |store| store.blob_sync(&version)
        })
        .await
        {
            Ok(Ok(bytes)) => bytes,
            Ok(Err(error)) => return SpokeResult::Reject(store_refusal(error, "the history")),
            Err(reject) => return SpokeResult::Reject(reject),
        };
        for section in compiler::compile(&bytes).sections {
            if seen.insert(section.id.clone()) {
                carried.push(section.id);
            }
        }
    }
    SpokeResult::Ok(carried)
}

/// The host-attested tuple the commit carries (§3.1).
fn attribution(request: &GateRequest<'_>, declared: &[Dependency]) -> Attribution {
    Attribution {
        principal: request.principal_id.to_string(),
        session: request.session_id.to_string(),
        request_id: request.request_id.to_string(),
        digest: request.request_digest.to_string(),
        tool: request.tool.to_string(),
        compiler: compiler::VERSION.to_string(),
        dependencies: declared
            .iter()
            .map(|dependency| TrailerDependency {
                collection: dependency.collection.clone(),
                entry_id: dependency.entry_id.clone(),
                version: dependency.version,
            })
            .collect(),
    }
}

/// The single document's I2, on the lease its publication worker still holds.
///
/// The Git half — the moved set — was observed before the fence opened, so this is SQL only and
/// needs no second acquisition of the connection the worker is holding.
fn settle_publication_i2(
    lease: &mut mindcore_sqlite::ConnectionLease,
    intent: &WriteIntent,
    outcomes: &[Outcome],
    moves: &[DependencyMove],
    metadata: &[MetadataRow<'_>],
) -> SpokeResult<()> {
    let state = receipt::terminal_state(outcomes);
    // The single document's own I2 site, keyed apart from the batch step-7 one: a test that arms
    // this failure proves it ran here, and not in the receipt path a batch takes instead.
    #[cfg(test)]
    if faults::fires(&format!(
        "gate-i2-single:{}/{}",
        intent.principal_id, intent.request_id
    )) {
        return internal("the receipt transaction failed");
    }
    match mindcore_sqlite::LocalExecutor::run(receipt::settle_proven_with_metadata_on(
        lease, intent, state, outcomes, moves, metadata,
    )) {
        SpokeResult::Ok(_) => SpokeResult::Ok(()),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The row as it stands after I1′ installed this attempt.
fn advanced(mut row: WriteIntent, attempt: &AttemptCredential, sequence: i64) -> WriteIntent {
    row.attempt = Some(attempt.0.clone());
    row.attempt_seq = sequence;
    row.state = IntentState::Staging;
    row
}

/// Transaction I2 for this write's outcomes (§2.1 step 7).
async fn terminal(
    connection: &mindcore_sqlite::ConnectionHandle,
    request: &GateRequest<'_>,
    state: ReceiptState,
    outcomes: &[Outcome],
    moves: &[DependencyMove],
    anchors: &[DeclaredAnchor],
) -> SpokeResult<()> {
    let published = claim_targets(outcomes, true);
    let unpublished = claim_targets(outcomes, false);
    let findings: Vec<FindingRow<'_>> = outcomes
        .iter()
        .filter(|outcome| outcome.published)
        .filter_map(|outcome| {
            Some(FindingRow {
                principal_id: request.principal_id,
                request_id: request.request_id,
                document_collection: &outcome.collection,
                document_entry_id: &outcome.entry_id,
                document_version: outcome.version?,
                document_commit: outcome.commit.as_deref()?,
            })
        })
        .collect();
    let encoded = match serde_json::to_string(outcomes) {
        Ok(encoded) => encoded,
        Err(_) => return internal("the write outcomes could not be encoded"),
    };
    #[cfg(test)]
    if faults::fires(&format!(
        "gate-i2:{}/{}",
        request.principal_id, request.request_id
    )) {
        return internal("the receipt transaction failed");
    }
    let settlement_collection = request
        .targets
        .first()
        .map(|target| target.collection.as_str())
        .unwrap_or("");
    // The published documents' declared metadata, written with the receipt that proves them.
    let metadata = declared_metadata_rows(outcomes, anchors);
    let metadata_rows: Vec<MetadataRow<'_>> = metadata
        .iter()
        .map(|(collection, entry)| MetadataRow { collection, entry })
        .collect();
    ok!(settle_intent_with_metadata(
        connection,
        &Settlement {
            collection: settlement_collection,
            principal_id: request.principal_id,
            request_id: request.request_id,
            receipt: state,
            outcomes: &encoded,
            published: &published,
            unpublished: &unpublished,
            findings: &findings,
            moves,
        },
        &metadata_rows,
    )
    .await);
    SpokeResult::Ok(())
}

/// The release every refusal after I1 leaves through (R1/R2/R3, §2.3).
///
/// A release that itself refuses replaces the caller's refusal: the row is then in a state only a
/// person can explain, and the sweeper's log names it.
async fn unwind(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    observed: &WriteIntent,
    held: Option<crate::knowledge::store::StoreOwnership>,
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<()> {
    match sweep::release_holding(
        connection,
        store,
        observed,
        held,
        sweep::FenceWait::Wait,
        None,
        metadata,
    )
    .await
    {
        SpokeResult::Ok(_) => SpokeResult::Ok(()),
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// The receipt, with a decided-but-unsettled batch completed first (§2.4).
///
/// The decider never mutates: the settlement is the store's, and the receipt write it enables is
/// I2. A caller's own replay therefore completes its batch instead of waiting for a sweeper pass.
///
/// `InFlight` is answered for two different facts — a live attempt, and a decided batch — so the
/// answer alone does not say whether this request owns a decision. Every in-flight answer
/// therefore takes [`settle_receipt`], which asks that question before any settlement runs; there
/// is no path from this function to an unscoped pass.
async fn decide(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<(Receipt, bool)> {
    let collection = request
        .targets
        .first()
        .map(|target| target.collection.as_str())
        .unwrap_or("");
    // The receipt that stood when this call arrived decides the replay flag, and `written` keeps a
    // read repair this call ran from counting as one that stood before it.
    let (arrival, arrival_written) = ok!(receipt::receipt_with(
        connection,
        store,
        collection,
        request.principal_id,
        request.request_id,
    )
    .await);
    match arrival {
        // A decided-but-unsettled batch this call completes answers terminal: the settlement is
        // this call's own work, so it is not a replay.
        Receipt::InFlight => SpokeResult::Ok((
            ok!(settle_receipt(connection, store, request, services, anchors).await),
            false,
        )),
        answer => {
            let replayed = matches!(answer, Receipt::Committed(_) | Receipt::Incomplete(_))
                && !arrival_written;
            SpokeResult::Ok((answer, replayed))
        }
    }
}

/// Complete a decided batch, when this operation owns one, and answer the receipt (§2.4).
async fn settle_receipt(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    request: &GateRequest<'_>,
    services: &HostServices,
    anchors: &[DeclaredAnchor],
) -> SpokeResult<Receipt> {
    let collection = request
        .targets
        .first()
        .map(|target| target.collection.as_str())
        .unwrap_or("");
    // Foreground replay mutates Git and SQL: register before the decision probes and hold the
    // entry through the settlement's SQL cleanup.
    let _registration = store
        .mutating_work_registry()
        .map(|registry| registry.register());
    if let SpokeResult::Ok(operation) = operation_id_of(request) {
        // A batch decided before the operation id moved keeps its decision under the legacy id;
        // this replay owns it only when its record names this Mind, and it must be the operation
        // this pass settles so the replay answers terminal instead of waiting for a sweep.
        let operation = match operation_id(request.principal_id, request.request_id) {
            Ok(legacy) => {
                let reads = receipt::ProofReads::Offloaded(store);
                match receipt::decided_operation(&reads, operation, legacy, collection).await {
                    SpokeResult::Ok(operation) => operation,
                    // A replay decision probe that did not finish keeps its own refusal: it is
                    // never replaced with an operation-id context sentence.
                    SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
                }
            }
            Err(_) => operation,
        };
        // The replay's own row, so the settlement worker submits its I2 itself — with the
        // declarations this call still holds, exactly as the first attempt's settlement would.
        let decided = match read_intent_in(
            connection,
            collection,
            request.principal_id,
            request.request_id,
        )
        .await
        {
            SpokeResult::Ok(row) => row,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let declared = declared_metadata_for(&request.targets, anchors);
        ok!(settle_own_batch(
            connection,
            store,
            &operation,
            services,
            decided.as_ref(),
            &declared,
        )
        .await);
    }
    // The settlement this replay may run registers itself, together with the tenant's writer
    // exclusion, inside the surviving cleanup job (`settle_tenant`/`sweep::release`); no entry is
    // held in this frame, so a cancelled caller cannot drain the registry early. The post-R1
    // reproof a release window needs lives in that same cleanup, not here.
    let answer = receipt::receipt(
        connection,
        store,
        collection,
        request.principal_id,
        request.request_id,
    )
    .await;
    // The receipt a decided batch answers owes the same rows a fresh publish does.
    if let SpokeResult::Ok(receipt) = &answer {
        ok!(ensure_metadata_for(connection, store, request, receipt, anchors).await);
    }
    answer
}

/// Run the tenant's settlement pass under the publication fence, but only once this operation is
/// known to hold a decision.
///
/// `settle_pending` walks every decision in the tenant, so calling it for a request that owns none
/// would let an unrelated decided batch advance its heads on this caller's replay. The point read
/// of this operation's decision ref is what makes the pass this request's business; a request
/// without one gets no pass at all, and its in-flight answer stands.
///
/// The pass moves heads, so it takes the fence: a guarded write's head check and commit see one
/// head whether a publish, a retry or a sweep settles. The foreground replay waits for the fence;
/// a background pass that cannot take it skips and leaves the decision to the next pass.
///
/// shortcut: the pass itself still covers every decision, because §2.4 calls for one
/// `settle_pending()` once the replayed request owns a pending decision; upgrade when a
/// per-operation settlement entry point exists on the store.
async fn settle_own_batch(
    connection: &mindcore_sqlite::ConnectionHandle,
    store: &GitDocumentStore,
    operation: &OperationId,
    services: &HostServices,
    decided: Option<&WriteIntent>,
    metadata: &[(String, KnowledgeEntry)],
) -> SpokeResult<()> {
    // The second replay probe: a worker that did not finish keeps its own refusal. Only the
    // authoritative `Ok(false)` means "this operation owns no decision"; a refusal is never read as
    // one, and its exact message/details travel unchanged.
    let has_decision = super::git_job(store, {
        let operation = operation.clone();
        move |store| store.has_batch(&operation)
    })
    .await;
    match has_decision {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return SpokeResult::Ok(()),
        Ok(Err(error)) => return SpokeResult::Reject(store_refusal(error, "the decision")),
        Err(reject) => return SpokeResult::Reject(reject),
    }
    // A settlement failure is this call's answer: the decision's I2 row did not stand, so a
    // success receipt here would hide a failed durable write from the caller. The settled Git
    // record is not an answer either — the next read repairs the row.
    match super::sweep::settle_tenant(
        connection,
        store,
        super::sweep::FenceWait::Wait,
        services,
        decided.map(|row| (operation.clone(), row.clone())),
        metadata,
    )
    .await
    {
        Ok(_) => SpokeResult::Ok(()),
        Err(reject) => SpokeResult::Reject(reject),
    }
}

/// The settled record's outcomes, in the intent's target order (§2.3).
///
/// The record is the decision; the candidate outcomes are only what one pass observed. A target
/// the record publishes is reported published at the record's version and commit, and a target it
/// leaves unpublished is reported at its own reason — so I2 never records a document as missing
/// while the store holds its head.
fn settled_outcomes(resolved: &[Resolved], record: &SettledRecord) -> SpokeResult<Vec<Outcome>> {
    let mut outcomes = Vec::with_capacity(resolved.len());
    for target in resolved {
        let found = record.outcomes.iter().find(|outcome| {
            outcome.collection == target.document.collection
                && outcome.entry_id == target.document.entry_id
                && outcome.published
        });
        let outcome = match found {
            Some(published) => Outcome {
                collection: published.collection.clone(),
                entry_id: published.entry_id.clone(),
                published: true,
                version: Some(published.version),
                commit: published.commit.clone(),
                reason: None,
            },
            None => {
                let Some(unpublished) = record.outcomes.iter().find(|outcome| {
                    outcome.collection == target.document.collection
                        && outcome.entry_id == target.document.entry_id
                }) else {
                    return internal("the settled record names no outcome for a declared target");
                };
                Outcome {
                    collection: unpublished.collection.clone(),
                    entry_id: unpublished.entry_id.clone(),
                    published: false,
                    version: None,
                    commit: None,
                    reason: unpublished
                        .reason
                        .clone()
                        .or_else(|| Some("not_found".to_string())),
                }
            }
        };
        outcomes.push(outcome);
    }
    SpokeResult::Ok(outcomes)
}

/// A stage's refusal: a missing attempt marker is §2.3's "revoked or missing attempt".
///
/// The store answers `NotFound("attempt")` for a marker it never issued, which at this boundary is
/// the same fact as a revoked one — the attempt cannot publish — so it carries the same wire
/// spelling. Every other `NotFound` keeps its own mapping.
fn stage_refusal(error: KnowledgeError) -> SpokeReject {
    match error {
        KnowledgeError::NotFound(what) if what == "attempt" => refusal(
            SpokeRejectCode::RevisionConflict,
            "the stage: the attempt marker does not exist",
            Some(details(ATTEMPT_REVOKED)),
        ),
        other => store_refusal(other, "the stage"),
    }
}

fn outcome_receipt(state: ReceiptState, outcomes: Vec<Outcome>) -> Receipt {
    match state {
        ReceiptState::Committed => Receipt::Committed(outcomes),
        ReceiptState::Incomplete => Receipt::Incomplete(outcomes),
    }
}

/// One batch outcome in the receipt's shape (§2.3).
fn published_outcome(outcome: &PublishOutcome) -> Outcome {
    match outcome {
        PublishOutcome::Published {
            document,
            version,
            commit,
        } => Outcome {
            collection: document.collection.clone(),
            entry_id: document.entry_id.clone(),
            published: true,
            version: Some(*version),
            commit: Some(commit.0.clone()),
            reason: None,
        },
        PublishOutcome::Unpublished { document, reason } => Outcome {
            collection: document.collection.clone(),
            entry_id: document.entry_id.clone(),
            published: false,
            version: None,
            commit: None,
            reason: Some(
                match reason {
                    UnpublishedReason::HeadMoved => "head_moved",
                    UnpublishedReason::RefBusy => "ref_busy",
                    UnpublishedReason::NotFound => "not_found",
                }
                .to_string(),
            ),
        },
    }
}

fn claim_targets(outcomes: &[Outcome], published: bool) -> Vec<ClaimTarget<'_>> {
    outcomes
        .iter()
        .filter(|outcome| outcome.published == published)
        .map(|outcome| ClaimTarget {
            collection: &outcome.collection,
            entry_id: &outcome.entry_id,
        })
        .collect()
}

/// The request id's byte domain (§1.1), refused before any statement runs.
fn request_id_domain(request_id: &str) -> SpokeResult<()> {
    let bytes = request_id.len();
    if (1..=128).contains(&bytes) {
        return SpokeResult::Ok(());
    }
    SpokeResult::Reject(refusal(
        SpokeRejectCode::InvalidInput,
        format!("the request id is {bytes} bytes; the domain is 1 to 128"),
        Some(details(REQUEST_ID_REQUIRED)),
    ))
}

/// §3.2's grammar over the host-attested tuple, before anything is staged.
///
/// A host-derived value is in grammar by construction, so this names a caller fault rather than
/// admitting a commit whose trailers could not round-trip.
fn attribution_grammar(request: &GateRequest<'_>) -> SpokeResult<()> {
    for value in [
        request.principal_id,
        request.session_id,
        request.tool,
        compiler::VERSION,
    ] {
        let bytes = value.as_bytes();
        let bad = bytes.is_empty()
            || bytes.len() > 256
            || bytes.iter().any(|byte| matches!(byte, b'\r' | b'\n' | 0))
            || bytes.first() == Some(&b' ')
            || bytes.last() == Some(&b' ');
        if bad {
            return unencodable("an attribution scalar");
        }
    }
    let digest = request.request_digest.as_bytes();
    if digest.len() != 64
        || !digest
            .iter()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
    {
        return unencodable("the request digest");
    }
    SpokeResult::Ok(())
}

fn unencodable<T>(what: &str) -> SpokeResult<T> {
    SpokeResult::Reject(refusal(
        SpokeRejectCode::InvalidInput,
        format!("{what} is outside its trailer grammar"),
        Some(details(ATTRIBUTION_UNENCODABLE)),
    ))
}

fn intent_target(target: &Target) -> IntentTarget {
    IntentTarget {
        collection: target.collection.clone(),
        entry_id: target.entry_id.clone(),
    }
}

/// The principal-qualified operation id every batch lookup is addressed by (§2.5).
fn operation_id_of(request: &GateRequest<'_>) -> SpokeResult<crate::knowledge::store::OperationId> {
    let collection = request
        .targets
        .first()
        .map(|target| target.collection.as_str())
        .unwrap_or("");
    match operation_id(
        request.principal_id,
        &intent::operation_request_id(collection, request.request_id),
    ) {
        Ok(operation) => SpokeResult::Ok(operation),
        Err(error) => internal(format!(
            "the write operation id could not be formed: {error}"
        )),
    }
}

/// §3.2's label rule, checked here rather than only in the wire split.
///
/// The gate is the typed-port entry (authority §3.4), so it owns the rule its own callers rely on:
/// a target that does not start with the reserved prefix is a half-labelled write, and refusing it
/// here is what keeps the rule true for the next caller instead of only for the split above it.
fn label_grammar(request: &GateRequest<'_>) -> SpokeResult<()> {
    for target in &request.targets {
        if let Some(reject) = label_refusal(&target.entry_id) {
            return SpokeResult::Reject(reject);
        }
    }
    SpokeResult::Ok(())
}

/// §3.2's label rule for one entry id, in the shape both entries answer it with.
///
/// One rule, two readers: the wire split answers it before it opens a tenant, and the gate answers
/// it for every typed-port caller. A separate copy in either place would be a rule that can drift.
pub(crate) fn label_refusal(entry_id: &str) -> Option<SpokeReject> {
    if entry_id.starts_with(DOCUMENT_PREFIX) {
        return None;
    }
    Some(refusal(
        SpokeRejectCode::InvalidInput,
        format!("a {DOCUMENT_TYPE} entry id must start with {DOCUMENT_PREFIX}"),
        Some(details(DOCUMENT_LABEL_INVALID)),
    ))
}

/// The refusal for a put that published nothing and holds no receipt.
///
/// `unknown` is what the decider answers when no durable record proves this request published, so
/// echoing the submitted entry would report a write that moved no head as a success. Nothing
/// published through this request, which is exactly what makes the same request id safe to resend.
pub(crate) fn unsettled<T>() -> SpokeResult<T> {
    SpokeResult::Reject(refusal(
        SpokeRejectCode::RevisionConflict,
        "nothing was published for this request and it holds no receipt; resend it",
        Some(details(WRITE_UNSETTLED)),
    ))
}

/// §2.3's mapping for one step's document-store refusal.
fn store_refusal(error: KnowledgeError, step: &str) -> SpokeReject {
    // A blocking job that did not finish keeps the host's own refusal, details included.
    if let Some(reject) = error.host_blocking_refusal() {
        return reject;
    }
    match error {
        KnowledgeError::AttemptRevoked => refusal(
            SpokeRejectCode::RevisionConflict,
            format!("{step}: the attempt was released"),
            Some(details(ATTEMPT_REVOKED)),
        ),
        KnowledgeError::StagingExpired => refusal(
            SpokeRejectCode::InvalidInput,
            format!("{step}: the staging credential no longer resolves"),
            Some(details(STAGING_EXPIRED)),
        ),
        KnowledgeError::StaleBase {
            document,
            expected,
            current,
        } => refusal(
            SpokeRejectCode::RevisionConflict,
            format!("{step}: {document} moved from version {expected} to {current}"),
            Some(version_details(&document, expected, current)),
        ),
        KnowledgeError::AlreadyExists(document) => refusal(
            SpokeRejectCode::KnowledgeEntryAlreadyExists,
            format!("{step}: a document already exists at {document}"),
            None,
        ),
        // The code-only `INVALID_INPUT` §2.3 names for a malformed document: the store's text says
        // which rule, and a `reason` member would claim a wire reason this case has none.
        KnowledgeError::InvalidDocument(message) => refusal(
            SpokeRejectCode::InvalidInput,
            format!("{step}: {message}"),
            None,
        ),
        other => SpokeReject {
            code: SpokeRejectCode::InternalError,
            message: format!("{step}: {other}"),
            details: None,
        },
    }
}

/// Every violated rule with the byte range it is anchored at (AC1).
fn violations_refusal(document: &DocumentRef, violations: &[Violation]) -> SpokeReject {
    let mut map = Map::new();
    map.insert(
        "document".to_string(),
        Value::String(format!("{}/{}", document.collection, document.entry_id)),
    );
    map.insert(
        "violations".to_string(),
        Value::Array(
            violations
                .iter()
                .map(|violation| {
                    let mut named = Map::new();
                    named.insert(
                        "rule".to_string(),
                        Value::String(violation.rule.to_string()),
                    );
                    named.insert("start".to_string(), Value::from(violation.span.start));
                    named.insert("end".to_string(), Value::from(violation.span.end));
                    named.insert(
                        "message".to_string(),
                        Value::String(violation.message.clone()),
                    );
                    Value::Object(named)
                })
                .collect(),
        ),
    );
    refusal(
        SpokeRejectCode::InvalidInput,
        format!(
            "the write violates {} rule(s) of {}/{}",
            violations.len(),
            document.collection,
            document.entry_id
        ),
        Some(map),
    )
}

/// The two versions §2.3's fence refusal names.
fn version_details(document: &str, declared: u64, current: u64) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("document".to_string(), Value::String(document.to_string()));
    map.insert("declared_version".to_string(), Value::from(declared));
    map.insert("current_version".to_string(), Value::from(current));
    map
}

fn details(reason: &str) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("reason".to_string(), Value::String(reason.to_string()));
    map
}

fn refusal(
    code: SpokeRejectCode,
    message: impl Into<String>,
    details: Option<Map<String, Value>>,
) -> SpokeReject {
    SpokeReject {
        code,
        message: message.into(),
        details,
    }
}

fn internal<T>(message: impl Into<String>) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InternalError, message, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_spi::knowledge::DocumentStore;
    use mindcore_sqlite::entry::reserve_claim_row;
    use mindcore_sqlite::{TenantAuthorities, TenantDb};
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use tempfile::TempDir;

    const PRINCIPAL: &str = "peer.acme";
    const SESSION: &str = "1733020800000000000-1";
    const COLLECTION: &str = "mind_wren";
    const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
    const PATH_A: &str = "docs/spec.a";

    struct Fixture {
        _temp: TempDir,
        authorities: Arc<TenantAuthorities>,
        repos: Arc<crate::spoke::entry::TenantRepos>,
        db: Arc<TenantDb>,
        store: Arc<GitDocumentStore>,
    }

    async fn fixture() -> Fixture {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let db = expect_ok(authorities.for_tenant("acme").await, "acme");
        // The fixture composes the one host its calls are made with: the store, the cache and the
        // services a test passes to `write` must be the same composition.
        let repos = Arc::new(
            crate::spoke::entry::TenantRepos::new(Arc::clone(&authorities))
                .with_host_services(bare_services().clone()),
        );
        let store = expect_ok(repos.for_tenant("acme").await, "acme's store");
        expect_ok(activation::activate(&db.connection).await, "activation");
        Fixture {
            _temp: temp,
            authorities,
            repos,
            db,
            store,
        }
    }

    /// The fixture over a cache composed with `services`: every store it opens inherits them.
    async fn fixture_with_services(services: HostServices) -> Fixture {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let db = expect_ok(authorities.for_tenant("acme").await, "acme");
        let repos = Arc::new(
            crate::spoke::entry::TenantRepos::new(Arc::clone(&authorities))
                .with_host_services(services),
        );
        let store = expect_ok(repos.for_tenant("acme").await, "acme's store");
        expect_ok(activation::activate(&db.connection).await, "activation");
        Fixture {
            _temp: temp,
            authorities,
            repos,
            db,
            store,
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    fn expect_reject<T>(result: SpokeResult<T>, context: &str) -> SpokeReject {
        match result {
            SpokeResult::Ok(_) => panic!("{context}: expected a refusal"),
            SpokeResult::Reject(reject) => reject,
        }
    }

    impl Fixture {
        /// The tenant's one connection, leased for one fixture statement: the temporary lease
        /// returns to the handle when the statement it drives ends.
        async fn lease(&self) -> mindcore_sqlite::ConnectionLease {
            self.db
                .connection
                .acquire()
                .await
                .expect("the tenant's connection")
        }
    }

    /// Q01-AC2: a normal labelled write stages, publishes and reads on the host's worker — the
    /// hand-off is not reserved for the replay and settlement paths.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_labelled_write_runs_its_git_jobs_on_the_host_worker() {
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let awaiting = std::thread::current().id();
        let bytes = document("spec.a", "first", "the gate is shut");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-worker-write",
            request_digest: &digest(7),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &bytes)],
            dependencies: None,
            lease_expires_at: LEASE,
        };

        let receipt =
            match super::write(&fixture.db.connection, &fixture.store, &request, &services).await {
                SpokeResult::Ok(receipt) => receipt,
                SpokeResult::Reject(reject) => panic!("the write: {reject:?}"),
            };
        assert!(matches!(receipt, Receipt::Committed(_)), "{receipt:?}");
        assert!(head(&fixture, "spec.a").await.is_some(), "the head moved");

        let ran = ran_on.lock().expect("worker record");
        assert!(
            !ran.is_empty(),
            "the write ran its Git jobs on the host's worker"
        );
        assert!(
            ran.iter().all(|id| *id != awaiting),
            "every Git job ran off the awaiting task: {ran:?}"
        );
        assert!(
            ran.len() >= 5,
            "a create stages, publishes and reads the head, the attempt and the decision: {ran:?}"
        );
    }

    /// Q01-AC17: the fence is completed by the host's completion hook, never by the worker's own
    /// runtime. The fixture's workers are plain `std::thread`s; the composed executor is the only
    /// runtime, and a normal publication commits through it and hands the tenant's one connection
    /// back before the call returns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publication_completes_through_the_host_completion_hook() {
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let bytes = document("spec.a", "first", "the gate is shut");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-completion-hook",
            request_digest: &digest(9),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &bytes)],
            dependencies: None,
            lease_expires_at: LEASE,
        };

        let receipt =
            match super::write(&fixture.db.connection, &fixture.store, &request, &services).await {
                SpokeResult::Ok(receipt) => receipt,
                SpokeResult::Reject(reject) => panic!("the write: {reject:?}"),
            };
        assert!(matches!(receipt, Receipt::Committed(_)), "{receipt:?}");
        assert!(head(&fixture, "spec.a").await.is_some(), "the head moved");
        assert!(
            !ran_on.lock().expect("worker record").is_empty(),
            "the publication ran on the host's worker"
        );
        // The worker committed the fence through the host executor, so the connection is back.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the fence after the publication",
        );
        drop(fence);
    }

    /// Q01-AC13, Q01-AC10: an ordinary publication's fence is owned by the submitted job, so
    /// cancelling the waiting call releases nothing; the worker's own rollback then hands the
    /// tenant's one connection back. Both publication branches publish through this same seam.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_publication_keeps_its_fence_until_the_worker_completes_it() {
        use std::time::Duration;

        let fixture = fixture().await;
        let connection = fixture.db.connection.clone();
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let fence = expect_ok(
            crate::spoke::entry::acquire(&connection).await,
            "the publication fence",
        );
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion: fixture.store.acquire_writer_exclusion().await,
            },
        };
        let awaiting = tokio::spawn(async move {
            crate::spoke::entry::fenced_job(
                &services,
                guard,
                || Ok::<(), mindcore_spi::knowledge::KnowledgeError>(()),
                None,
                std::time::Instant::now() + std::time::Duration::from_secs(5),
            )
            .await
        });
        assert!(
            gate.wait_started(Duration::from_secs(5)),
            "the publication job was submitted"
        );
        awaiting.abort();
        let _ = awaiting.await;

        // The caller is gone; the fence is not: the worker still owns it.
        assert!(
            tokio::time::timeout(
                Duration::from_millis(100),
                crate::spoke::entry::acquire(&connection)
            )
            .await
            .is_err(),
            "a cancelled publication released the fence under its worker"
        );

        gate.release();
        // The worker rolls its own transaction back, so the connection comes back.
        let fence = expect_ok(
            tokio::time::timeout(
                Duration::from_secs(5),
                crate::spoke::entry::acquire(&connection),
            )
            .await
            .expect("the worker ended and released the connection"),
            "the fence after the job",
        );
        drop(fence);
    }

    /// QC2/Q01: a settlement worker whose caller vanished before its job ran rolls the fence back
    /// and must not run its post-commit step — there is no commit for that receipt to describe.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_settlement_worker_skips_its_after_commit_step() {
        let fixture = fixture().await;
        let connection = fixture.db.connection.clone();
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let fence = expect_ok(
            crate::spoke::entry::acquire(&connection).await,
            "the settlement fence",
        );
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion: fixture.store.acquire_writer_exclusion().await,
            },
        };
        let after_commit_ran = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Arc::clone(&after_commit_ran);
        let awaiting = tokio::spawn(async move {
            crate::spoke::entry::fenced_job(
                &services,
                guard,
                || Ok::<(), mindcore_spi::knowledge::KnowledgeError>(()),
                Some(Box::new(
                    move |_lease: &mut mindcore_sqlite::ConnectionLease| {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                    },
                )),
                std::time::Instant::now() + std::time::Duration::from_secs(5),
            )
            .await
        });
        assert!(
            gate.wait_started(std::time::Duration::from_secs(5)),
            "the settlement job was submitted"
        );
        awaiting.abort();
        let _ = awaiting.await;
        gate.release();
        let fence = expect_ok(
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::spoke::entry::acquire(&connection),
            )
            .await
            .expect("the worker ended and released the connection"),
            "the fence after the cancelled settlement",
        );
        drop(fence);
        assert!(
            !after_commit_ran.load(std::sync::atomic::Ordering::SeqCst),
            "a cancelled settlement worker ran its post-commit step"
        );
    }

    /// Q01-AC28/AC33/AC31: a real single/batch write cancelled inside its publication worker must
    /// keep the fence until rollback and SQL release finish, then return the connection.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_single_and_batch_publication_cancellation() {
        for count in [1_usize, 2_usize] {
            let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
            let fixture = fixture_with_services(services.clone()).await;
            let request_id = format!("req-cancel-publish-{count}");
            let key = format!("publication-worker:{request_id}");
            let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
            root_gate.arm(&key);

            let connection = fixture.db.connection.clone();
            let write_store = fixture.store.clone();
            let write_services = services.clone();
            let request_id_for_write = request_id.clone();
            let writing = tokio::spawn(async move {
                let bytes: Vec<Vec<u8>> = (0..count)
                    .map(|index| document(&format!("spec.{index}"), "first", "cancelled"))
                    .collect();
                let targets: Vec<Target> = bytes
                    .iter()
                    .enumerate()
                    .map(|(index, bytes)| target(&format!("spec.{index}"), None, bytes))
                    .collect();
                let digest = digest(10 + count as u8);
                super::write(
                    &connection,
                    &write_store,
                    &GateRequest {
                        principal_id: PRINCIPAL,
                        session_id: SESSION,
                        request_id: &request_id_for_write,
                        request_digest: &digest,
                        tool: "knowledge-port",
                        targets,
                        dependencies: None,
                        lease_expires_at: LEASE,
                    },
                    &write_services,
                )
                .await
            });

            let key_for_wait = key.clone();
            let root_for_wait = fixture.store.repository_path().to_path_buf();
            tokio::task::spawn_blocking(move || {
                receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
            })
            .await
            .expect("the park waiter");
            writing.abort();
            let _ = writing.await;

            assert!(
                tokio::time::timeout(
                    std::time::Duration::from_millis(100),
                    crate::spoke::entry::acquire(&fixture.db.connection),
                )
                .await
                .is_err(),
                "a cancelled publication released the fence under its worker"
            );

            root_gate.release(&key);
            let fence = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::spoke::entry::acquire(&fixture.db.connection),
            )
            .await
            .expect("the worker ended and released the connection");
            let fence = match fence {
                SpokeResult::Ok(fence) => fence,
                SpokeResult::Reject(reject) => panic!("the fence after cancellation: {reject:?}"),
            };
            drop(fence);

            // The fence returns before SQL release finishes: wait for the worker's typed
            // Release result, which is recorded only after the erased completion returns.
            let trace = tokio::time::timeout(std::time::Duration::from_secs(5), async {
                loop {
                    if let Some(trace) = publication_trace::take(&request_id) {
                        break trace;
                    }
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the worker finished SQL release");
            assert!(
                trace.cancelled,
                "the worker did not observe the caller's cancellation: {trace:?}"
            );
            assert!(
                trace.answer_ok && !trace.already_exists,
                "the fresh publication did not answer as expected: {trace:?}"
            );
            assert!(
                trace.completion_ok,
                "the fence did not complete, so SQL release was skipped: {trace:?}"
            );
            assert!(
                trace.release.is_some(),
                "the worker did not finish SQL release: {trace:?}"
            );
        }
    }

    /// Q01-AC34: a single-slot host worker finishes the whole publication cleanup without
    /// resubmitting to the queue it is running on. A nested submission would be queued behind the
    /// job that waits for it, so this fixture hangs instead of passing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn saturated_worker_cleanup_does_not_resubmit_to_same_queue() {
        let services = crate::spoke::entry::host_fixture::single_slot();
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = "req-saturated-worker";
        let key = format!("publication-worker:{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "saturated");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(21),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the park waiter");
        writing.abort();
        let _ = writing.await;

        root_gate.release(&key);
        let trace = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(trace) = publication_trace::take(request_id) {
                    break trace;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the single worker finished its own cleanup");
        assert!(
            trace.cancelled,
            "the worker missed the cancellation: {trace:?}"
        );
        assert!(
            trace.completion_ok,
            "the fence did not complete, so cleanup was skipped: {trace:?}"
        );
        assert!(
            trace.release.is_some(),
            "the worker did not finish the release: {trace:?}"
        );
    }

    /// Q01-AC34/AC38: one worker and a current-thread completion executor still finish the whole
    /// cleanup. The worker blocks on the host's executor, so the cleanup may neither queue a Git
    /// job behind itself nor hold the connection the executor needs.
    #[tokio::test(flavor = "current_thread")]
    async fn cleanup_sequence_single_worker_saturated_current_thread() {
        let services = crate::spoke::entry::host_fixture::single_slot_on(
            crate::spoke::entry::host_fixture::current_completion(),
        );
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = "req-current-thread-cleanup";
        let key = format!("publication-worker:{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "current thread");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(22),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the park waiter");
        writing.abort();
        let _ = writing.await;

        root_gate.release(&key);
        let trace = tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(trace) = publication_trace::take(request_id) {
                    break trace;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the current-thread host finished its own cleanup");
        assert!(
            trace.cancelled,
            "the worker missed the cancellation: {trace:?}"
        );
        assert!(
            trace.completion_ok,
            "the fence did not complete, so cleanup was skipped: {trace:?}"
        );
        assert!(
            trace.release.is_some(),
            "the worker did not finish the release: {trace:?}"
        );
    }

    /// Q01-AC38: a competing writer waits for the SQL unwind, not for the fence rollback.
    ///
    /// The publication worker is parked inside its cleanup with the fence already completed and
    /// keeps the writer exclusion to that cleanup's last statement. The competing writer holds a
    /// connection of its own, so the parked lease cannot be what holds it: only the exclusion can,
    /// which is what this regression pins — a writer that entered on the rollback alone would run
    /// beside the unwind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn competing_waits_for_sql_unwind_not_just_rollback() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let root = fixture.store.repository_path().to_path_buf();
        let root_gate = receipt::gate::RootGuard::new(&root);
        let worker_key = "publication-worker:req-competing";
        let unwind_key = format!("release:{PRINCIPAL}:req-competing");
        root_gate.arm(worker_key);
        root_gate.arm(&unwind_key);

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let first = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "competing");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-competing",
                    request_digest: &digest(31),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });
        let root_for_wait = root.clone();
        let worker_for_wait = worker_key.to_string();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &worker_for_wait)
        })
        .await
        .expect("the park waiter");
        first.abort();
        let _ = first.await;
        root_gate.release(worker_key);

        // The worker rolls the fence back and enters its cleanup.
        let unwind = root.clone();
        let unwind_for_wait = unwind_key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&unwind, &unwind_for_wait)
        })
        .await
        .expect("the cleanup park waiter");

        // An independent activated authority database lets `second` contend on the tenant's
        // writer exclusion without double-opening the same SQLite authority file in-process.
        let competing_dir = TempDir::new().expect("a competing authority directory");
        let competing_store =
            mindcore_sqlite::MindStore::open(&competing_dir.path().join("authority.sqlite3"))
                .await
                .expect("a competing authority store");
        let connection = competing_store.connection();
        expect_ok(
            crate::spoke::entry::activation::activate(&connection).await,
            "activate the competing authority store",
        );
        let second_store = fixture.store.clone();
        let second_services = services.clone();
        let mut second = tokio::spawn(async move {
            let bytes = document("spec.b", "first", "competing");
            super::write(
                &connection,
                &second_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-competing-2",
                    request_digest: &digest(32),
                    tool: "knowledge-port",
                    targets: vec![target("spec.b", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &second_services,
            )
            .await
        });
        // The gate the competing writer has to pass is held for the whole park: a probe that
        // acquires it cannot, and a probe that could would release it again on drop.
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(50),
                fixture.store.acquire_writer_exclusion()
            )
            .await
            .is_err(),
            "the parked cleanup released the tenant's writer exclusion"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(150), &mut second)
                .await
                .is_err(),
            "a competing writer entered while the SQL unwind was still running"
        );
        root_gate.release(&unwind_key);
        let second = tokio::time::timeout(std::time::Duration::from_secs(10), second)
            .await
            .expect("the competing writer was released by the unwind")
            .expect("the competing write task");
        assert!(
            matches!(second, SpokeResult::Ok(Receipt::Committed(_))),
            "the competing write completed after the unwind: {second:?}"
        );
        assert!(
            head(&fixture, "spec.b").await.is_some(),
            "the competing writer moved its own head"
        );
    }

    /// Q01-AC34/AC38: a rejected submission runs the same ordered cleanup through `abandon`.
    ///
    /// The host refuses the job before running it; the fence, the installed intent and the tenant's
    /// writer exclusion travel to the host's executor, which rolls the fence back, prepares the
    /// release, runs its Git segment and finishes in SQL. Nothing is left reserved.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejected_cleanup_owns_exclusion_until_sql_finish() {
        use std::any::Any;
        use std::sync::atomic::{AtomicBool, Ordering};

        use mindcore_spi::{
            Blocking, BlockingJoin, BlockingOutcome, DeadlineTimer, HostServices, Timer,
        };

        struct Pending;
        impl Timer for Pending {
            fn sleep(&self, _duration: std::time::Duration) -> DeadlineTimer {
                DeadlineTimer::new(Box::pin(std::future::pending()))
            }
        }
        /// Serves the write's earlier jobs, then refuses the publication submission.
        struct Switched {
            refuse: Arc<AtomicBool>,
        }
        impl Blocking for Switched {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                if self.refuse.load(Ordering::SeqCst) {
                    // The host refuses the submission: the job never runs and its guard is
                    // abandoned through the completion seam.
                    return BlockingOutcome::new(Box::pin(std::future::ready(Err(
                        BlockingJoin::new(Box::new(())),
                    ))));
                }
                let (send, recv) = tokio::sync::oneshot::channel();
                std::thread::spawn(move || {
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .map_err(BlockingJoin::new);
                    let _ = send.send(outcome);
                });
                // The outcome is awaited, never `recv`-blocked: the awaiting task must yield while
                // the worker runs, or a job that hands SQL to this runtime could never be served.
                BlockingOutcome::new(Box::pin(async move {
                    match recv.await {
                        Ok(outcome) => outcome,
                        Err(_) => Err(BlockingJoin::new(Box::new(()))),
                    }
                }))
            }
        }

        let fixture = fixture().await;
        let refuse = Arc::new(AtomicBool::new(false));
        // A host composed the way production is: a worker that is not a runtime thread, and a
        // completion executor of its own (an inline job on the caller's runtime would make the
        // worker's SQL hand-off wait on the very runtime it is blocking).
        let services = HostServices::new(
            Arc::new(Pending),
            Arc::new(Switched {
                refuse: Arc::clone(&refuse),
            }),
        )
        .with_completion(crate::spoke::entry::host_fixture::host_completion());
        let store = (*fixture.store)
            .clone()
            .with_host_services(services.clone());
        let request_id = "req-rejected-cleanup";
        let park = format!("gate-fence:{PRINCIPAL}/{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&park);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "rejected");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(33),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });
        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let park_for_wait = park.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &park_for_wait)
        })
        .await
        .expect("the park waiter");
        refuse.store(true, Ordering::SeqCst);
        root_gate.release(&park);

        let refused = writing.await.expect("the refused write task");
        let reject = expect_reject(refused, "the refused submission");
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );

        let mut observed = None;
        for _ in 0..500 {
            if let Some(row) = read_intent(&fixture, request_id).await {
                if row.state == IntentState::Released {
                    observed = Some(row);
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let row = observed.expect("the abandoned cleanup released the intent");
        let attempt = row
            .attempt
            .clone()
            .expect("the refused job installed an attempt");
        assert_eq!(
            fixture
                .store
                .attempt_state(&attempt)
                .expect("attempt state"),
            Some(crate::knowledge::store::AttemptState::Revoked),
            "the abandoned cleanup revoked the attempt it installed"
        );
        let claim = expect_ok(
            mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, "spec.a").await,
            "the claim",
        );
        assert!(claim.is_none(), "the reservation was released by I3");
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "the refused publication moved no head"
        );
    }

    /// Q01-AC28: an attempt whose caller disappears before installation is revoked by the worker.
    /// The typed observer carries the real id, so the regression never parses Git refs or predicts
    /// the credential.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn canceled_attempt_is_revoked_before_install() {
        let fixture = fixture().await;
        let before: std::collections::BTreeSet<_> = fixture
            .store
            .attempt_states()
            .expect("attempt states")
            .into_iter()
            .map(|observation| observation.attempt_id)
            .collect();
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services)
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let worker_store = store.clone();
        let beginning =
            tokio::spawn(
                async move { crate::spoke::entry::begin_attempt_owned(&worker_store).await },
            );
        assert!(
            gate.wait_started(std::time::Duration::from_secs(5)),
            "the begin-attempt job was submitted"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the mint job registers before it runs"
        );
        beginning.abort();
        let _ = beginning.await;
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "cancelling the caller leaves the mint job's registration"
        );
        gate.release();

        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            drained,
            "the cancelled mint worker did not finish after release"
        );

        // The registration is dropped after the in-job discard, so a drained registry is the
        // happens-before boundary that makes the attempt's Revoked state visible. Waiting for the
        // first sighting of the row races the worker and can observe it Live.
        let states = fixture.store.attempt_states().expect("attempt states");
        let added: Vec<_> = states
            .into_iter()
            .filter(|observation| !before.contains(&observation.attempt_id))
            .collect();
        assert!(!added.is_empty(), "the cancelled attempt was created");
        assert!(
            added.iter().all(|observation| {
                observation.state == crate::knowledge::store::AttemptState::Revoked
            }),
            "the cancelled attempt stayed live: {added:?}"
        );
    }

    /// A registry that counts live mutating workers, for the attempt/cleanup ownership fixtures.
    struct CountingRegistry {
        live: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl mindcore_spi::MutatingWorkRegistry for CountingRegistry {
        fn register(&self) -> mindcore_spi::WorkerRegistration {
            let live = Arc::clone(&self.live);
            live.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            mindcore_spi::WorkerRegistration::new(Box::new(move || {
                live.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            }))
        }
    }

    /// Q01-AC48/AC52: a mint result that is never installed (the ready/install cancellation window)
    /// revokes its credential with the tenant ownership still held, then releases both.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_uninstalled_ready_attempt_is_revoked_and_releases_its_ownership() {
        let fixture = fixture().await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (services, _gate) = crate::spoke::entry::host_fixture::threaded();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services)
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let attempt = match crate::spoke::entry::begin_attempt_owned(&store).await {
            Ok(Ok(attempt)) => attempt,
            Ok(Err(error)) => panic!("the attempt: {error}"),
            Err(reject) => panic!("the attempt: {reject:?}"),
        };
        let id = attempt.credential().0.clone();
        // The caller keeps the ready result and never installs it.
        // The uninstalled attempt's revocation and exclusion are handed to the host executor. The
        // settlement below therefore waits for that exclusion; it is not released synchronously
        // by this drop, and no path here may re-acquire it while the detached cleanup owns it.
        drop(attempt);
        let mut revoked = false;
        for _ in 0..500 {
            if store.attempt_state(&id).expect("marker")
                == Some(crate::knowledge::store::AttemptState::Revoked)
            {
                revoked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(revoked, "the uninstalled attempt was revoked");
        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(drained, "the ownership released after the revocation");
    }

    /// Q01-AC47: the second replay probe — the `has_batch` read `settle_own_batch` makes after the
    /// receipt decider — keeps a host refusal instead of reading it as "no decision".
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_second_replay_probe_keeps_a_host_refusal() {
        let fixture = fixture().await;
        let services = crate::spoke::entry::host_fixture::failing();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let operation = operation_id(PRINCIPAL, "req-second-probe").expect("an operation id");
        let refusal = expect_reject(
            settle_own_batch(
                &fixture.db.connection,
                &store,
                &operation,
                &services,
                None,
                &[],
            )
            .await,
            "the second probe",
        );
        assert_eq!(refusal.code, SpokeRejectCode::InternalError);
        assert_eq!(
            refusal.message,
            "the host blocking service failed to finish a job"
        );
        let details = refusal.details.expect("the fixed details");
        assert_eq!(
            details.get("kind").and_then(|value| value.as_str()),
            Some("blocking_join_failed")
        );
        assert_eq!(
            details.get("retry_class").and_then(|value| value.as_str()),
            Some("retryable")
        );
    }

    /// Q01-AC49/AC52: a settlement bundle the host never starts is abandoned whole — rollback
    /// first, ownership after — so the exclusion is never released before the fence is rolled back,
    /// and the tenant stays writable afterwards.
    ///
    /// The completion seam is controlled here: it hands the abandonment closure to the test instead
    /// of running it, so the rollback can be paused. While it is unrun the tenant exclusion must
    /// still be taken (the ownership has not been released ahead of the rollback); running it rolls
    /// the fence back and only then releases the ownership.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_rejected_settlement_bundle_rolls_back_before_releasing_its_ownership() {
        use std::any::Any;
        use std::sync::mpsc::Receiver;

        use mindcore_spi::{
            Blocking, BlockingJoin, BlockingOutcome, Completion, HostServices, Timer,
        };

        type Abandonment = Box<dyn FnOnce() + Send + 'static>;

        struct Pending;
        impl Timer for Pending {
            fn sleep(&self, _duration: std::time::Duration) -> mindcore_spi::DeadlineTimer {
                mindcore_spi::DeadlineTimer::new(Box::pin(std::future::pending()))
            }
        }
        /// A worker that never starts the job: the bundle reaches the abandonment owner.
        struct Dropping;
        impl Blocking for Dropping {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                drop(job);
                BlockingOutcome::new(Box::pin(std::future::ready(Err(BlockingJoin::new(
                    Box::new(()),
                )))))
            }
        }
        /// Parks the abandonment closure for the test, and answers nothing else.
        struct Held {
            cleanup: std::sync::Mutex<Option<std::sync::mpsc::Sender<Abandonment>>>,
        }
        impl Completion for Held {
            fn complete(
                &self,
                _task: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>,
            ) -> Result<(), BlockingJoin> {
                Err(BlockingJoin::new(Box::new("unused")))
            }
            fn complete_erased(
                &self,
                _task: std::pin::Pin<
                    Box<dyn std::future::Future<Output = Box<dyn Any + Send>> + Send + 'static>,
                >,
            ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
                Err(BlockingJoin::new(Box::new("unused")))
            }
            fn abandon(&self, cleanup: Abandonment) {
                let sender = self
                    .cleanup
                    .lock()
                    .expect("the abandonment slot")
                    .as_ref()
                    .expect("the test holds a receiver")
                    .clone();
                sender.send(cleanup).expect("the test keeps its receiver");
            }
        }

        let fixture = fixture().await;
        let (sender, cleanup): (std::sync::mpsc::Sender<Abandonment>, Receiver<Abandonment>) =
            std::sync::mpsc::channel();
        let services = HostServices::new(Arc::new(Pending), Arc::new(Dropping)).with_completion(
            Arc::new(Held {
                cleanup: std::sync::Mutex::new(Some(sender)),
            }),
        );
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let job_ran = Arc::clone(&ran);
        let exclusion = store.acquire_writer_exclusion().await;
        let fence = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the settlement fence",
        );
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion,
            },
        };
        let refused = crate::spoke::entry::fenced_job(
            &services,
            guard,
            move || {
                job_ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok::<(), KnowledgeError>(())
            },
            None,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .await;
        assert!(refused.is_err(), "the host refused the settlement");
        assert_eq!(
            ran.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the work never ran"
        );

        // The abandonment owner holds the whole bundle: while the rollback has not run, the tenant
        // exclusion is still taken, so nothing may release it ahead of the rollback.
        assert!(
            tokio::time::timeout(
                std::time::Duration::from_millis(150),
                store.acquire_writer_exclusion(),
            )
            .await
            .is_err(),
            "the ownership was released before the rollback ran"
        );
        let cleanup = tokio::task::spawn_blocking(move || {
            let cleanup = cleanup.recv().expect("the abandonment closure");
            cleanup();
        });
        tokio::time::timeout(std::time::Duration::from_secs(5), cleanup)
            .await
            .expect("the rollback ran")
            .expect("the abandonment thread");

        // Only now is the ownership released, and the connection the fence held is back.
        let exclusion = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            store.acquire_writer_exclusion(),
        )
        .await
        .expect("the finished abandonment released the exclusion");
        drop(exclusion);
        let mut recovered = None;
        for _ in 0..500 {
            match crate::spoke::entry::acquire(&fixture.db.connection).await {
                SpokeResult::Ok(fence) => {
                    recovered = Some(fence);
                    break;
                }
                SpokeResult::Reject(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
            }
        }
        assert!(
            recovered.is_some(),
            "the abandoned fence returned its connection"
        );
    }

    /// Q01-AC46: a direct gate call validates its own composition before it writes anything.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_direct_gate_call_refuses_two_host_compositions() {
        let fixture = fixture().await;
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        // The store keeps the fixture's bare composition; the caller names another one.
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-mixed-gate",
            request_digest: &digest(51),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let refusal = expect_reject(
            super::write(&fixture.db.connection, &fixture.store, &request, &services).await,
            "the mixed gate",
        );
        assert_eq!(refusal.code, SpokeRejectCode::InternalError);
        assert_eq!(
            refusal.message,
            "the assembly cannot serve two host compositions"
        );
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "a refused assembly writes nothing"
        );
    }

    /// Q01-AC61: the single-document publication's discard mutates refs after I2; its drain
    /// registration lives inside the job, so a cancelled caller or a shutdown cannot release the
    /// store lock while the discard is still writing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publication_discard_keeps_its_registration_until_it_finishes() {
        let fixture = fixture().await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let services = bare_services().clone();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone())
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let key = format!("publication-discard:{PRINCIPAL}/req-discard");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document(PATH_A, "part", "A.");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-discard",
                    request_digest: &digest(81),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });
        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the discard seam");
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the discard job holds the drain registration"
        );
        writing.abort();
        let _ = writing.await;
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "cancelling the caller does not release the discard's registration"
        );
        root_gate.release(&key);
        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(drained, "the registration drained with the discard");
        let row = row(&fixture, "req-discard").await;
        assert_eq!(
            row.state,
            IntentState::Settled,
            "the publication's I2 stands: {:?}",
            row.state
        );
    }

    /// Q01-AC62: the mint's result is **ready in the channel** and the caller never polls it — the
    /// worker signals after it sent the value, and only then is the untouched future dropped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_ready_but_unpolled_mint_result_revokes_on_drop() {
        use std::any::Any;

        use mindcore_spi::{Blocking, BlockingJoin, BlockingOutcome, HostServices, Timer};

        struct Pending;
        impl Timer for Pending {
            fn sleep(&self, _duration: std::time::Duration) -> mindcore_spi::DeadlineTimer {
                mindcore_spi::DeadlineTimer::new(Box::pin(std::future::pending()))
            }
        }
        /// Runs the job, sends its answer, and only then tells the test the answer is ready. The
        /// first call waits for the test's one-shot release before sending, so the answer cannot
        /// arrive before the first poll observes `Pending`; later calls run immediately.
        struct Ready {
            ready: std::sync::mpsc::Sender<()>,
            release: std::sync::Mutex<Option<std::sync::mpsc::Receiver<()>>>,
        }
        impl Blocking for Ready {
            fn call(
                &self,
                job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                let release = self.release.lock().expect("the release slot").take();
                let (send, recv) = tokio::sync::oneshot::channel();
                let ready = self.ready.clone();
                std::thread::spawn(move || {
                    if let Some(release) = release {
                        let _ = release.recv();
                    }
                    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
                        .map_err(BlockingJoin::new);
                    let _ = send.send(outcome);
                    let _ = ready.send(());
                });
                BlockingOutcome::new(Box::pin(async move {
                    match recv.await {
                        Ok(outcome) => outcome,
                        Err(_) => Err(BlockingJoin::new(Box::new(()))),
                    }
                }))
            }
        }

        let fixture = fixture().await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (ready, ready_rx) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let services = HostServices::new(
            Arc::new(Pending),
            Arc::new(Ready {
                ready,
                release: std::sync::Mutex::new(Some(release_rx)),
            }),
        )
        .with_completion(crate::spoke::entry::host_fixture::host_completion());
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services)
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));

        let mut beginning = Box::pin(crate::spoke::entry::begin_attempt_owned(&store));
        let waker = std::task::Waker::noop();
        let mut context = std::task::Context::from_waker(waker);
        assert!(
            matches!(
                std::future::Future::poll(beginning.as_mut(), &mut context),
                std::task::Poll::Pending
            ),
            "the mint is in flight"
        );
        release.send(()).expect("the one-shot release");
        // The worker sent the answer: it is ready, and this future has not been polled since.
        tokio::task::spawn_blocking(move || {
            ready_rx
                .recv_timeout(std::time::Duration::from_secs(5))
                .expect("the worker's answer is ready")
        })
        .await
        .expect("the ready signal");
        assert!(
            live.load(std::sync::atomic::Ordering::SeqCst) == 1,
            "the mint's ownership is held while its answer sits unconsumed"
        );
        drop(beginning);

        let mut revoked = false;
        for _ in 0..500 {
            let markers = attempt_refs(&fixture);
            if let Some(marker) = markers.last().and_then(|path| path.file_name()) {
                let marker = marker.to_str().expect("the attempt name");
                if fixture.store.attempt_state(marker).expect("the marker")
                    == Some(crate::knowledge::store::AttemptState::Revoked)
                {
                    revoked = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(revoked, "the unconsumed ready result revoked its attempt");
        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(drained, "the ownership drained after the revocation");
    }

    /// Q01-AC37/AC52 window two: a real `gate::write` is cancelled while its `intent::retry` is
    /// **pending**. A second connection holds the authority write lock; the retry signals that it
    /// entered its statement and blocks there; only then is the caller aborted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_write_cancelled_during_its_install_retry_revokes_the_attempt() {
        let fixture = fixture().await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        // The fixture's own composition: a direct gate call validates it (AC46).
        let services = bare_services().clone();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone())
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let key = format!("gate-install:{PRINCIPAL}/req-retry-cancel");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document(PATH_A, "part", "A.");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-retry-cancel",
                    request_digest: &digest(62),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });
        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the park waiter");
        let before = row(&fixture, "req-retry-cancel").await;

        let authority: String =
            sqlx::query_scalar("SELECT file FROM pragma_database_list WHERE name = 'main'")
                .fetch_one(&mut *fixture.lease().await)
                .await
                .expect("the authority database path");
        use sqlx::Connection as _;
        let mut external_writer = sqlx::sqlite::SqliteConnection::connect_with(
            &sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&authority)
                .busy_timeout(std::time::Duration::from_secs(5)),
        )
        .await
        .expect("an external writer connection");
        sqlx::query("BEGIN IMMEDIATE")
            .execute(&mut external_writer)
            .await
            .expect("the competing write lock");
        root_gate.release(&key);
        assert!(
            intent::retry_probe::wait_entered(
                "req-retry-cancel",
                std::time::Duration::from_secs(5)
            ),
            "the write entered intent::retry"
        );
        intent::retry_probe::take("req-retry-cancel");
        assert!(
            !writing.is_finished(),
            "the retry is pending on the held write lock"
        );
        writing.abort();
        let _ = sqlx::query("ROLLBACK").execute(&mut external_writer).await;
        let _ = external_writer.close().await;
        let _ = writing.await;
        // Read the committed/uninstalled state on a read-only connection: the abort may have
        // closed the tenant's own handle.
        let reader = mindcore_sqlite::MindStore::open_read_only(std::path::Path::new(&authority))
            .await
            .expect("a read-only observer");
        let observer = reader.connection();

        let mut revoked = false;
        for _ in 0..500 {
            let markers = attempt_refs(&fixture);
            if let Some(marker) = markers.last().and_then(|path| path.file_name()) {
                let marker = marker.to_str().expect("the attempt name");
                if fixture.store.attempt_state(marker).expect("the marker")
                    == Some(crate::knowledge::store::AttemptState::Revoked)
                {
                    revoked = true;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(revoked, "the cancelled retry revoked its attempt");
        // The abort left the caller's `BEGIN` unobserved, so the tenant's own handle closed on
        // the dropped lease; the row is read on the second connection.
        let after = row_on(&observer, "req-retry-cancel").await;
        assert!(
            after.attempt.is_none(),
            "the aborted retry installed nothing: {:?}",
            after.attempt
        );
        assert_eq!(after.attempt_seq, before.attempt_seq);
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "nothing published"
        );
        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(drained, "the ownership released after the revocation");
    }

    /// Q01-AC57: a caller cancelled after the stage's Git write still gets its witness row, because
    /// the witness SQL runs inside the same surviving stage job while the guards are held.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stage_cancelled_before_the_witness_still_records_it() {
        let fixture = fixture().await;
        let services = bare_services().clone();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let key = format!("stage-witness:{PRINCIPAL}/req-witness");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document(PATH_A, "part", "A.");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-witness",
                    request_digest: &digest(71),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });
        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the park waiter");
        // The Git stage has landed; the witness row has not been written yet. The stage job holds
        // the tenant's single connection, so both observations read the second one.
        let observer = observer(&fixture).await;
        let staged_before: Vec<_> = expect_ok(
            mindcore_sqlite::entry::read_staged_commits(
                &observer,
                PRINCIPAL,
                "req-witness",
                COLLECTION,
                "spec.a",
            )
            .await,
            "the witness",
        );
        assert!(
            staged_before.is_empty(),
            "the witness is written by the job, after this seam"
        );
        writing.abort();
        root_gate.release(&key);
        let _ = writing.await;

        let mut recorded = Vec::new();
        for _ in 0..500 {
            if let SpokeResult::Ok(rows) = mindcore_sqlite::entry::read_staged_commits(
                &observer,
                PRINCIPAL,
                "req-witness",
                COLLECTION,
                "spec.a",
            )
            .await
            {
                if !rows.is_empty() {
                    recorded = rows;
                    break;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            !recorded.is_empty(),
            "the surviving stage job wrote the witness after the caller disappeared"
        );
    }

    /// Q01-AC63: a decided batch's I2 is submitted by the settlement owner — the entry a replay of
    /// that batch reaches (`settle_receipt` -> `settle_own_batch`) — so a caller cancelled once the
    /// Git settlement returned still gets the durable receipt.
    ///
    /// A decided-but-unproven intent cannot be built deterministically from the public store: the
    /// decision is written together with the heads (step 10/11 of the batch), so a replay of one
    /// always proves the publication and repairs instead of settling. This fixture therefore takes
    /// the settlement path where it is observable — the gate's own `settle_own_batch`, the same
    /// function a replay calls — and aborts at the I2 seam the settlement owner submits.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_settled_batch_still_writes_its_i2_when_the_caller_is_cancelled() {
        let fixture = fixture().await;
        let services = bare_services().clone();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        let i2_key = format!("settle-i2:{PRINCIPAL}/req-batch");
        root_gate.arm(&i2_key);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let first = document(PATH_A, "part", "A.");
            let second = document("docs/spec.b", "part", "B.");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-batch",
                    request_digest: &digest(72),
                    tool: "knowledge-port",
                    targets: vec![
                        target("spec.a", None, &first),
                        target("spec.b", None, &second),
                    ],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });
        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = i2_key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the I2 seam waiter");
        // The settlement worker holds the tenant's single connection while it is parked here.
        let observer = observer(&fixture).await;
        let before = row_on(&observer, "req-batch").await;
        assert!(
            before.receipt.is_none(),
            "the I2 has not been written yet: {:?}",
            before.receipt
        );
        writing.abort();
        root_gate.release(&i2_key);
        let _ = writing.await;

        let mut receipt = None;
        for _ in 0..500 {
            let row = row_on(&observer, "req-batch").await;
            if row.receipt.is_some() {
                receipt = Some(row.receipt);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            receipt.is_some(),
            "the settlement owner wrote the decided row's I2 after the caller was cancelled"
        );
    }

    /// PR #163 must-fix: the post-commit step is gated on the fence **committing**. A rollback also
    /// "completes"; a failed settlement must roll back and submit no I2.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_rolled_back_settlement_never_runs_its_i2() {
        let fixture = fixture().await;
        let services = bare_services().clone();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let job_ran = Arc::clone(&ran);
        let fence = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the settlement fence",
        );
        let exclusion = store.acquire_writer_exclusion().await;
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion,
            },
        };
        let (settled, completion) = crate::spoke::entry::fenced_job(
            &services,
            guard,
            move || {
                Err::<(), KnowledgeError>(KnowledgeError::ProviderFailed("settle failed".into()))
            },
            Some(Box::new(move |_: &mut mindcore_sqlite::ConnectionLease| {
                job_ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            })),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .await
        .expect("the submission");
        assert!(
            settled.expect("the settlement ran").is_err(),
            "the settlement failed"
        );
        assert!(completion.is_ok(), "the rollback completed");
        assert_eq!(
            ran.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a rolled-back settlement never submits its I2"
        );
        // The rolled-back fence returned its connection and the tenant is writable.
        let again = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the fence after the rollback",
        );
        drop(again);
        let exclusion = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            store.acquire_writer_exclusion(),
        )
        .await
        .expect("the ownership released after the rollback");
        drop(exclusion);
    }

    /// PR #163 must-fix, cancellation half: a settlement whose caller is gone commits nothing, so
    /// the fence rolls back and no I2 is submitted.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_cancelled_settlement_rolls_back_without_its_i2() {
        let fixture = fixture().await;
        let (services, gate) = crate::spoke::entry::host_fixture::gated();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let job_ran = Arc::clone(&ran);
        let fence = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the settlement fence",
        );
        let exclusion = store.acquire_writer_exclusion().await;
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion,
            },
        };
        let settling = tokio::spawn(async move {
            crate::spoke::entry::fenced_job(
                &services,
                guard,
                || Ok::<(), KnowledgeError>(()),
                Some(Box::new(move |_: &mut mindcore_sqlite::ConnectionLease| {
                    job_ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                })),
                std::time::Instant::now() + std::time::Duration::from_secs(5),
            )
            .await
        });
        assert!(
            gate.wait_started(std::time::Duration::from_secs(5)),
            "the settlement job was submitted"
        );
        settling.abort();
        let _ = settling.await;
        // The job runs after the gate opens, with its caller already gone.
        gate.release();
        let mut frontier = None;
        for _ in 0..500 {
            match crate::spoke::entry::acquire(&fixture.db.connection).await {
                SpokeResult::Ok(fence) => {
                    frontier = Some(fence);
                    break;
                }
                SpokeResult::Reject(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
            }
        }
        assert!(frontier.is_some(), "the cancelled settlement rolled back");
        assert_eq!(
            ran.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a cancelled settlement never submits its I2"
        );
    }

    /// Q01-AC22: a host that refuses a protected fence before running it releases the fence
    /// through `Completion::abandon` on its own executor, never on the submitting thread, and the
    /// connection is usable afterwards.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn rejected_protected_fence_uses_nonblocking_abandon() {
        use std::any::Any;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::task::{Context, Waker};

        use mindcore_spi::{
            Blocking, BlockingJoin, BlockingOutcome, Completion, DeadlineTimer, HostServices, Timer,
        };

        struct Pending;
        impl Timer for Pending {
            fn sleep(&self, _duration: std::time::Duration) -> DeadlineTimer {
                DeadlineTimer::new(Box::pin(std::future::pending()))
            }
        }
        /// Refuses submission the way a lazy host must: loudly, before accepting the job.
        struct Rejecting;
        impl Blocking for Rejecting {
            fn call(
                &self,
                _job: Box<dyn FnOnce() -> Box<dyn Any + Send> + Send>,
            ) -> BlockingOutcome<Box<dyn Any + Send>> {
                panic!("this host refuses the submission");
            }
        }
        struct Recording {
            abandoned: Arc<AtomicUsize>,
            handle: tokio::runtime::Handle,
        }
        impl Completion for Recording {
            fn complete(
                &self,
                _task: std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>>,
            ) -> Result<(), BlockingJoin> {
                Err(BlockingJoin::new(Box::new("unused")))
            }
            fn complete_erased(
                &self,
                _task: std::pin::Pin<
                    Box<dyn std::future::Future<Output = Box<dyn Any + Send>> + Send + 'static>,
                >,
            ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
                Err(BlockingJoin::new(Box::new("unused")))
            }

            fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
                self.abandoned.fetch_add(1, Ordering::SeqCst);
                // The host's blocking pool carries the runtime context the pooled connection
                // return needs, exactly as the daemon's executor does.
                self.handle.spawn_blocking(cleanup);
            }
        }

        let fixture = fixture().await;
        let connection = fixture.db.connection.clone();
        let abandoned = Arc::new(AtomicUsize::new(0));
        let services = HostServices::new(Arc::new(Pending), Arc::new(Rejecting)).with_completion(
            Arc::new(Recording {
                abandoned: Arc::clone(&abandoned),
                handle: tokio::runtime::Handle::current(),
            }),
        );
        let fence = expect_ok(crate::spoke::entry::acquire(&connection).await, "the fence");
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion: fixture.store.acquire_writer_exclusion().await,
            },
        };
        let mut future = std::pin::pin!(crate::spoke::entry::fenced_job(
            &services,
            guard,
            || Ok::<(), mindcore_spi::knowledge::KnowledgeError>(()),
            None,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        ));
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        let refused = loop {
            match std::future::Future::poll(future.as_mut(), &mut context) {
                std::task::Poll::Ready(outcome) => break outcome,
                std::task::Poll::Pending => std::thread::sleep(std::time::Duration::from_millis(1)),
            }
        };
        let reject = match refused {
            Err(reject) => reject,
            Ok(_) => panic!("a rejected submission cannot be accepted"),
        };
        assert_eq!(
            reject.message,
            "the host blocking service failed to finish a job"
        );
        assert_eq!(
            abandoned.load(Ordering::SeqCst),
            1,
            "the rejected fence was handed to the host's executor"
        );

        // The abandoned cleanup rolls the transaction back, so the tenant's one connection is
        // acquirable again.
        let mut recovered = None;
        for _ in 0..500 {
            match crate::spoke::entry::acquire(&connection).await {
                SpokeResult::Ok(fence) => {
                    recovered = Some(fence);
                    break;
                }
                SpokeResult::Reject(_) => {
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await
                }
            }
        }
        assert!(
            recovered.is_some(),
            "the rejected fence left the connection unusable"
        );
    }

    /// A composition whose completion is the inline driver has no executor of its own: the
    /// settlement job still goes through the host's worker seam, and the fence is completed on the
    /// connection instead of being driven by a blocking wait here. No thread blocks on the tenant's
    /// one connection, so a current-thread runtime cannot deadlock on it.
    #[tokio::test]
    async fn an_inline_composition_completes_its_fence_without_an_executor() {
        let fixture = fixture().await;
        let connection = fixture.db.connection.clone();
        let services = HostServices::single_threaded();
        assert!(services.completion_is_inline(), "the bare composition");

        let fence = expect_ok(crate::spoke::entry::acquire(&connection).await, "the fence");
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion: fixture.store.acquire_writer_exclusion().await,
            },
        };
        let (answer, completion) = crate::spoke::entry::fenced_job(
            &services,
            guard,
            || Ok::<(), mindcore_spi::knowledge::KnowledgeError>(()),
            None,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_or_else(|reject| panic!("the inline settlement: {reject:?}"));
        assert!(
            answer.expect("the settlement ran").is_ok(),
            "the settlement stood"
        );
        assert!(
            completion.is_ok(),
            "the fence committed without an executor: {completion:?}"
        );

        // The committed fence returned the tenant's one connection.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&connection).await,
            "the fence after the job",
        );
        drop(fence);
    }

    /// A refused settlement on an inline composition completes its rollback where its worker runs
    /// — the awaiting caller's own thread for a single-threaded host — and observes the result: the
    /// fence answers what the database said, and the tenant's one connection is acquirable again.
    #[tokio::test]
    async fn an_inline_composition_rolls_its_fence_back_and_reports_the_result() {
        let fixture = fixture().await;
        let connection = fixture.db.connection.clone();
        let services = HostServices::single_threaded();
        let fence = expect_ok(crate::spoke::entry::acquire(&connection).await, "the fence");
        let guard = crate::spoke::entry::SettlementGuard {
            lease: fence,
            ownership: crate::knowledge::store::StoreOwnership {
                registration: None,
                exclusion: fixture.store.acquire_writer_exclusion().await,
            },
        };
        let (answer, completion) = crate::spoke::entry::fenced_job(
            &services,
            guard,
            || {
                Err::<(), _>(mindcore_spi::knowledge::KnowledgeError::AlreadyExists(
                    "the settlement was refused".to_owned(),
                ))
            },
            None,
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .await
        .unwrap_or_else(|reject| panic!("the refused settlement: {reject:?}"));
        assert!(
            answer.expect("the settlement ran").is_err(),
            "the settlement was refused"
        );
        assert!(
            completion.is_ok(),
            "the observed rollback is a completed fence: {completion:?}"
        );

        let fence = expect_ok(
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                crate::spoke::entry::acquire(&connection),
            )
            .await
            .expect("the inline rollback did not strand the connection"),
            "the fence after the refused settlement",
        );
        drop(fence);
    }

    /// A distinct 64-hex digest per request, so two requests are two payloads.
    fn digest(seed: u8) -> String {
        format!("{seed:02x}").repeat(32)
    }

    /// The declared source anchor one document's display path rides in.
    fn path_anchor(path: &str) -> SourceAnchor {
        serde_json::from_value(serde_json::json!({
            "schema_version": 1,
            "source_id": PATH_A,
            "extensions": {"mindcore": {"path": path}},
        }))
        .expect("the declared anchor parses")
    }

    /// The display path the document's own metadata row carries, if any.
    async fn anchor_path(fixture: &Fixture, entry_id: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT json_extract(payload, '$.source_anchor.extensions.mindcore.path') \
             FROM knowledge_entries WHERE collection = ? AND entry_id = ?",
        )
        .bind(COLLECTION)
        .bind(entry_id)
        .fetch_one(&mut *fixture.lease().await)
        .await
        .expect("the metadata row's anchor path")
    }

    fn target(entry_id: &str, base: Option<u64>, bytes: &[u8]) -> Target {
        Target {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
            base,
            bytes: bytes.to_vec(),
        }
    }

    /// A canonical document with one section under `path`.
    fn document(path: &str, section: &str, body: &str) -> Vec<u8> {
        format!(
            "---\ncanonical_path: {path}\nsummary: Test document\n---\n\n# Test Document\n\n\
             ## Part {{#{section} kind=note}}\n\n{body}\n"
        )
        .into_bytes()
    }

    async fn gate(fixture: &Fixture, request: &GateRequest<'_>) -> SpokeResult<Receipt> {
        super::write(
            &fixture.db.connection,
            &fixture.store,
            request,
            bare_services(),
        )
        .await
    }

    /// The same write, carrying the flag the public replay attribution is made of.
    async fn gate_with_replay(
        fixture: &Fixture,
        request: &GateRequest<'_>,
    ) -> SpokeResult<(Receipt, bool)> {
        super::write_with_replay(
            &fixture.db.connection,
            &fixture.store,
            request,
            bare_services(),
        )
        .await
    }

    /// The test host: a plain-thread worker plus the host completion executor.
    ///
    /// A pooled fence cannot be completed by the inline driver (its connection return would be
    /// scheduled on the same runtime thread the driver is blocking), so the gate tests compose
    /// the same real completion hook as the daemon.
    fn bare_services() -> &'static HostServices {
        static SERVICES: std::sync::LazyLock<HostServices> = std::sync::LazyLock::new(|| {
            let (services, _) = crate::spoke::entry::host_fixture::threaded();
            services
        });
        &SERVICES
    }

    /// A second handle over the fixture's repository: its own tenant exclusion, the way a second
    /// host process holds one. Open it before a call is parked, because recovery takes the attempt
    /// fences that call will hold.
    fn second_handle(fixture: &Fixture) -> GitDocumentStore {
        GitDocumentStore::open(fixture.store.repository_path())
            .expect("a second handle")
            .with_host_services(bare_services().clone())
    }

    async fn head(
        fixture: &Fixture,
        entry_id: &str,
    ) -> Option<mindcore_spi::knowledge::DocumentHead> {
        let document = DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
        };
        fixture.store.head(&document).await.expect("head")
    }

    fn attempt_refs(fixture: &Fixture) -> Vec<PathBuf> {
        loose_refs(&fixture.db.repo_path, "refs/mindcore/attempts")
    }

    fn staging_refs(fixture: &Fixture) -> Vec<PathBuf> {
        loose_refs(&fixture.db.repo_path, "refs/mindcore/staging")
    }

    fn loose_refs(repo_path: &Path, namespace: &str) -> Vec<PathBuf> {
        fn walk(directory: &Path, found: &mut Vec<PathBuf>) {
            let Ok(entries) = std::fs::read_dir(directory) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if !path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.ends_with(".lock"))
                {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        walk(&repo_path.join(namespace), &mut found);
        found.sort();
        found
    }

    fn rule_named(reject: &SpokeReject, rule: &str) -> bool {
        reject
            .details
            .as_ref()
            .and_then(|details| details.get("violations"))
            .and_then(Value::as_array)
            .is_some_and(|violations| {
                violations.iter().any(|violation| {
                    violation.get("rule").and_then(Value::as_str) == Some(rule)
                        && violation.get("start").is_some()
                        && violation.get("end").is_some()
                })
            })
    }

    fn refusal_reason(reject: &SpokeReject) -> Option<&str> {
        reject.details.as_ref()?.get("reason")?.as_str()
    }

    async fn head_commit(fixture: &Fixture, entry_id: &str) -> Option<String> {
        let document = DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
        };
        fixture
            .store
            .head_attribution(&document)
            .expect("head")
            .map(|head| head.commit)
    }

    /// Hold one document's head ref, the way a concurrent writer's lock does.
    fn lock_head(fixture: &Fixture, entry_id: &str) -> PathBuf {
        // The ref path spells each component the way the store's encoder does: `a-z`, `0-9`, `-`
        // and `_` verbatim, every other byte as `%XX`.
        let encoded: String = entry_id
            .bytes()
            .map(|byte| match byte {
                b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => char::from(byte).to_string(),
                other => format!("%{other:02X}"),
            })
            .collect();
        let name = format!("refs/mindcore/docs/{COLLECTION}/{encoded}/head");
        let lock = PathBuf::from(format!(
            "{}.lock",
            fixture.db.repo_path.join(name).display()
        ));
        std::fs::create_dir_all(lock.parent().expect("parent")).expect("dirs");
        std::fs::write(&lock, b"held elsewhere").expect("lock");
        lock
    }

    async fn row(fixture: &Fixture, request_id: &str) -> WriteIntent {
        row_on(&fixture.db.connection, request_id).await
    }

    /// A second handle on the fixture's authority database.
    ///
    /// The tenant owns one connection, and a surviving worker keeps it from the attempt it
    /// installs to the cleanup's last statement — or closes it when a cancelled caller left a
    /// `BEGIN` unproven. A test that must read a row in either window reads it here, on a
    /// connection of its own, instead of waiting for the tenant's.
    async fn observer(fixture: &Fixture) -> mindcore_sqlite::ConnectionHandle {
        mindcore_sqlite::MindStore::open_read_only(&fixture.db.directory.join("authority.sqlite3"))
            .await
            .expect("a read-only observer connection")
            .connection()
    }

    async fn row_on(
        connection: &mindcore_sqlite::ConnectionHandle,
        request_id: &str,
    ) -> WriteIntent {
        match read_intent_on(connection, request_id).await {
            Some(row) => row,
            None => panic!("{request_id} has no intent row"),
        }
    }

    async fn read_intent(fixture: &Fixture, request_id: &str) -> Option<WriteIntent> {
        read_intent_on(&fixture.db.connection, request_id).await
    }

    async fn read_intent_on(
        connection: &mindcore_sqlite::ConnectionHandle,
        request_id: &str,
    ) -> Option<WriteIntent> {
        expect_ok(
            mindcore_sqlite::entry::read_intent(connection, PRINCIPAL, request_id).await,
            "the intent row",
        )
    }

    // AC1: an unformatted write refuses with its rule and byte range, and moves no head.
    #[tokio::test]
    async fn a_format_violation_refuses_with_its_rule_and_byte_range() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-format",
            request_digest: &digest(1),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, b"no metadata block here\n")],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the format");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert!(
            rule_named(&reject, crate::knowledge::grammar::METADATA_MISSING),
            "{reject:?}"
        );
        assert!(head(&fixture, "spec.a").await.is_none(), "no head moved");
        assert!(staging_refs(&fixture).is_empty(), "nothing was staged");
        assert_eq!(
            row(&fixture, "req-format").await.state,
            IntentState::Released,
            "I3 released the reservation"
        );
    }

    // AC1: a duplicate section id is a compile refusal, with the second id's own span.
    #[tokio::test]
    async fn a_duplicate_section_id_refuses_with_the_second_ids_range() {
        let fixture = fixture().await;
        let bytes = b"---\ncanonical_path: docs/spec.a\nsummary: Test document\n---\n\n\
                      # Test Document\n\n## One {#part kind=note}\n\nA.\n\n\
                      ## Two {#part kind=note}\n\nB.\n"
            .to_vec();
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-duplicate",
            request_digest: &digest(2),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &bytes)],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the duplicate id");
        assert!(
            rule_named(&reject, crate::knowledge::grammar::HEADING_ID_DUPLICATE),
            "{reject:?}"
        );
        let violations = reject
            .details
            .as_ref()
            .and_then(|details| details.get("violations"))
            .and_then(Value::as_array)
            .expect("violations");
        let duplicate = violations
            .iter()
            .find(|violation| {
                violation.get("rule").and_then(Value::as_str)
                    == Some(crate::knowledge::grammar::HEADING_ID_DUPLICATE)
            })
            .expect("the duplicate rule");
        let start = duplicate
            .get("start")
            .and_then(Value::as_u64)
            .expect("start") as usize;
        let end = duplicate.get("end").and_then(Value::as_u64).expect("end") as usize;
        assert_eq!(
            &bytes[start..end],
            b"part",
            "the span names the token the author wrote"
        );
        assert!(head(&fixture, "spec.a").await.is_none());
    }

    // AC1: an illegal lineage declaration — a reused id — refuses with the id's own range.
    #[tokio::test]
    async fn an_illegal_lineage_write_refuses_and_moves_no_head() {
        let fixture = fixture().await;
        // Version 1 carries `part`.
        let first = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-v1",
            request_digest: &digest(3),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &first).await, "version 1");

        // Version 2 drops `part` and adds a *different* id, then a third write reuses `part`:
        // the id is absent from the parent, so it is a reuse and refuses.
        let second = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-v2",
            request_digest: &digest(4),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(1), &document(PATH_A, "other", "B."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &second).await, "version 2");
        let advanced = head(&fixture, "spec.a").await.expect("head");
        assert_eq!(advanced.version, 2);

        let third = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-v3",
            request_digest: &digest(5),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(2), &document(PATH_A, "part", "C."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &third).await, "the reused id");
        assert!(
            rule_named(&reject, validator::LINEAGE_ID_REUSED),
            "{reject:?}"
        );
        assert_eq!(
            head(&fixture, "spec.a").await.expect("head"),
            advanced,
            "the head did not move"
        );
        assert!(
            staging_refs(&fixture).is_empty(),
            "the candidates were swept"
        );
        assert_eq!(row(&fixture, "req-v3").await.state, IntentState::Released);
    }

    // AC1's other half: a create, an update and a delete complete end to end.
    #[tokio::test]
    async fn a_create_an_update_and_a_delete_complete_end_to_end() {
        let fixture = fixture().await;

        let create = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-create",
            request_digest: &digest(6),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        match expect_ok(gate(&fixture, &create).await, "the create") {
            Receipt::Committed(outcomes) => {
                assert_eq!(outcomes.len(), 1);
                assert!(outcomes[0].published);
                assert_eq!(outcomes[0].version, Some(1));
                assert!(outcomes[0].commit.is_some(), "the outcome names its commit");
            }
            other => panic!("the create answered {other:?}"),
        }
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
        assert_eq!(
            row(&fixture, "req-create").await.state,
            IntentState::Settled
        );
        let markers = attempt_refs(&fixture);
        assert_eq!(markers.len(), 1);
        let marker = markers[0]
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap();
        assert_eq!(
            fixture.store.attempt_state(marker).expect("the marker"),
            Some(crate::knowledge::store::AttemptState::Revoked)
        );
        assert!(
            staging_refs(&fixture).is_empty(),
            "the credential was consumed"
        );

        let update = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-update",
            request_digest: &digest(7),
            tool: "knowledge-port",
            targets: vec![target(
                "spec.a",
                Some(1),
                &document(PATH_A, "part", "A, revised."),
            )],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        match expect_ok(gate(&fixture, &update).await, "the update") {
            Receipt::Committed(outcomes) => assert_eq!(outcomes[0].version, Some(2)),
            other => panic!("the update answered {other:?}"),
        }
        let live = head(&fixture, "spec.a").await.expect("head");
        assert_eq!(live.version, 2);
        assert!(!live.deleted);

        let delete = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-delete",
            request_digest: &digest(8),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(2), b"")],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        match expect_ok(gate(&fixture, &delete).await, "the delete") {
            Receipt::Committed(outcomes) => assert_eq!(outcomes[0].version, Some(3)),
            other => panic!("the delete answered {other:?}"),
        }
        let dead = head(&fixture, "spec.a").await.expect("head");
        assert!(dead.deleted, "the deletion appended a tombstone");
        assert_eq!(
            row(&fixture, "req-delete").await.state,
            IntentState::Settled
        );
    }

    // AC: a two-target batch takes exactly one decision, and one head-moving call site does both.
    #[tokio::test]
    async fn a_two_target_batch_takes_one_decision() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-batch",
            request_digest: &digest(9),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        match expect_ok(gate(&fixture, &request).await, "the batch") {
            Receipt::Committed(outcomes) => {
                assert_eq!(outcomes.len(), 2);
                assert!(outcomes.iter().all(|outcome| outcome.published));
            }
            other => panic!("the batch answered {other:?}"),
        }
        assert_eq!(head(&fixture, "spec.a").await.expect("a").version, 1);
        assert_eq!(head(&fixture, "spec.b").await.expect("b").version, 1);
        let operation = match operation_id(
            PRINCIPAL,
            &intent::operation_request_id(COLLECTION, "req-batch"),
        ) {
            Ok(operation) => operation,
            Err(error) => panic!("operation id: {error}"),
        };
        assert!(
            !fixture.store.has_batch(&operation).expect("decision"),
            "settlement removed the decision ref"
        );
        assert!(
            fixture
                .store
                .settled_outcome(&operation)
                .expect("settled")
                .is_some(),
            "one decision, one settled record"
        );
        assert!(staging_refs(&fixture).is_empty());
    }

    // §2.3 step 2: a create over an existing head, tombstone included.
    #[tokio::test]
    async fn a_create_over_an_existing_head_refuses() {
        let fixture = fixture().await;
        let create = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(10),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &create).await, "the create");

        let again = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-2",
            request_digest: &digest(11),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &again).await, "the second create");
        assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryAlreadyExists);
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
        assert_eq!(row(&fixture, "req-2").await.state, IntentState::Released);
    }

    // §2.3 step 2: a head at another version names both versions.
    #[tokio::test]
    async fn an_update_at_the_wrong_version_names_declared_and_current() {
        let fixture = fixture().await;
        let create = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(12),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &create).await, "the create");

        let stale = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-2",
            request_digest: &digest(13),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(7), &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &stale).await, "the stale fence");
        assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
        let details = reject.details.as_ref().expect("details");
        assert_eq!(
            details.get("declared_version").and_then(Value::as_u64),
            Some(7)
        );
        assert_eq!(
            details.get("current_version").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
    }

    // §2.3 step 2: a create or an update naming a tombstone.
    #[tokio::test]
    async fn an_update_naming_a_tombstone_refuses_as_deleted() {
        let fixture = fixture().await;
        let create = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(14),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &create).await, "the create");
        let delete = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-2",
            request_digest: &digest(15),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(1), b"")],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &delete).await, "the delete");

        let revive = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-3",
            request_digest: &digest(16),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(2), &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &revive).await, "the revival");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&reject), Some(DOCUMENT_DELETED));
        let dead = head(&fixture, "spec.a").await.expect("head");
        assert!(dead.deleted);
        assert_eq!(dead.version, 2);
    }

    // §2.3 step 5: a dependency that moved during staging.
    #[tokio::test]
    async fn a_moved_dependency_refuses_with_the_moved_set() {
        let fixture = fixture().await;
        let dependency = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-dep",
            request_digest: &digest(17),
            tool: "knowledge-port",
            targets: vec![target(
                "spec.b",
                None,
                &document("docs/spec.b", "part", "B."),
            )],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &dependency).await, "the dependency");

        let declared = serde_json::json!([
            {"collection": COLLECTION, "entry_id": "spec.b", "version": 9}
        ]);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-writer",
            request_digest: &digest(18),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: Some(&declared),
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the moved dependency");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&reject), Some(deps::DEPENDENCY_MOVED));
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("moved"))
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(1)
        );
        assert!(head(&fixture, "spec.a").await.is_none());
        assert!(
            staging_refs(&fixture).is_empty(),
            "discard swept the candidates"
        );
        assert_eq!(
            row(&fixture, "req-writer").await.state,
            IntentState::Released
        );
    }

    // §2.3 step 1: a malformed caller member, before any statement.
    #[tokio::test]
    async fn a_digest_outside_its_grammar_refuses_before_any_statement() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-digest",
            request_digest: "not-a-digest",
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the digest");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&reject), Some(ATTRIBUTION_UNENCODABLE));
        assert!(head(&fixture, "spec.a").await.is_none());
        assert!(
            read_intent(&fixture, "req-digest").await.is_none(),
            "no intent was reserved"
        );
    }

    // §2.3 step 1: a request id outside its domain.
    #[tokio::test]
    async fn an_empty_request_id_refuses() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "",
            request_digest: &digest(19),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the request id");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&reject), Some(REQUEST_ID_REQUIRED));
    }

    // §2.3 step 1: the activation marker is absent.
    #[tokio::test]
    async fn a_tenant_that_has_not_activated_refuses_every_write() {
        let fixture = fixture().await;
        sqlx::query("DELETE FROM memory_provider_meta WHERE key = ?")
            .bind(mindcore_sqlite::entry::ACTIVATION_KEY)
            .execute(&mut *fixture.lease().await)
            .await
            .expect("clear the marker");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-inactive",
            request_digest: &digest(20),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "activation");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            refusal_reason(&reject),
            Some(activation::ACTIVATION_REQUIRED)
        );
        assert!(head(&fixture, "spec.a").await.is_none());
    }

    // §2.3 step 1: `legacy_occupied` on a document write.
    #[tokio::test]
    async fn a_legacy_occupied_claim_refuses_the_write() {
        let fixture = fixture().await;
        let mut conn = fixture.db.connection.acquire().await.expect("connection");
        expect_ok(
            reserve_claim_row(
                &mut conn,
                PRINCIPAL,
                "another-request",
                &ClaimTarget {
                    collection: COLLECTION,
                    entry_id: "spec.a",
                },
            )
            .await,
            "the reservation",
        );
        drop(conn);
        sqlx::query(
            "UPDATE knowledge_claims SET state = 'legacy_occupied', principal_id = NULL, \
             request_id = NULL WHERE collection = ? AND entry_id = ?",
        )
        .bind(COLLECTION)
        .bind("spec.a")
        .execute(&mut *fixture.lease().await)
        .await
        .expect("the legacy claim");

        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-legacy",
            request_digest: &digest(21),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the legacy claim");
        assert_eq!(reject.code, SpokeRejectCode::KnowledgeEntryAlreadyExists);
        assert_eq!(refusal_reason(&reject), Some(LEGACY_OCCUPIED));
        assert!(head(&fixture, "spec.a").await.is_none());
    }

    // §2.3 step 1b: a racing duplicate's key is taken by the winner.
    #[tokio::test]
    async fn a_replayed_request_id_with_different_bytes_refuses_as_a_conflict() {
        let fixture = fixture().await;
        let first = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(22),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &first).await, "the first write");

        let second = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(23),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "B."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &second).await, "the reused id");
        assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
        assert_eq!(
            refusal_reason(&reject),
            Some(intent::REQUEST_DIGEST_MISMATCH)
        );
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
    }

    // §2.3 step 1: a request id resolved to a receipt stages nothing.
    #[tokio::test]
    async fn a_replayed_request_id_answers_its_receipt_without_staging() {
        let fixture = fixture().await;
        let first = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(24),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let answered = expect_ok(gate(&fixture, &first).await, "the first write");
        let replay = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(24),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        assert_eq!(
            expect_ok(gate(&fixture, &replay).await, "the replay"),
            answered,
            "the receipt answers, not a second publication"
        );
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
        assert!(staging_refs(&fixture).is_empty());
    }

    // §2.3 step 1: a well-shaped dependency declaration that repeats one document.
    #[tokio::test]
    async fn a_duplicate_dependency_refuses() {
        let fixture = fixture().await;
        let declared = serde_json::json!([
            {"collection": COLLECTION, "entry_id": "spec.b", "version": 1},
            {"collection": COLLECTION, "entry_id": "spec.b", "version": 2}
        ]);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-duplicate-dep",
            request_digest: &digest(26),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: Some(&declared),
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the duplicate dependency");
        assert_eq!(refusal_reason(&reject), Some(deps::DEPENDENCY_DUPLICATE));
        assert!(read_intent(&fixture, "req-duplicate-dep").await.is_none());
    }

    // §2.3 step 1: a malformed dependency member answers the code alone, with no reason.
    #[tokio::test]
    async fn a_malformed_dependency_member_refuses_without_a_reason() {
        let fixture = fixture().await;
        let declared = serde_json::json!([
            {"collection": COLLECTION, "entry_id": "spec.b", "version": 0}
        ]);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-bad-dep",
            request_digest: &digest(27),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: Some(&declared),
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the malformed dependency");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&reject), None, "a code-only refusal");
        assert!(read_intent(&fixture, "req-bad-dep").await.is_none());
    }

    // §2.3 step 1: a claim another request reserved refuses as retryable.
    #[tokio::test]
    async fn a_claim_another_request_reserved_refuses_as_retryable() {
        let fixture = fixture().await;
        let mut conn = fixture.db.connection.acquire().await.expect("connection");
        expect_ok(
            reserve_claim_row(
                &mut conn,
                PRINCIPAL,
                "another-request",
                &ClaimTarget {
                    collection: COLLECTION,
                    entry_id: "spec.a",
                },
            )
            .await,
            "the reservation",
        );
        drop(conn);

        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-mine",
            request_digest: &digest(28),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the held claim");
        assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
        assert_eq!(refusal_reason(&reject), Some(CLAIM_RESERVED));
        assert!(read_intent(&fixture, "req-mine").await.is_none());
        assert!(head(&fixture, "spec.a").await.is_none());
    }

    // I-000257: the fence covers the Git head move only. A batch refused after the fence was taken
    // releases its reservation through the pool, so the fence must be down before that pass runs —
    // on the tenant's one connection, a release that also needs a connection would wait forever.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_batch_refused_after_the_fence_still_releases() {
        let fixture = fixture().await;
        let revoker = second_handle(&fixture);
        let key = format!("gate-publish:{PRINCIPAL}/req-fenced-refusal");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&key);
        let gate = tokio::spawn({
            let connection = fixture.db.connection.clone();
            let store = Arc::clone(&fixture.store);
            let targets = vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ];
            let request_digest = digest(41);
            async move {
                let request = GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-fenced-refusal",
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    targets,
                    dependencies: None,
                    lease_expires_at: LEASE,
                };
                super::write(&connection, &store, &request, bare_services()).await
            }
        });
        root_gate.wait_until_parked(&key);
        // The release lands between the last stage and the publish, so the batch never decides —
        // and the gate's own refusal path is the one a fence held across it would deadlock on.
        let attempt = attempt_refs(&fixture)
            .into_iter()
            .next()
            .and_then(|path| path.file_name()?.to_str().map(str::to_owned))
            .expect("the gate created its attempt marker");
        revoker
            .discard(&AttemptCredential(attempt))
            .await
            .expect("the revocation");
        root_gate.release(&key);
        let answer = tokio::time::timeout(std::time::Duration::from_secs(5), gate)
            .await
            .expect("the refusal must not wait on the fence's own connection")
            .expect("the gate task");

        let reject = expect_reject(answer, "the publication");
        assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
        assert_eq!(refusal_reason(&reject), Some(ATTEMPT_REVOKED));
        assert!(head(&fixture, "spec.a").await.is_none(), "no head moved");
        assert!(head(&fixture, "spec.b").await.is_none(), "no head moved");
        assert_eq!(
            row(&fixture, "req-fenced-refusal").await.state,
            IntentState::Released
        );
    }

    // A host that does not answer the publication job is this call's refusal like any other, and
    // it releases through the same post-I1 path: the intent row and its reserved claims do not wait
    // for the lease, and the same key is admitted again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publication_the_host_never_answers_releases_its_claim() {
        let fixture = fixture().await;
        faults::arm(&format!(
            "gate-publish-panic:{PRINCIPAL}/req-lost-publication"
        ));
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-lost-publication",
            request_digest: &digest(60),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the host failure");
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert!(head(&fixture, "spec.a").await.is_none(), "no head moved");
        assert_eq!(
            row(&fixture, "req-lost-publication").await.state,
            IntentState::Released,
            "I1's claims are released, not left for the lease"
        );

        // A reserved row would refuse this write; the released one publishes it.
        let published = expect_ok(gate(&fixture, &request).await, "the retry");
        assert!(matches!(published, Receipt::Committed(_)), "{published:?}");
        assert!(
            head(&fixture, "spec.a").await.is_some(),
            "the retry published"
        );
    }

    // The row a publish leaves behind is create-only, so a row the tenant's pass backfilled first —
    // or one whose first write lost the declaration — would keep no anchor. A call that still holds
    // the declaration fills it on its replay, once: the first admitted path wins, and a later
    // declaration never replaces it.
    #[tokio::test]
    async fn a_replay_fills_the_declared_anchor_onto_a_row_the_backfill_won() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-anchor-repair",
            request_digest: &digest(70),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        // The first publish declares no path: its row is the state a backfill that won the race —
        // or a first write that lost the declaration — leaves behind, and a v1 import's own.
        expect_ok(gate(&fixture, &request).await, "the create");
        assert_eq!(
            anchor_path(&fixture, "spec.a").await,
            None,
            "a publish that declares no path keeps a null anchor"
        );
        let declared = [DeclaredAnchor {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
            anchor: path_anchor("docs/spec.a"),
        }];
        expect_ok(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the replay",
        );
        assert_eq!(
            anchor_path(&fixture, "spec.a").await.as_deref(),
            Some("docs/spec.a"),
            "the replay fills the anchor the row lost"
        );
        assert_eq!(
            head(&fixture, "spec.a").await.expect("the head").version,
            1,
            "the repair moves no head"
        );

        // A later declaration of the same request cannot replace the first admitted path.
        let replaced = [DeclaredAnchor {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
            anchor: path_anchor("docs/late.a"),
        }];
        expect_ok(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &replaced,
            )
            .await,
            "the second declaration",
        );
        assert_eq!(
            anchor_path(&fixture, "spec.a").await.as_deref(),
            Some("docs/spec.a"),
            "an anchor the row already carries is never replaced"
        );
    }

    // I2's own metadata write meets a row the backfill already created: the declared anchor fills
    // the empty row at the row's own revision, and a row that carries one keeps the first admitted
    // path. This is the ordering a sweep that won the race leaves behind, without a crash.
    #[tokio::test]
    async fn the_i2_metadata_write_fills_a_row_the_backfill_left_empty() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-i2-fill",
            request_digest: &digest(71),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "B."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        // A publish that declares no path leaves the row the tenant's own backfill writes.
        expect_ok(gate(&fixture, &request).await, "the create");
        assert_eq!(anchor_path(&fixture, "spec.a").await, None);

        let declared = [DeclaredAnchor {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
            anchor: path_anchor("docs/spec.a"),
        }];
        let (collection, entry) =
            declared_metadata_row(COLLECTION, "spec.a", &declared).expect("the declared row");
        let mut lease = fixture.lease().await;
        expect_ok(
            mindcore_sqlite::write_document_metadata_row_in(&mut lease, &collection, entry).await,
            "the i2 row",
        );
        drop(lease);
        assert_eq!(
            anchor_path(&fixture, "spec.a").await.as_deref(),
            Some("docs/spec.a"),
            "I2 fills the anchor the backfill left empty"
        );

        let replaced = [DeclaredAnchor {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
            anchor: path_anchor("docs/late.a"),
        }];
        let (collection, entry) =
            declared_metadata_row(COLLECTION, "spec.a", &replaced).expect("the late row");
        let mut lease = fixture.lease().await;
        expect_ok(
            mindcore_sqlite::write_document_metadata_row_in(&mut lease, &collection, entry).await,
            "the late row",
        );
        drop(lease);
        assert_eq!(
            anchor_path(&fixture, "spec.a").await.as_deref(),
            Some("docs/spec.a"),
            "an anchor the row already carries is never replaced"
        );
    }

    // A replay whose receipt was already settled without the declaration is repaired by step 8.
    // When that write fails, the call refuses instead of answering a path it did not make durable;
    // the receipt stands and the next replay fills the row.
    #[tokio::test]
    async fn a_replay_refuses_when_step_eight_cannot_write_the_declared_path() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-step-eight-only",
            request_digest: &digest(72),
            tool: "knowledge-port",
            targets: vec![target(
                "spec.eight",
                None,
                &document("docs/spec.eight", "part", "E."),
            )],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        // The first publish declares no path: its row is the state a receipt settled without the
        // declaration leaves behind, and only step 8 can repair it.
        expect_ok(gate(&fixture, &request).await, "the create");
        assert_eq!(anchor_path(&fixture, "spec.eight").await, None);

        mindcore_sqlite::fail_document_metadata_write_for("spec.eight");
        let declared = [DeclaredAnchor {
            collection: COLLECTION.to_string(),
            entry_id: "spec.eight".to_string(),
            anchor: path_anchor("docs/spec.eight"),
        }];
        let reject = expect_reject(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the failed step 8",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "a declared path step 8 could not write refuses the answer: {reject:?}"
        );
        assert_eq!(
            anchor_path(&fixture, "spec.eight").await,
            None,
            "the failed write left no path behind"
        );

        // The one-shot failure is spent: the next replay fills the row and answers the receipt.
        expect_ok(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the repaired replay",
        );
        assert_eq!(
            anchor_path(&fixture, "spec.eight").await.as_deref(),
            Some("docs/spec.eight"),
            "the retry repairs the row"
        );
    }

    // The documented repair after a release: the decision and heads are durable in Git, while the
    // intent was released and the claim and metadata rows are gone. The replay settles from that
    // proof, restores the claim the reserved-prefix rule needs, and writes the declared rows. A
    // reservation another request holds is never taken, and a direct write still meets the guard.
    #[tokio::test]
    async fn a_released_claim_is_restored_by_the_settlement_that_proves_the_publication() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-released-claim",
            request_digest: &digest(73),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let declared = [
            DeclaredAnchor {
                collection: COLLECTION.to_string(),
                entry_id: "spec.a".to_string(),
                anchor: path_anchor("docs/spec.a"),
            },
            DeclaredAnchor {
                collection: COLLECTION.to_string(),
                entry_id: "spec.b".to_string(),
                anchor: path_anchor("docs/spec.b"),
            },
        ];
        expect_ok(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the batch",
        );
        let entries = |entry_id: &str| {
            let connection = fixture.db.connection.clone();
            let entry_id = entry_id.to_string();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM knowledge_entries \
                     WHERE collection = ? AND entry_id = ?",
                )
                .bind(COLLECTION)
                .bind(&entry_id)
                .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("the row count")
            }
        };

        // The crash-after-publish state a lease expiry leaves: the decision and heads stay in Git,
        // the receipt is unwritten, the intent is released, the claims and metadata rows are gone.
        {
            let mut lease = fixture.lease().await;
            for statement in [
                "UPDATE write_intents SET state = 'released', receipt = NULL, outcomes = NULL \
                 WHERE principal_id = 'peer.acme' AND request_id = 'req-released-claim'",
                "DELETE FROM knowledge_claims WHERE collection = 'mind_wren' \
                 AND entry_id IN ('spec.a', 'spec.b')",
                "DELETE FROM knowledge_entries WHERE collection = 'mind_wren' \
                 AND entry_id IN ('spec.a', 'spec.b')",
            ] {
                sqlx::query(statement)
                    .execute(&mut *lease)
                    .await
                    .expect("the crash state");
            }
        }
        assert_eq!(entries("spec.a").await, 0);

        // Without a settlement the reserved-prefix guard still refuses the row.
        let (collection, entry) =
            declared_metadata_row(COLLECTION, "spec.a", &declared).expect("the declared row");
        let mut lease = fixture.lease().await;
        let direct =
            mindcore_sqlite::write_document_metadata_row_in(&mut lease, &collection, entry).await;
        drop(lease);
        let refused = expect_reject(direct, "a direct write with no claim");
        assert_eq!(
            refused.code,
            SpokeRejectCode::InvalidInput,
            "the reserved-prefix guard still refuses: {refused:?}"
        );

        // Another request's reservation is never taken: the replay refuses and leaves it in place.
        {
            let mut lease = fixture.lease().await;
            expect_ok(
                reserve_claim_row(
                    &mut lease,
                    "peer.other",
                    "req-other",
                    &ClaimTarget {
                        collection: COLLECTION,
                        entry_id: "spec.a",
                    },
                )
                .await,
                "the other reservation",
            );
        }
        let contested = expect_reject(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the contested replay",
        );
        let other = expect_ok(
            mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, "spec.a").await,
            "the other claim",
        );
        assert_eq!(
            other.map(|claim| (claim.state, claim.request_id)),
            Some((ClaimState::Reserved, Some("req-other".to_string()))),
            "the other request's reservation is untouched: {contested:?}"
        );

        // Release the other reservation: the same request's replay restores the claim and rows.
        {
            let mut lease = fixture.lease().await;
            sqlx::query(
                "DELETE FROM knowledge_claims WHERE collection = 'mind_wren' \
                 AND entry_id = 'spec.a'",
            )
            .execute(&mut *lease)
            .await
            .expect("the released reservation");
        }
        expect_ok(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the repaired replay",
        );
        for (entry_id, path) in [("spec.a", "docs/spec.a"), ("spec.b", "docs/spec.b")] {
            assert_eq!(
                anchor_path(&fixture, entry_id).await.as_deref(),
                Some(path),
                "{entry_id} keeps its declared path"
            );
            let claim = expect_ok(
                mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, entry_id)
                    .await,
                "the restored claim",
            );
            assert_eq!(
                claim.map(|claim| claim.state),
                Some(ClaimState::Published),
                "{entry_id}'s claim is restored published"
            );
        }
    }

    // The release a retry or a refusal runs settles a publication the failed I2 left proven. It
    // carries the declaration this call still holds, so the path is durable in that one recovery
    // cycle — no later replay or reconciliation is needed to answer it.
    #[tokio::test]
    async fn a_release_settling_a_proven_publication_writes_the_declared_path() {
        let fixture = fixture().await;
        faults::arm("gate-i2-single:peer.acme/req-release-settle");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-release-settle",
            request_digest: &digest(74),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let declared = [DeclaredAnchor {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
            anchor: path_anchor("docs/spec.a"),
        }];
        let reject = expect_reject(
            super::write_declared(
                &fixture.db.connection,
                &fixture.store,
                &request,
                bare_services(),
                &declared,
            )
            .await,
            "the failed I2",
        );
        assert_eq!(reject.code, SpokeRejectCode::InternalError, "{reject:?}");
        // The publication stands; the receipt and the declared row do not.
        assert_eq!(head(&fixture, "spec.a").await.expect("the head").version, 1);
        let rows = declared_metadata_for(&request.targets, &declared);
        assert!(!rows.is_empty(), "the declaration carries a row");

        let observed = row(&fixture, "req-release-settle").await;
        let released = expect_ok(
            super::sweep::release_holding(
                &fixture.db.connection,
                &fixture.store,
                &observed,
                None,
                super::sweep::FenceWait::Wait,
                None,
                &rows,
            )
            .await,
            "the release settlement",
        );
        assert!(matches!(released, Release::Settled), "{released:?}");
        assert_eq!(
            anchor_path(&fixture, "spec.a").await.as_deref(),
            Some("docs/spec.a"),
            "the release wrote the declaration it still held"
        );
        let claim = expect_ok(
            mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, "spec.a").await,
            "the claim",
        );
        assert_eq!(
            claim.map(|claim| claim.state),
            Some(ClaimState::Published),
            "the release settlement published the claim"
        );
    }

    // A document published before the metadata row existed — or whose row a crash between I2 and
    // step 8 lost — is backfilled by the tenant's pass, and a tombstone's leftover row is removed by
    // it. The pass reuses step 8's fenced pair, so the row it writes is the row a publish would.
    #[tokio::test]
    async fn a_sweep_backfills_a_published_documents_metadata_row() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-backfill",
            request_digest: &digest(51),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &request).await, "the create");
        let row = |entry_id: &str| {
            let connection = fixture.db.connection.clone();
            let entry_id = entry_id.to_string();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM knowledge_entries \
                     WHERE collection = ? AND entry_id = ?",
                )
                .bind(COLLECTION)
                .bind(&entry_id)
                .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("the row count")
            }
        };
        assert_eq!(row("spec.a").await, 1, "the publish seats the row");

        // The document the write path never reached: published, its record lost.
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.a'")
            .bind(COLLECTION)
            .execute(&mut *fixture.lease().await)
            .await
            .expect("the removed row");
        assert_eq!(row("spec.a").await, 0);

        let sweeper = crate::spoke::entry::sweep::Sweeper::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            std::time::Duration::from_secs(600),
            64,
        );
        let report = sweeper
            .run_pass(&|| false)
            .await
            .expect("the backfilling pass");
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(row("spec.a").await, 1, "the pass backfilled the row");
        let entry_type: String = sqlx::query_scalar(
            "SELECT json_extract(payload, '$.entry_type') FROM knowledge_entries \
             WHERE collection = ? AND entry_id = 'spec.a'",
        )
        .bind(COLLECTION)
        .fetch_one(&mut *fixture.lease().await)
        .await
        .expect("the metadata row's type");
        assert_eq!(entry_type, "spec");
        assert_eq!(
            head(&fixture, "spec.a").await.expect("the head").version,
            1,
            "the backfill moved no head"
        );

        // A tombstone's leftover row: the document is deleted, and the pass removes the row a stray
        // writer could have restored over it.
        let delete = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-backfill-delete",
            request_digest: &digest(52),
            tool: "knowledge-port",
            targets: vec![target("spec.a", Some(1), &[])],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &delete).await, "the delete");
        assert_eq!(row("spec.a").await, 0, "the delete removed the row");
        expect_ok(
            crate::spoke::entry::host_fixture::write_document_metadata(
                &fixture.db.connection,
                COLLECTION,
                super::document_metadata_entry("spec.a"),
            ),
            "a stray metadata row over the tombstone",
        );
        assert_eq!(row("spec.a").await, 1);
        let report = sweeper
            .run_pass(&|| false)
            .await
            .expect("the cleaning pass");
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(row("spec.a").await, 0, "the pass removed the leftover row");
    }

    // A held fence is ordinary contention for the background pass: the backfill waits the same
    // patience the settlement does, leaves the document for the next pass, and returns — it never
    // queues behind a writer or a shutdown.
    #[tokio::test]
    async fn a_held_fence_leaves_the_backfill_to_the_next_sweep_pass() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-held-fence",
            request_digest: &digest(61),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &request).await, "the create");
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.a'")
            .bind(COLLECTION)
            .execute(&mut *fixture.lease().await)
            .await
            .expect("the removed row");
        let row = || {
            let connection = fixture.db.connection.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.a'",
                )
                .bind(COLLECTION)
                .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("the row count")
            }
        };
        assert_eq!(row().await, 0);

        let sweeper = crate::spoke::entry::sweep::Sweeper::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            std::time::Duration::from_secs(600),
            64,
        );
        // The guard a row-writing face holds while it reads a head and commits against it.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the publication fence",
        );
        let report = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            sweeper.run_pass(&|| false),
        )
        .await
        .expect("the pass answers its stop watch instead of queueing on the fence")
        .expect("the pass");
        assert_eq!(report.failures, 0, "{report:?}");
        drop(fence);
        assert_eq!(row().await, 0, "the held document waits for the next pass");

        let report = sweeper.run_pass(&|| false).await.expect("the next pass");
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(row().await, 1, "the next pass backfills it");
    }

    // The backfill walks published claims by key, one budget at a time: a pass never scans the whole
    // tenant and never restarts from the first document, so the single connection is not held for an
    // unbounded time and later documents still get their turn.
    #[tokio::test]
    async fn the_sweep_backfills_one_budget_of_documents_per_pass() {
        let fixture = fixture().await;
        for (index, (entry_id, path)) in [
            ("spec.a", "docs/spec.a"),
            ("spec.b", "docs/spec.b"),
            ("spec.c", "docs/spec.c"),
        ]
        .into_iter()
        .enumerate()
        {
            let request = GateRequest {
                principal_id: PRINCIPAL,
                session_id: SESSION,
                request_id: ["req-budget-a", "req-budget-b", "req-budget-c"][index],
                request_digest: &digest(70 + index as u8),
                tool: "knowledge-port",
                targets: vec![target(entry_id, None, &document(path, "part", "A."))],
                dependencies: None,
                lease_expires_at: LEASE,
            };
            expect_ok(gate(&fixture, &request).await, "the create");
        }
        let rows = || {
            let connection = fixture.db.connection.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM knowledge_entries \
                     WHERE collection = ? AND json_extract(payload, '$.entry_type') = 'spec'",
                )
                .bind(COLLECTION)
                .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("the row count")
            }
        };
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ?")
            .bind(COLLECTION)
            .execute(&mut *fixture.lease().await)
            .await
            .expect("the removed rows");
        assert_eq!(rows().await, 0);

        let sweeper = crate::spoke::entry::sweep::Sweeper::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            std::time::Duration::from_secs(600),
            1,
        );
        for expected in 1..=3 {
            let report = sweeper.run_pass(&|| false).await.expect("the pass");
            assert_eq!(report.failures, 0, "{report:?}");
            assert_eq!(
                report.metadata_reconciled, 1,
                "one budget per pass, and the pass resumes from the last key: {report:?}"
            );
            assert_eq!(
                rows().await,
                expected,
                "each pass backfills the next document"
            );
        }
        // The pass after the last document finds the keys exhausted and clears its cursor; the pass
        // after that starts over, and every row it meets is already right.
        let report = sweeper
            .run_pass(&|| false)
            .await
            .expect("the finishing pass");
        assert_eq!(report.metadata_reconciled, 0, "the scan reached the end");
        let report = sweeper
            .run_pass(&|| false)
            .await
            .expect("the restarting pass");
        assert_eq!(report.metadata_reconciled, 1, "the scan starts over");
        assert_eq!(rows().await, 3, "a restart rewrites nothing");
    }

    // A writer can hold the tenant's connection before the pass reads its claim page, not only before
    // the settlement: that read waits the settlement's patience and the pass leaves the metadata scan
    // for the next tick, so another tenant and the daemon's shutdown are not queued behind it.
    #[tokio::test]
    async fn a_busy_writer_before_the_claim_page_skips_the_backfill_without_failing() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-page-fence",
            request_digest: &digest(63),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &request).await, "the create");
        sqlx::query("DELETE FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.a'")
            .bind(COLLECTION)
            .execute(&mut *fixture.lease().await)
            .await
            .expect("the removed row");
        let row = || {
            let connection = fixture.db.connection.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM knowledge_entries WHERE collection = ? AND entry_id = 'spec.a'",
                )
                .bind(COLLECTION)
                .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
                .await
                .expect("the row count")
            }
        };
        assert_eq!(row().await, 0);

        let root = fixture.db.repo_path.display().to_string();
        let sweeper = crate::spoke::entry::sweep::Sweeper::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            std::time::Duration::from_secs(600),
            8,
        );
        let second = sweeper.clone();
        let (arrived, mut reached) = tokio::sync::mpsc::unbounded_channel();
        let (release, parked) = tokio::sync::mpsc::unbounded_channel();
        crate::spoke::entry::gate::faults::arm_metadata_park(
            &format!("page:{root}"),
            arrived,
            parked,
        );
        // One task, two futures: the pass parks before its page read, and the other future takes the
        // fence there and holds it until the pass has answered.
        let pass = std::pin::pin!(async {
            let stop = || false;
            sweeper.run_pass(&stop).await
        });
        let take_fence = async {
            let _ = reached.recv().await;
            let fence = expect_ok(
                crate::spoke::entry::acquire(&fixture.db.connection).await,
                "the publication fence",
            );
            let _ = release.send(());
            fence
        };
        let (report, fence) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(pass, take_fence)
        })
        .await
        .expect("the pass leaves the page for the next pass instead of queueing");
        let report = report.expect("the pass");
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(
            report.metadata_reconciled + report.metadata_skipped + report.metadata_failures,
            0,
            "no document was attempted: the page could not be read"
        );
        assert_eq!(
            report.metadata_deferred, 1,
            "the deferred scan is visible, not indistinguishable from an empty tenant: {report:?}"
        );
        drop(fence);
        assert_eq!(row().await, 0, "the row waits for the next pass");

        let report = second.run_pass(&|| false).await.expect("the next pass");
        assert_eq!(report.failures, 0, "{report:?}");
        assert_eq!(report.metadata_reconciled, 1, "{report:?}");
        assert_eq!(report.metadata_deferred, 0, "the retry reached its page");
        assert_eq!(row().await, 1, "the next pass backfills it");
    }

    // A page of claims that owe no metadata row still advances the scan: each one counts as visited,
    // so the pass completes and the next page is reached instead of the same page repeating.
    #[tokio::test]
    async fn a_page_of_non_document_claims_still_advances_the_backfill() {
        let fixture = fixture().await;
        // The wire refuses a non-`spec.` document id, so such a claim can only come from a settle the
        // store wrote earlier; the scan must still walk past it.
        for entry_id in ["doc.a", "doc.b", "doc.c"] {
            sqlx::query(
                "INSERT INTO knowledge_claims \
                 (collection, entry_id, state, principal_id, request_id, created_at, updated_at) \
                 VALUES (?, ?, 'published', NULL, NULL, '2026-12-01T00:00:00Z', \
                         '2026-12-01T00:00:00Z')",
            )
            .bind(COLLECTION)
            .bind(entry_id)
            .execute(&mut *fixture.lease().await)
            .await
            .expect("the published claim");
        }
        let sweeper = crate::spoke::entry::sweep::Sweeper::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            std::time::Duration::from_secs(600),
            1,
        );
        for expected in [1, 1, 1, 0] {
            let report = tokio::time::timeout(
                std::time::Duration::from_secs(5),
                sweeper.run_pass(&|| false),
            )
            .await
            .expect("a page of non-document claims terminates the pass")
            .expect("the pass");
            assert_eq!(report.failures, 0, "{report:?}");
            assert_eq!(report.metadata_reconciled, 0, "{report:?}");
            assert_eq!(
                report.metadata_skipped, expected,
                "each pass visits exactly its budget and moves on: {report:?}"
            );
        }
    }

    // I-000257: the head-at-commit regression across the production gate and the production
    // sweeper. The gate decides a two-target batch and leaves its second head staged; the fixture
    // holds the gate's publication fence, drives the sweeper's pass to the settlement's fence
    // attempt on this thread, asserts no head moved, then releases and reads the settlement back
    // against both heads. No test-local fence and no worker thread: fence and pass are production.
    #[tokio::test]
    async fn a_sweep_settlement_waits_for_the_gate_fence_and_moves_both_heads() {
        let fixture = fixture().await;
        let head_lock = lock_head(&fixture, "spec.b");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-fenced-heads",
            request_digest: &digest(42),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        match expect_ok(gate(&fixture, &request).await, "the decided batch") {
            Receipt::InFlight => {}
            other => panic!("a held head leaves the batch decided: {other:?}"),
        }
        let operation = match operation_id(
            PRINCIPAL,
            &intent::operation_request_id(COLLECTION, "req-fenced-heads"),
        ) {
            Ok(operation) => operation,
            Err(error) => panic!("operation id: {error}"),
        };
        assert!(
            fixture.store.has_batch(&operation).expect("the decision"),
            "the batch decided"
        );
        // The batch published the target it could and left the held one for settlement.
        assert_eq!(head(&fixture, "spec.a").await.expect("alpha").version, 1);
        assert!(head(&fixture, "spec.b").await.is_none(), "beta never moved");
        let alpha_before = head_commit(&fixture, "spec.a").await;

        let sweeper = crate::spoke::entry::sweep::Sweeper::new(
            Arc::clone(&fixture.authorities),
            Arc::clone(&fixture.repos),
            std::time::Duration::from_secs(600),
            64,
        );
        // The guard a row-writing face holds while it reads a head and commits against it.
        let fence = expect_ok(
            crate::spoke::entry::acquire(&fixture.db.connection).await,
            "the publication fence",
        );
        // The head lock was the only other reason the roll-forward stayed busy.
        std::fs::remove_file(&head_lock).expect("the released head lock");

        let key = format!("sweep-settle:{}", fixture.db.repo_path.display());
        let stop = || false;
        let mut pass = std::pin::pin!(sweeper.run_pass(&stop));
        // Poll until the pass reports the fence attempt; nothing between that record and
        // `publish_fence` awaits, so this poll entered the fence the test holds. An unfenced
        // settlement would have rolled the head forward inside it.
        let mut at_fence = false;
        for _ in 0..1024 {
            let polled = std::future::poll_fn(|cx| {
                std::task::Poll::Ready(std::future::Future::poll(pass.as_mut(), cx))
            })
            .await;
            if crate::spoke::entry::sweep::gate::fence_attempted_at(
                fixture.store.repository_path(),
                &key,
            ) {
                assert!(
                    polled.is_pending(),
                    "the pass waits at the fence: {polled:?}"
                );
                at_fence = true;
                break;
            }
            assert!(polled.is_pending(), "the pass completed early: {polled:?}");
            tokio::task::yield_now().await;
        }
        assert!(at_fence, "the pass never reached its settlement's fence");
        assert!(
            head(&fixture, "spec.b").await.is_none(),
            "no head moved while the fence was held"
        );
        assert_eq!(
            head_commit(&fixture, "spec.a").await,
            alpha_before,
            "the settled target did not move either"
        );
        drop(fence);

        // The pass takes the fence now; if the release came after its short patience it skipped
        // the settlement instead, so a later pass is the one that settles.
        let mut report = pass.await.expect("the pass");
        assert_eq!(report.failures, 0, "{report:?}");
        if report.settled.is_empty() {
            report = sweeper.run_pass(&stop).await.expect("the settling pass");
        }
        assert!(report.settled.contains(&operation.key()), "{report:?}");
        assert_eq!(report.failures, 0, "{report:?}");
        let record = fixture
            .store
            .settled_outcome(&operation)
            .expect("the settled read")
            .expect("a settled record");
        for entry_id in ["spec.a", "spec.b"] {
            let recorded = record
                .outcomes
                .iter()
                .find(|outcome| outcome.entry_id == entry_id)
                .expect("every target of the decision");
            assert!(recorded.published, "{entry_id}: {recorded:?}");
            let settled_head = head(&fixture, entry_id).await.expect("the settled head");
            assert_eq!(settled_head.version, recorded.version, "{entry_id}");
            assert_eq!(
                head_commit(&fixture, entry_id).await.as_deref(),
                recorded.commit.as_deref(),
                "{entry_id}: the record names the head it committed"
            );
        }
    }

    // §2.3 step 4b: a revoked attempt refuses the stage and releases the reservation.
    //
    // The gate's own attempt is revoked by a concurrent release between `begin_attempt` and the
    // stage, which is exactly the window §2.2's 4a → 4b boundary names.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_revoked_attempt_refuses_the_stage() {
        let fixture = fixture().await;
        let revoker = second_handle(&fixture);
        // The gate parks right after I1′ installed the attempt, so this call's own attempt is the
        // one to revoke — and it is read from the attempt refs, because the parked call holds the
        // tenant's only SQLite connection for the length of the park.
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm("gate-stage:req-revoked");
        let gate = tokio::spawn({
            let connection = fixture.db.connection.clone();
            let store = Arc::clone(&fixture.store);
            let targets = vec![target("spec.a", None, &document(PATH_A, "part", "A."))];
            let request_digest = digest(30);
            async move {
                let request = GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-revoked",
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    targets,
                    dependencies: None,
                    lease_expires_at: LEASE,
                };
                super::write(&connection, &store, &request, bare_services()).await
            }
        });
        root_gate.wait_until_parked("gate-stage:req-revoked");

        let attempt = attempt_refs(&fixture)
            .into_iter()
            .next()
            .and_then(|path| path.file_name()?.to_str().map(str::to_owned))
            .expect("the gate created its attempt marker");
        revoker
            .discard(&AttemptCredential(attempt))
            .await
            .expect("the revocation");
        root_gate.release("gate-stage:req-revoked");
        let answer = gate.await.expect("the gate");

        let reject = expect_reject(answer, "the stage");
        assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
        assert_eq!(refusal_reason(&reject), Some(ATTEMPT_REVOKED));
        assert!(head(&fixture, "spec.a").await.is_none(), "no head moved");
        assert_eq!(
            row(&fixture, "req-revoked").await.state,
            IntentState::Released
        );
    }

    // §2.3 steps 4b, 6 and 7: the mapping every store refusal takes.
    //
    // Those three rows cannot be driven through this gate by a fixture — a consumed staging
    // credential never reaches a second stage, and a lost compare-and-swap is the decision itself
    // — so the mapping is checked directly, which is the whole of the gate's behavior for them.
    #[test]
    fn the_store_refusal_mapping_names_every_reason() {
        let revoked = store_refusal(KnowledgeError::AttemptRevoked, "the stage");
        assert_eq!(revoked.code, SpokeRejectCode::RevisionConflict);
        assert_eq!(refusal_reason(&revoked), Some(ATTEMPT_REVOKED));

        let expired = store_refusal(KnowledgeError::StagingExpired, "the stage");
        assert_eq!(expired.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&expired), Some(STAGING_EXPIRED));

        let moved = store_refusal(
            KnowledgeError::StaleBase {
                document: "mind_wren/spec.a".to_string(),
                expected: 2,
                current: 5,
            },
            "the publication",
        );
        assert_eq!(moved.code, SpokeRejectCode::RevisionConflict);
        let details = moved.details.as_ref().expect("details");
        assert_eq!(
            details.get("declared_version").and_then(Value::as_u64),
            Some(2)
        );
        assert_eq!(
            details.get("current_version").and_then(Value::as_u64),
            Some(5)
        );

        let exists = store_refusal(
            KnowledgeError::AlreadyExists("spec.a".to_string()),
            "the stage",
        );
        assert_eq!(exists.code, SpokeRejectCode::KnowledgeEntryAlreadyExists);

        let malformed = store_refusal(
            KnowledgeError::InvalidDocument("create with empty bytes".to_string()),
            "the stage",
        );
        assert_eq!(malformed.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            refusal_reason(&malformed),
            None,
            "the code-only `INVALID_INPUT` §2.3 names for a malformed document"
        );

        let fault = store_refusal(
            KnowledgeError::ProviderFailed("a torn object".to_string()),
            "the stage",
        );
        assert_eq!(fault.code, SpokeRejectCode::InternalError);
        assert_eq!(
            fault.details, None,
            "a fault carries no caller-facing detail"
        );
    }

    // F4: every target is fenced before any candidate is validated, so a format error on one
    // target can never answer in place of another target's version conflict — and the refusal
    // class does not depend on the input order.
    #[tokio::test]
    async fn every_target_is_fenced_before_any_is_validated() {
        let fixture = fixture().await;
        let seed = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-seed",
            request_digest: &digest(31),
            tool: "knowledge-port",
            targets: vec![target(
                "spec.b",
                None,
                &document("docs/spec.b", "part", "B."),
            )],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &seed).await, "the seeded document");

        // Target A is malformed (step 3) and target B declares a version that is not its head
        // (step 2). Step 2 runs for both targets first, so B's version conflict answers.
        let malformed = b"no metadata block here\n".to_vec();
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-precedence",
            request_digest: &digest(32),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &malformed),
                target(
                    "spec.b",
                    Some(9),
                    &document("docs/spec.b", "part", "B, revised."),
                ),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the two-target write");
        assert_eq!(
            reject.code,
            SpokeRejectCode::RevisionConflict,
            "target B's fence answers before target A's format rule: {reject:?}"
        );
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("declared_version")),
            Some(&Value::from(9_u64)),
            "the refusal names B's declared version"
        );
        assert!(head(&fixture, "spec.a").await.is_none());
        assert_eq!(head(&fixture, "spec.b").await.expect("b").version, 1);
        assert_eq!(
            row(&fixture, "req-precedence").await.state,
            IntentState::Released
        );
    }

    // F2: an attempt that I1′ does not install is revoked, so no orphaned marker outlives the
    // refusal. A row whose persisted targets differ from the request's is the deterministic
    // refusal I1′ gives (`DOCUMENT_REF_MISMATCH`), and it leaves the attempt unreferenced exactly
    // as a lost install race does.
    #[tokio::test]
    async fn an_attempt_that_i1_refuses_is_revoked() {
        let fixture = fixture().await;
        let request_digest = digest(33);
        // Seed this request's row against another target, with this request's own digest: the
        // key is taken and the bytes match, so step 1b is a replay and I1′ is what refuses.
        let seeded = [AdmittedTarget {
            collection: COLLECTION,
            entry_id: "spec.b",
            operation: TargetOperation::Create,
        }];
        expect_ok(
            mindcore_sqlite::entry::insert_intent(
                &fixture.db.connection,
                &NewIntent {
                    collection: COLLECTION,
                    principal_id: PRINCIPAL,
                    request_id: "req-mismatch",
                    session_id: SESSION,
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    compiler: compiler::VERSION,
                    targets: &seeded,
                    dependencies: &[],
                    lease_expires_at: LEASE,
                },
            )
            .await,
            "the seeded row",
        );
        assert!(attempt_refs(&fixture).is_empty(), "no attempt exists yet");

        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-mismatch",
            request_digest: &request_digest,
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the refused install");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            refusal_reason(&reject),
            Some(mindcore_sqlite::entry::DOCUMENT_REF_MISMATCH)
        );

        // The attempt the gate created is neither installed on the row nor left live: it is
        // revoked, which is the only state a later stage can read as "cannot publish".
        let markers = attempt_refs(&fixture);
        assert_eq!(markers.len(), 1, "exactly the gate's own attempt exists");
        let marker = markers[0]
            .file_name()
            .and_then(|name| name.to_str())
            .expect("the attempt name");
        // The revocation is the guard's, and this fixture's host revokes on its own worker: wait
        // for the terminal marker instead of assuming the drop ran inline.
        let mut revoked = false;
        for _ in 0..500 {
            if fixture.store.attempt_state(marker).expect("the marker")
                == Some(crate::knowledge::store::AttemptState::Revoked)
            {
                revoked = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(revoked, "the unreferenced attempt was revoked");
        assert_eq!(
            row(&fixture, "req-mismatch").await.attempt,
            None,
            "no row names the attempt"
        );
        assert!(head(&fixture, "spec.a").await.is_none());
    }

    // A lost I1′ install leaves nothing that will ever release its attempt: the gate revokes it
    // before the settlement, so the guards come back synchronously instead of through a detached
    // abandon the settlement would wait on.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lost_install_revokes_its_attempt_before_settling() {
        use std::any::Any;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use mindcore_spi::{BlockingJoin, Completion};
        use std::future::Future;
        use std::pin::Pin;

        /// A host whose executor never runs an abandoned cleanup: the gate cannot rely on it.
        struct Deferred {
            abandoned: Arc<AtomicUsize>,
        }
        impl Completion for Deferred {
            fn complete(
                &self,
                _task: Pin<Box<dyn Future<Output = ()> + Send + 'static>>,
            ) -> Result<(), BlockingJoin> {
                Err(BlockingJoin::new(Box::new(())))
            }

            fn complete_erased(
                &self,
                _task: Pin<Box<dyn Future<Output = Box<dyn Any + Send>> + Send + 'static>>,
            ) -> Result<Box<dyn Any + Send>, BlockingJoin> {
                Err(BlockingJoin::new(Box::new(())))
            }

            fn abandon(&self, cleanup: Box<dyn FnOnce() + Send + 'static>) {
                self.abandoned.fetch_add(1, Ordering::SeqCst);
                std::mem::forget(cleanup);
            }
        }

        let abandoned = Arc::new(AtomicUsize::new(0));
        let (worker, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let services = worker.with_completion(Arc::new(Deferred {
            abandoned: Arc::clone(&abandoned),
        }));
        let fixture = fixture_with_services(services.clone()).await;
        faults::arm("gate-lost-install:peer.acme/req-lost-sync");
        let request_digest = digest(35);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-lost-sync",
            request_digest: &request_digest,
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(
            super::write(&fixture.db.connection, &fixture.store, &request, &services).await,
            "the lost install",
        );
        assert_eq!(
            refusal_reason(&reject),
            Some(WRITE_UNSETTLED),
            "the row's receipt is the answer: {reject:?}"
        );
        assert_eq!(
            abandoned.load(Ordering::SeqCst),
            0,
            "the gate revoked the attempt itself instead of handing it to the host"
        );
        let markers = attempt_refs(&fixture);
        assert_eq!(markers.len(), 1, "the gate minted exactly one attempt");
        let marker = markers[0]
            .file_name()
            .and_then(|name| name.to_str())
            .expect("the attempt name");
        assert_eq!(
            fixture.store.attempt_state(marker).expect("the marker"),
            Some(crate::knowledge::store::AttemptState::Revoked),
            "the attempt is already revoked when the refusal returns"
        );
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "nothing published"
        );
    }

    // F1 + R2-1: a busy target that the batch's own settlement publishes before step 6b reads it
    // is answered from the settled record, and I2 records that — never the stale candidate.
    //
    // Deterministic: the gate parks between the decision and step 6b, so the test observes the
    // exact window §2.2's 6 → 6b boundary names. No sleep is involved.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_settlement_that_wins_the_busy_target_is_what_i2_records() {
        let fixture = fixture().await;
        let guard = lock_head(&fixture, "spec.b");
        let key = "gate-settle:peer.acme/req-settle";
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(key);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-settle",
            request_digest: &digest(41),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let gate = tokio::spawn({
            let connection = fixture.db.connection.clone();
            let store = Arc::clone(&fixture.store);
            let targets = vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ];
            let request_digest = digest(41);
            async move {
                let request = GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-settle",
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    targets,
                    dependencies: None,
                    lease_expires_at: LEASE,
                };
                super::write(&connection, &store, &request, bare_services()).await
            }
        });
        root_gate.wait_until_parked(key);

        // The window is real: the decision exists, A published, and B is still busy with no head.
        let operation = operation_id(
            PRINCIPAL,
            &intent::operation_request_id(COLLECTION, "req-settle"),
        )
        .expect("the operation id");
        assert!(
            fixture.store.has_batch(&operation).expect("decision"),
            "the decision landed before step 6b"
        );
        assert_eq!(head(&fixture, "spec.a").await.expect("a").version, 1);
        assert!(
            head(&fixture, "spec.b").await.is_none(),
            "the busy target has no head at this instant"
        );

        // Let the head go, so the settlement step 6b runs publishes B.
        std::fs::remove_file(&guard).expect("release the head");
        root_gate.release(key);
        let answer = expect_ok(gate.await.expect("the gate"), "the settling batch");

        // The settlement won the busy target, so the record is the answer and I2 records it.
        let outcomes = match answer {
            Receipt::Committed(outcomes) => outcomes,
            other => panic!("the settled record answers committed, not {other:?}"),
        };
        assert!(
            outcomes.iter().all(|outcome| outcome.published),
            "{outcomes:?}"
        );
        assert_eq!(head(&fixture, "spec.a").await.expect("a").version, 1);
        assert_eq!(head(&fixture, "spec.b").await.expect("b").version, 1);

        let observed = row(&fixture, "req-settle").await;
        assert_eq!(observed.receipt, Some(ReceiptState::Committed));
        let stored: Vec<Outcome> =
            serde_json::from_str(observed.outcomes.as_deref().expect("outcomes"))
                .expect("outcomes decode");
        let b = stored
            .iter()
            .find(|outcome| outcome.entry_id == "spec.b")
            .expect("B's outcome");
        assert!(
            b.published,
            "I2 records the settled publication, never the stale busy result: {stored:?}"
        );
        assert_eq!(
            b.commit,
            head_commit(&fixture, "spec.b").await,
            "the outcome names the commit the record published"
        );

        // Both claims are published — no reservation was deleted for a document that has a head.
        for entry_id in ["spec.a", "spec.b"] {
            let claim = expect_ok(
                mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, entry_id)
                    .await,
                "the claim",
            );
            assert_eq!(
                claim.as_ref().map(|claim| claim.state),
                Some(ClaimState::Published),
                "{entry_id} keeps a published claim: {claim:?}"
            );
        }
        let _ = request;
    }

    // QC3-05: a batch's decision settlement failure is the call's answer, never a success the
    // caller cannot tell from a clean write. The publication stands; the I2 row does not.
    #[tokio::test]
    async fn a_batch_whose_settlement_fails_refuses_instead_of_succeeding() {
        let fixture = fixture().await;
        faults::arm("gate-i2:peer.acme/req-batch-settle");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-batch-settle",
            request_digest: &digest(77),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(
            gate(&fixture, &request).await,
            "the failed batch settlement",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "the settlement's I2 failure answers INTERNAL_ERROR: {reject:?}"
        );
        // The publication itself is durable: the refusal is about the settlement, not the heads.
        assert_eq!(head(&fixture, "spec.a").await.expect("head a").version, 1);
        assert_eq!(head(&fixture, "spec.b").await.expect("head b").version, 1);
    }

    // F6 (I2 half): the single document's I2 write fails. §2.3 requires the write itself to answer
    // `INTERNAL_ERROR` — a caller that got success could not tell a durable write had failed —
    // and the **next** read to repair from the commit and the witness.
    #[tokio::test]
    async fn a_failed_i2_refuses_and_the_next_read_repairs() {
        let fixture = fixture().await;
        // This request is a single document: its own I2 site is the one this arm reaches.
        faults::arm("gate-i2-single:peer.acme/req-i2");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-i2",
            request_digest: &digest(42),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };

        // First half: the write answers the refusal it got, not a success.
        let reject = expect_reject(gate(&fixture, &request).await, "the failed I2");
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "§2.3's step-7 row is INTERNAL_ERROR: {reject:?}"
        );

        // The site that failed is this one: its one-shot arm is gone.
        assert!(
            !faults::fires("gate-i2-single:peer.acme/req-i2"),
            "the failure came from the single document's own I2 site"
        );

        // The commit and the settlement stand, and the row was not repaired by this call.
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
        assert_eq!(
            row(&fixture, "req-i2").await.state,
            IntentState::Staging,
            "a failure is never written as a success"
        );
        let claim = expect_ok(
            mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, "spec.a").await,
            "the claim",
        );
        assert_eq!(
            claim.as_ref().map(|claim| claim.state),
            Some(ClaimState::Reserved),
            "the failed I2 leaves the reservation as it found it: {claim:?}"
        );

        // Second half: the next read repairs from the commit and answers what it proves.
        let repaired = expect_ok(gate(&fixture, &request).await, "the repaired read");
        let outcomes = match repaired {
            Receipt::Committed(outcomes) => outcomes,
            other => panic!("the next read answers committed, not {other:?}"),
        };
        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].published);
        assert_eq!(outcomes[0].version, Some(1));
        assert_eq!(
            outcomes[0].commit,
            head_commit(&fixture, "spec.a").await,
            "the repaired outcome names the published commit"
        );

        // The repair wrote the terminal rows: claim promoted, intent settled.
        let claim = expect_ok(
            mindcore_sqlite::entry::read_claim(&fixture.db.connection, COLLECTION, "spec.a").await,
            "the claim",
        );
        assert_eq!(
            claim.as_ref().map(|claim| claim.state),
            Some(ClaimState::Published),
            "the reservation became a published claim: {claim:?}"
        );
        let observed = row(&fixture, "req-i2").await;
        assert_eq!(observed.state, IntentState::Settled);
        assert_eq!(observed.receipt, Some(ReceiptState::Committed));

        // A third read answers the same terminal state from the row alone.
        assert_eq!(
            expect_ok(gate(&fixture, &request).await, "the persisted replay"),
            Receipt::Committed(outcomes),
            "the persisted answer is stable"
        );
        assert_eq!(head(&fixture, "spec.a").await.expect("head").version, 1);
    }

    /// r6: a foreground replay owns a batch decided under the pre-upgrade principal-wide id when
    /// its record names this Mind. The replay settles that decision itself — the caller never waits
    /// for a sweeper pass — and answers terminal once the blocked target is released.
    #[tokio::test]
    async fn a_gate_replay_settles_its_own_legacy_decided_batch() {
        use mindcore_sqlite::entry::{insert_intent, AdmittedTarget, NewIntent, TargetOperation};

        let fixture = fixture().await;
        let request_id = "req-legacy-replay";
        let request_digest = digest(77);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id,
            request_digest: &request_digest,
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document("docs/spec.a", "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let admitted = [
            AdmittedTarget {
                collection: COLLECTION,
                entry_id: "spec.a",
                operation: TargetOperation::Create,
            },
            AdmittedTarget {
                collection: COLLECTION,
                entry_id: "spec.b",
                operation: TargetOperation::Create,
            },
        ];
        expect_ok(
            insert_intent(
                &fixture.db.connection,
                &NewIntent {
                    collection: COLLECTION,
                    principal_id: PRINCIPAL,
                    request_id,
                    session_id: SESSION,
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    compiler: "canonical-knowledge/2",
                    targets: &admitted,
                    dependencies: &[],
                    lease_expires_at: LEASE,
                },
            )
            .await,
            "the staging intent the replay will retry",
        );
        // The decision predates the operation-id move: it lives under the legacy id, and its
        // second target is blocked so the decision is unsettled.
        let legacy = operation_id(PRINCIPAL, request_id).expect("the legacy id");
        let attempt = fixture.store.begin_attempt().await.expect("the attempt");
        let guard = lock_head(&fixture, "spec.b");
        let mut candidates = Vec::new();
        for (entry_id, path) in [("spec.a", "docs/spec.a"), ("spec.b", "docs/spec.b")] {
            let candidate_document = DocumentRef {
                collection: COLLECTION.to_string(),
                entry_id: entry_id.to_string(),
            };
            let bytes = document(path, "part", entry_id);
            candidates.push(
                fixture
                    .store
                    .stage(StageRequest {
                        document: &candidate_document,
                        path,
                        bytes: &bytes,
                        expected_base: None,
                        attempt: &attempt,
                    })
                    .await
                    .expect("the candidate"),
            );
        }
        fixture
            .store
            .publish_batch_typed(&legacy, &attempt, &candidates, None, false)
            .await
            .expect("the legacy decision");
        assert!(
            !fixture
                .store
                .has_batch(
                    &operation_id(
                        PRINCIPAL,
                        &intent::operation_request_id(COLLECTION, request_id)
                    )
                    .expect("the scoped id")
                )
                .expect("no scoped decision"),
            "the decision is only under the legacy id"
        );
        assert!(
            head(&fixture, "spec.b").await.is_none(),
            "the blocked target is unpublished"
        );
        std::fs::remove_file(&guard).expect("release the blocked head");

        // The replay settles the legacy decision in the same call: no manual settle_pending.
        let answer = expect_ok(gate(&fixture, &request).await, "the legacy replay");
        assert!(
            matches!(answer, Receipt::Committed(_)),
            "the replay answers terminal, got {answer:?}"
        );
        assert!(
            head(&fixture, "spec.b").await.is_some(),
            "the replay's settlement published the released target"
        );
    }

    // F7: a replay of a live single write leaves an unrelated settleable decision untouched.
    //
    // `settle_pending` walks every decision in the tenant, so a request that owns none must not
    // run the pass at all. The unrelated batch is decided with a *free* head, so any pass would
    // settle it — which is what makes the absence observable.
    #[tokio::test]
    async fn a_live_replay_never_settles_an_unrelated_batch() {
        let fixture = fixture().await;
        // An unrelated request decides a batch and leaves it unsettled: no settlement runs on it.
        let other = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-other",
            request_digest: &digest(43),
            tool: "knowledge-port",
            targets: vec![
                target("spec.c", None, &document("docs/spec.c", "part", "C.")),
                target("spec.d", None, &document("docs/spec.d", "part", "D.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let other_operation = operation_id(
            PRINCIPAL,
            &intent::operation_request_id(COLLECTION, "req-other"),
        )
        .expect("the operation id");
        // The second target's head is held, so the batch is decided and no head moves. Releasing
        // the lock is what any settlement pass would act on, which is the observable this test
        // needs: if the replay runs a tenant-wide pass, these heads appear.
        let guard = lock_head(&fixture, "spec.d");
        let attempt = fixture.store.begin_attempt().await.expect("the attempt");
        let mut admitted = Vec::new();
        for (entry_id, path) in [("spec.c", "docs/spec.c"), ("spec.d", "docs/spec.d")] {
            let candidate_document = DocumentRef {
                collection: COLLECTION.to_string(),
                entry_id: entry_id.to_string(),
            };
            let bytes = document(path, "part", entry_id);
            admitted.push(
                fixture
                    .store
                    .stage(StageRequest {
                        document: &candidate_document,
                        path,
                        bytes: &bytes,
                        expected_base: None,
                        attempt: &attempt,
                    })
                    .await
                    .expect("the candidate"),
            );
        }
        fixture
            .store
            .publish_batch_typed(&other_operation, &attempt, &admitted, None, false)
            .await
            .expect("the unrelated decision");
        assert!(
            fixture.store.has_batch(&other_operation).expect("decision"),
            "the unrelated batch is decided and unsettled"
        );
        assert!(
            head(&fixture, "spec.d").await.is_none(),
            "the busy target was not published by the deciding pass"
        );
        std::fs::remove_file(&guard).expect("release the unrelated head");

        // This request replays with a live attempt and no decision of its own: its answer is
        // in-flight, and it must not run the tenant-wide pass that would settle the batch above.
        let live = "2099-01-01T00:00:00.000000000Z";
        let mine = [AdmittedTarget {
            collection: COLLECTION,
            entry_id: "spec.e",
            operation: TargetOperation::Create,
        }];
        expect_ok(
            mindcore_sqlite::entry::insert_intent(
                &fixture.db.connection,
                &NewIntent {
                    collection: COLLECTION,
                    principal_id: PRINCIPAL,
                    request_id: "req-mine",
                    session_id: SESSION,
                    request_digest: &digest(44),
                    tool: "knowledge-port",
                    compiler: compiler::VERSION,
                    targets: &mine,
                    dependencies: &[],
                    lease_expires_at: live,
                },
            )
            .await,
            "the replay's own row",
        );
        let my_attempt = fixture.store.begin_attempt().await.expect("my attempt");
        let observed = row(&fixture, "req-mine").await;
        expect_ok(
            intent::retry(
                &fixture.db.connection,
                &observed,
                &my_attempt.0,
                live,
                &mine,
            )
            .await,
            "my install",
        );

        let replay = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-mine",
            request_digest: &digest(44),
            tool: "knowledge-port",
            targets: vec![target(
                "spec.e",
                None,
                &document("docs/spec.e", "part", "E."),
            )],
            dependencies: None,
            lease_expires_at: live,
        };
        assert_eq!(
            expect_ok(gate_with_replay(&fixture, &replay).await, "the live replay"),
            (Receipt::InFlight, false),
            "a live attempt with no decision answers in flight, and replays nothing"
        );

        // The unrelated decision is exactly where it was: the tenant-wide pass never ran.
        assert!(
            fixture.store.has_batch(&other_operation).expect("decision"),
            "the unrelated batch was never settled by this replay"
        );
        assert!(
            fixture
                .store
                .settled_outcome(&other_operation)
                .expect("settled")
                .is_none(),
            "no settled record was written for the unrelated batch"
        );
        assert!(
            head(&fixture, "spec.d").await.is_none(),
            "the unrelated batch's busy head did not move: a tenant-wide pass would have settled it"
        );
        let _ = other;
    }

    // F3: a reused request id is judged before any target's claim conflict.
    #[tokio::test]
    async fn a_reused_request_id_outranks_a_claim_conflict() {
        let fixture = fixture().await;
        let first = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(34),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &first).await, "the first write");

        // A different request holds `spec.b`, and the reused id now names `spec.b` with different
        // bytes. The claim conflict must not mask the reuse.
        let mut conn = fixture.db.connection.acquire().await.expect("connection");
        expect_ok(
            reserve_claim_row(
                &mut conn,
                PRINCIPAL,
                "another-request",
                &ClaimTarget {
                    collection: COLLECTION,
                    entry_id: "spec.b",
                },
            )
            .await,
            "the reservation",
        );
        drop(conn);

        let reused = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-1",
            request_digest: &digest(35),
            tool: "knowledge-port",
            targets: vec![target(
                "spec.b",
                None,
                &document("docs/spec.b", "part", "B."),
            )],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &reused).await, "the reused id");
        assert_eq!(
            reject.code,
            SpokeRejectCode::IdempotencyConflict,
            "the digest answers, not the claim: {reject:?}"
        );
        assert_eq!(
            refusal_reason(&reject),
            Some(intent::REQUEST_DIGEST_MISMATCH)
        );
    }

    // F5: a missing attempt marker at a stage answers `ATTEMPT_REVOKED`, not `INTERNAL_ERROR`.
    //
    // The marker is removed between `begin_attempt` and the stage, which the gate's own install
    // hook makes deterministic.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_missing_attempt_marker_refuses_as_revoked() {
        let fixture = fixture().await;
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm("gate-stage:req-missing");
        let gate = tokio::spawn({
            let connection = fixture.db.connection.clone();
            let store = Arc::clone(&fixture.store);
            let targets = vec![target("spec.a", None, &document(PATH_A, "part", "A."))];
            let request_digest = digest(36);
            async move {
                let request = GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-missing",
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    targets,
                    dependencies: None,
                    lease_expires_at: LEASE,
                };
                super::write(&connection, &store, &request, bare_services()).await
            }
        });
        root_gate.wait_until_parked("gate-stage:req-missing");

        // Remove the marker itself, so the store answers `NotFound("attempt")` at the stage.
        for marker in attempt_refs(&fixture) {
            std::fs::remove_file(&marker).expect("remove the marker");
        }
        root_gate.release("gate-stage:req-missing");
        let answer = gate.await.expect("the gate");

        let reject = expect_reject(answer, "the missing attempt");
        assert_eq!(
            reject.code,
            SpokeRejectCode::RevisionConflict,
            "§2.3's revoked-or-missing row: {reject:?}"
        );
        assert_eq!(refusal_reason(&reject), Some(ATTEMPT_REVOKED));
        assert!(head(&fixture, "spec.a").await.is_none());
        assert_eq!(
            row(&fixture, "req-missing").await.state,
            IntentState::Released
        );
    }

    // F6: a competing update between the fence and the publication is refused by the store's own
    // compare-and-swap, and the loser's reservation is released.
    //
    // The competitor writes through its own handle: the parked gate holds this handle's tenant
    // exclusion and its only SQLite connection, so a second call on the same handle could not run
    // beside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_lost_publication_compare_and_swap_releases_the_reservation() {
        let fixture = fixture().await;
        // Opened before the park: recovery takes the attempt fences the parked publication holds.
        let rival_store = second_handle(&fixture);
        let seed = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-seed",
            request_digest: &digest(37),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        expect_ok(gate(&fixture, &seed).await, "the seeded version");

        // Park the writer right before its publication, then move the head under it.
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm("gate-publish:peer.acme/req-loser");
        let loser = tokio::spawn({
            let connection = fixture.db.connection.clone();
            let store = Arc::clone(&fixture.store);
            let targets = vec![target(
                "spec.a",
                Some(1),
                &document(PATH_A, "part", "A, from the loser."),
            )];
            let request_digest = digest(38);
            async move {
                let request = GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-loser",
                    request_digest: &request_digest,
                    tool: "knowledge-port",
                    targets,
                    dependencies: None,
                    lease_expires_at: LEASE,
                };
                super::write(&connection, &store, &request, bare_services()).await
            }
        });
        root_gate.wait_until_parked("gate-publish:peer.acme/req-loser");

        // The competing writer: another handle, its own attempt, its own version 2, published
        // directly. The parked loser holds this handle's tenant exclusion, not that one's.
        let rival = rival_store
            .begin_attempt()
            .await
            .expect("the rival attempt");
        let rival_document = DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: "spec.a".to_string(),
        };
        let rival_bytes = document(PATH_A, "part", "A, from the rival.");
        let candidate = rival_store
            .stage(StageRequest {
                document: &rival_document,
                path: PATH_A,
                bytes: &rival_bytes,
                expected_base: Some(1),
                attempt: &rival,
            })
            .await
            .expect("the rival candidate");
        rival_store
            .publish(&rival, &candidate)
            .await
            .expect("the rival publication");
        root_gate.release("gate-publish:peer.acme/req-loser");
        let answer = loser.await.expect("the loser");

        let reject = expect_reject(answer, "the lost swap");
        assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
        let details = reject.details.as_ref().expect("details");
        assert_eq!(
            details.get("declared_version").and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            details.get("current_version").and_then(Value::as_u64),
            Some(2)
        );
        let head = head(&fixture, "spec.a").await.expect("head");
        assert_eq!(head.version, 2, "the rival's version stands");
        assert_eq!(
            row(&fixture, "req-loser").await.state,
            IntentState::Released,
            "the loser released its reservation"
        );
        assert!(staging_refs(&fixture).is_empty(), "nothing stayed staged");
    }

    // §2.3 step 6b: a target that stays busy leaves the batch decided, and the answer is
    // `in_flight` with the claims still reserved.
    #[tokio::test]
    async fn a_busy_batch_target_answers_in_flight_and_keeps_its_decision() {
        let fixture = fixture().await;
        let guard = lock_head(&fixture, "spec.b");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-busy",
            request_digest: &digest(29),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let answer = expect_ok(gate(&fixture, &request).await, "the busy batch");
        assert_eq!(answer, Receipt::InFlight, "a decided batch has not settled");

        let operation = match operation_id(
            PRINCIPAL,
            &intent::operation_request_id(COLLECTION, "req-busy"),
        ) {
            Ok(operation) => operation,
            Err(error) => panic!("operation id: {error}"),
        };
        assert!(
            fixture.store.has_batch(&operation).expect("decision"),
            "the decision ref is retained, never abandoned"
        );
        let observed = row(&fixture, "req-busy").await;
        assert_eq!(observed.state, IntentState::Staging);
        assert_eq!(observed.receipt, None, "nothing terminal was written");

        std::fs::remove_file(&guard).expect("release the head");
        assert_eq!(
            expect_ok(gate(&fixture, &request).await, "the replay"),
            Receipt::Committed(vec![
                Outcome {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.a".to_string(),
                    published: true,
                    version: Some(1),
                    commit: head_commit(&fixture, "spec.a").await,
                    reason: None,
                },
                Outcome {
                    collection: COLLECTION.to_string(),
                    entry_id: "spec.b".to_string(),
                    published: true,
                    version: Some(1),
                    commit: head_commit(&fixture, "spec.b").await,
                    reason: None,
                },
            ]),
            "the replay settles the batch and answers its receipt"
        );
        assert_eq!(row(&fixture, "req-busy").await.state, IntentState::Settled);
    }

    // The replay flag names one fact only: a terminal receipt that already stood when the call
    // arrived. The busy batch's own answer is in flight, the call that settles it did that work,
    // and only the next same-key resend replays.
    #[tokio::test]
    async fn the_replay_flag_names_only_a_terminal_receipt_that_preceded_the_call() {
        let fixture = fixture().await;
        let guard = lock_head(&fixture, "spec.b");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-flag",
            request_digest: &digest(72),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        assert_eq!(
            expect_ok(gate_with_replay(&fixture, &request).await, "the busy batch"),
            (Receipt::InFlight, false),
            "a decided batch has no terminal receipt to replay"
        );
        std::fs::remove_file(&guard).expect("release the head");

        let (settled, replayed) =
            expect_ok(gate_with_replay(&fixture, &request).await, "the settlement");
        assert!(
            matches!(settled, Receipt::Committed(_)),
            "the resend settles its own decided batch: {settled:?}"
        );
        assert!(
            !replayed,
            "the call that settles its own batch is not replaying one"
        );

        let (replay, replayed) =
            expect_ok(gate_with_replay(&fixture, &request).await, "the resend");
        assert_eq!(replay, settled, "the terminal receipt answers unchanged");
        assert!(
            replayed,
            "a same-key resend of a terminal receipt is a replay"
        );
    }

    /// Q01-AC63: a same-request replay of a decided batch settles it, and the I2 is submitted by the
    /// settlement owner: cancelling the replay at the I2 seam still leaves the durable receipt.
    ///
    /// The busy-batch fixture is the deterministic producer: a locked target keeps the batch decided
    /// and proves nothing, so the replay reaches `settle_own_batch` exactly as production does.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_replay_cancelled_before_its_i2_still_settles_the_decided_batch() {
        let fixture = fixture().await;
        let guard = lock_head(&fixture, "spec.b");
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-busy-replay",
            request_digest: &digest(30),
            tool: "knowledge-port",
            targets: vec![
                target("spec.a", None, &document(PATH_A, "part", "A.")),
                target("spec.b", None, &document("docs/spec.b", "part", "B.")),
            ],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        assert_eq!(
            expect_ok(gate(&fixture, &request).await, "the busy batch"),
            Receipt::InFlight,
            "a target that stays busy leaves the batch decided"
        );
        let operation = operation_id(
            PRINCIPAL,
            &intent::operation_request_id(COLLECTION, "req-busy-replay"),
        )
        .expect("the scoped operation");
        assert!(
            fixture.store.has_batch(&operation).expect("decision"),
            "the decision ref is retained"
        );
        assert!(row(&fixture, "req-busy-replay").await.receipt.is_none());

        std::fs::remove_file(&guard).expect("release the head");
        let i2_key = format!("settle-i2:{PRINCIPAL}/req-busy-replay");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&i2_key);
        let services = bare_services().clone();
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(services.clone());
        let connection = fixture.db.connection.clone();
        let replay = {
            let services = services.clone();
            tokio::spawn(async move {
                let digest = digest(30);
                let request = GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id: "req-busy-replay",
                    request_digest: &digest,
                    tool: "knowledge-port",
                    targets: vec![
                        target("spec.a", None, &document(PATH_A, "part", "A.")),
                        target("spec.b", None, &document("docs/spec.b", "part", "B.")),
                    ],
                    dependencies: None,
                    lease_expires_at: LEASE,
                };
                super::write(&connection, &store, &request, &services).await
            })
        };
        let root_for_wait = fixture.store.repository_path().to_path_buf();
        let key_for_wait = i2_key.clone();
        tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked(&root_for_wait, &key_for_wait)
        })
        .await
        .expect("the replay's I2 seam");
        // The settlement worker holds the tenant's single connection while it is parked here.
        let observer = observer(&fixture).await;
        assert!(
            row_on(&observer, "req-busy-replay").await.receipt.is_none(),
            "the replay's I2 has not been written yet"
        );
        replay.abort();
        root_gate.release(&i2_key);
        let _ = replay.await;

        let mut receipt = None;
        for _ in 0..500 {
            let observed = row_on(&observer, "req-busy-replay").await;
            if observed.receipt.is_some() {
                receipt = Some(observed.receipt);
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(
            receipt.is_some(),
            "the settlement owner wrote the replay's I2 after the caller was cancelled"
        );
        assert_eq!(
            row_on(&observer, "req-busy-replay").await.state,
            IntentState::Settled,
            "the decided batch settled exactly once"
        );
    }

    // §2.3 step 1, semantic: a dependency naming one of the write's own targets.
    #[tokio::test]
    async fn a_self_dependency_refuses_before_any_reservation() {
        let fixture = fixture().await;
        let declared = serde_json::json!([
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1}
        ]);
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-self",
            request_digest: &digest(25),
            tool: "knowledge-port",
            targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
            dependencies: Some(&declared),
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the self dependency");
        assert_eq!(refusal_reason(&reject), Some(deps::DEPENDENCY_SELF));
        assert!(read_intent(&fixture, "req-self").await.is_none());
    }

    // §3.2 at the gate: the typed-port entry enforces the label itself, not only the wire split one
    // caller above it. A half-labelled target refuses before I1, so nothing is reserved.
    #[tokio::test]
    async fn a_target_outside_the_reserved_prefix_refuses_at_the_gate() {
        let fixture = fixture().await;
        let request = GateRequest {
            principal_id: PRINCIPAL,
            session_id: SESSION,
            request_id: "req-label",
            request_digest: &digest(26),
            tool: "knowledge-port",
            targets: vec![target("ke_half", None, &document(PATH_A, "part", "A."))],
            dependencies: None,
            lease_expires_at: LEASE,
        };
        let reject = expect_reject(gate(&fixture, &request).await, "the half-labelled target");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(refusal_reason(&reject), Some(DOCUMENT_LABEL_INVALID));
        assert!(
            read_intent(&fixture, "req-label").await.is_none(),
            "no intent"
        );
        assert!(head(&fixture, "ke_half").await.is_none(), "no head");
        assert!(attempt_refs(&fixture).is_empty(), "no attempt was minted");
    }

    // QC1-03 / QC1-R2-03: a real lost I1′ install answers a named retryable refusal, never `Ok`.
    //
    // Two admissions of one request reach I1′ on the same generation. The loser drives the gate
    // from a blocking thread — the thread the responder runs its admission on — and parks at the
    // gate's pre-install seam, after its attempt is minted and **before** `intent::retry`. The park
    // holds no SQLite connection, but it does hold an async worker if the caller is a task: sqlx
    // returns a finished connection on a worker, so a parked *task* starves a one-connection pool.
    // The blocking thread is the shape production uses and the only one that leaves the winner a
    // connection to take.
    //
    // The winner installs its attempt and releases its generation with the production calls its
    // own refusal leaves behind (`intent::retry`, then `sweep::release` — the gate's `unwind`), as
    // a second admission of the same request would. The loser's guarded update then names the
    // sequence it read before the park and matches nothing.
    //
    // The assertions pin the losing state rather than a fabricated one: the winner's released
    // generation is unchanged by the loser (same `attempt_seq`, no attempt installed over it, still
    // `Released`), nothing published, no receipt — and the loser's answer is `WRITE_UNSETTLED`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lost_install_race_refuses_instead_of_reporting_a_write() {
        let fixture = fixture().await;
        // A second handle over the same repository carries its own tenant exclusion: the parked
        // loser holds this handle's, so the winner publishes through the one the gate cannot see.
        let winner_store =
            GitDocumentStore::open(fixture.store.repository_path()).expect("a second handle");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm("gate-install:peer.acme/req-lost");
        let loser = tokio::task::spawn_blocking({
            let connection = fixture.db.connection.clone();
            let store = Arc::clone(&fixture.store);
            move || {
                let request_digest = digest(34);
                tokio::runtime::Handle::current().block_on(async move {
                    let request = GateRequest {
                        principal_id: PRINCIPAL,
                        session_id: SESSION,
                        request_id: "req-lost",
                        request_digest: &request_digest,
                        tool: "knowledge-port",
                        targets: vec![target("spec.a", None, &document(PATH_A, "part", "A."))],
                        dependencies: None,
                        lease_expires_at: LEASE,
                    };
                    super::write(&connection, &store, &request, bare_services()).await
                })
            }
        });
        root_gate.wait_until_parked("gate-install:peer.acme/req-lost");

        // The loser's own I1 is on disk and reserved, and the parked call minted its attempt in
        // Git but has not installed it on the row: that install is the step it is parked before.
        let observed = row(&fixture, "req-lost").await;

        // The winner: I1′ installs its attempt on the observed generation, then the production
        // release returns that generation to `released` with its attempt revoked.
        let winner = winner_store
            .begin_attempt()
            .await
            .expect("the winner's attempt");
        let admitted = [AdmittedTarget {
            collection: COLLECTION,
            entry_id: "spec.a",
            operation: TargetOperation::Create,
        }];
        let installed = expect_ok(
            intent::retry(
                &fixture.db.connection,
                &observed,
                &winner.0,
                LEASE,
                &admitted,
            )
            .await,
            "the winner's install",
        );
        // The winner's release, through the two production primitives the gate's unwind uses
        // (revoke the attempt, then transaction I3). `sweep::release` would take the tenant writer
        // exclusion the parked loser's mint guard still holds, and that is the fixture's own
        // ordering, not the race under test.
        winner_store
            .discard_sync(&winner)
            .expect("the winner revokes its attempt");
        let winning = row(&fixture, "req-lost").await;
        let released_row_is_winner = expect_ok(
            intent::release(&fixture.db.connection, &winning).await,
            "the winner's release",
        );
        let released = row(&fixture, "req-lost").await;

        // The loser resumes at I1′ and its guarded update matches nothing.
        root_gate.release("gate-install:peer.acme/req-lost");
        let reject = expect_reject(loser.await.expect("the loser"), "the loser");

        // What the winner left, and what the loser could not take.
        assert_eq!(
            observed.state,
            IntentState::Staging,
            "the loser's I1 reserved the row"
        );
        assert_eq!(installed, Some(observed.attempt_seq + 1));
        assert!(
            released_row_is_winner,
            "the winner left its generation released"
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::RevisionConflict,
            "`unknown` is a receipt lookup, never a successful put: {reject:?}"
        );
        assert_eq!(refusal_reason(&reject), Some(WRITE_UNSETTLED));
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "nothing published"
        );
        let after = row(&fixture, "req-lost").await;
        assert_eq!(
            after.state,
            IntentState::Released,
            "the loser did not re-open the released generation"
        );
        assert_eq!(
            after.attempt_seq, released.attempt_seq,
            "the loser did not advance the sequence"
        );
        assert_eq!(
            after.attempt.as_deref(),
            released.attempt.as_deref(),
            "the loser did not install an attempt over the winner's"
        );
        assert_eq!(
            after.receipt, None,
            "no receipt was written for a write that never happened"
        );
    }

    // ---------------------------------------------------------------------------------------
    // Q02 publication proofs: the worker's phases, the independent writer, and close/drain.
    // ---------------------------------------------------------------------------------------

    /// The tenant's authority database, which a second connection opens as an independent writer.
    fn database(fixture: &Fixture) -> PathBuf {
        fixture.db.directory.join("authority.sqlite3")
    }

    /// A second connection to the tenant's database: the independent writer a daemon meets, and the
    /// reader that observes durable rows while the worker still holds the tenant's one lease.
    struct Independent {
        path: PathBuf,
        connection: Arc<std::sync::Mutex<Option<sqlx::SqliteConnection>>>,
    }

    impl Independent {
        fn new(fixture: &Fixture) -> Self {
            Self {
                path: database(fixture),
                connection: Arc::default(),
            }
        }

        fn with<T>(&self, run: impl FnOnce(&mut sqlx::SqliteConnection) -> T) -> T {
            let mut slot = self.connection.lock().expect("the independent connection");
            if slot.is_none() {
                let options = sqlx::sqlite::SqliteConnectOptions::new().filename(&self.path);
                *slot = Some(
                    mindcore_sqlite::LocalExecutor::run(
                        <sqlx::SqliteConnection as sqlx::Connection>::connect_with(&options),
                    )
                    .expect("open the independent connection"),
                );
            }
            run(slot.as_mut().expect("an opened connection"))
        }

        /// Take SQLite's write lock, as a second process contends for it, and keep it until released.
        fn hold_fence(&self) {
            self.with(|connection| {
                mindcore_sqlite::LocalExecutor::run(
                    sqlx::query("BEGIN IMMEDIATE").execute(&mut *connection),
                )
                .expect("the independent writer takes the fence");
            });
        }

        fn release_fence(&self) {
            self.with(|connection| {
                mindcore_sqlite::LocalExecutor::run(
                    sqlx::query("ROLLBACK").execute(&mut *connection),
                )
                .expect("the independent writer releases the fence");
            });
        }

        /// This request's intent row, as `(state, receipt)`.
        fn intent(&self, request_id: &str) -> Option<(String, String)> {
            self.with(|connection| {
                let row = mindcore_sqlite::LocalExecutor::run(
                    sqlx::query(
                        "SELECT state, COALESCE(receipt, '') AS receipt FROM write_intents \
                         WHERE request_id = ?",
                    )
                    .bind(request_id)
                    .fetch_optional(&mut *connection),
                )
                .expect("read the intent row")?;
                Some((
                    sqlx::Row::get::<String, _>(&row, 0),
                    sqlx::Row::get::<String, _>(&row, 1),
                ))
            })
        }

        /// How many claims this document id carries in `state`.
        fn claims(&self, entry_id: &str, state: &str) -> i64 {
            self.with(|connection| {
                mindcore_sqlite::LocalExecutor::run(
                    sqlx::query_scalar::<_, i64>(
                        "SELECT COUNT(*) FROM knowledge_claims \
                         WHERE entry_id = ? AND state = ?",
                    )
                    .bind(entry_id)
                    .bind(state)
                    .fetch_one(&mut *connection),
                )
                .expect("count the claims")
            })
        }
    }

    /// Reads the worker registrations in the very poll that completes `closing`.
    ///
    /// Hand-polled, never spawned: a task of its own could be scheduled between the readiness and the
    /// read, which is the window a close regression must not be allowed to hide in.
    async fn registration_at_close<F>(
        closing: &mut std::pin::Pin<&mut F>,
        live: &std::sync::atomic::AtomicUsize,
    ) -> Result<(), mindcore_sqlite::StoreError>
    where
        F: std::future::Future<Output = Result<(), mindcore_sqlite::StoreError>>,
    {
        let mut observed = None;
        let closed = std::future::poll_fn(|context: &mut std::task::Context<'_>| {
            let ready = closing.as_mut().poll(context);
            if ready.is_ready() {
                observed = Some(live.load(std::sync::atomic::Ordering::SeqCst));
            }
            ready
        })
        .await;
        assert_eq!(
            observed,
            Some(0),
            "close resolved while the worker was still registered"
        );
        closed
    }

    /// Polls a close future once, without spawning it: it must still be pending.
    ///
    /// The close request is recorded before the first `Pending`, so this single poll is what a later
    /// release completes; nothing else runs between it and the caller's next statement.
    async fn poll_close_once<F>(closing: &mut std::pin::Pin<&mut F>) -> bool
    where
        F: std::future::Future<Output = Result<(), mindcore_sqlite::StoreError>>,
    {
        std::future::poll_fn(|context: &mut std::task::Context<'_>| {
            std::task::Poll::Ready(closing.as_mut().poll(context).is_pending())
        })
        .await
    }

    /// Block until a worker is parked at `key`, failing instead of hanging if none arrives.
    async fn wait_parked(root: PathBuf, key: String) {
        let named = key.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            receipt::gate::wait_until_parked_timeout(
                &root,
                &key,
                std::time::Duration::from_secs(10),
            )
        })
        .await
        .expect("the park waiter");
        outcome.unwrap_or_else(|error| panic!("{error} ({named})"));
    }

    /// The trace one publication worker records when it finishes its cleanup.
    async fn trace_of(request_id: &str) -> publication_trace::Trace {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            loop {
                if let Some(trace) = publication_trace::take(request_id) {
                    break trace;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the worker finished its cleanup")
    }

    /// One phase a cancellation can be observed in, at that phase's own entry.
    ///
    /// The fence's `BEGIN` is not among them: no seam on this branch can announce that the real
    /// `BEGIN` statement has been polled, and the lease's ownership is not evidence enough to
    /// cancel inside it.
    #[derive(Clone, Copy, Debug)]
    enum Phase {
        /// The fence opened and the publication's Git work has not run.
        Git,
        /// The Git work returned and the fence's terminal has not been decided.
        Terminal,
    }

    impl Phase {
        fn request_id(self) -> &'static str {
            match self {
                Self::Git => "req-cancel-phase-git",
                Self::Terminal => "req-cancel-phase-terminal",
            }
        }

        /// The park this phase is entered at.
        fn park(self) -> String {
            match self {
                Self::Git => format!("publication-git:{PRINCIPAL}/{}", self.request_id()),
                Self::Terminal => format!("publication-terminal:{PRINCIPAL}/{}", self.request_id()),
            }
        }
    }

    /// One published write, cancelled at `phase`, run against a real host worker.
    ///
    /// Every phase parks the worker at the phase's entry — after the fence opened, or after the Git
    /// half returned — and the test asserts the caller is still awaiting that job before it
    /// cancels, so no counter or elapsed time stands in for the phase.
    async fn cancel_at(phase: Phase) {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = phase.request_id();
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        let park = phase.park();
        root_gate.arm(&park);
        let writer = Independent::new(&fixture);

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "cancelled at its own phase");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(41),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root, park.clone()).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "{phase:?}: the write returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;

        root_gate.release(&park);
        // The worker finishes on the lease it still holds, exactly as an uncancelled one would.
        let trace = trace_of(request_id).await;
        assert!(
            trace.cancelled,
            "{phase:?}: the worker did not observe the caller's cancellation: {trace:?}"
        );
        assert!(
            trace.completion_ok && trace.answer_ok,
            "{phase:?}: the fence did not complete its job's answer: {trace:?}"
        );
        // The Git half already ran before the rollback, so the release settles the publication it
        // proves: no reservation outlives the worker and nothing is left to a later recovery pass.
        assert_eq!(
            writer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "{phase:?}: the cancelled publication left no terminal receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "published"),
            1,
            "{phase:?}: the publication's claim did not settle with its receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "{phase:?}: a reservation was stranded"
        );
        assert!(
            head(&fixture, "spec.a").await.is_some(),
            "{phase:?}: the Git half the receipt records does not stand"
        );
    }

    /// Q02 `I-000371`/`I-000379`: a writer held past the fence keeps the ordered release out of its
    /// own transaction, and that cleanup's refusal — not the fence's message — is the answer. The
    /// same request then publishes once the writer is gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_held_writer_makes_the_cleanup_refusal_the_answer() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = "req-held-writer";
        let park = format!("release:{PRINCIPAL}:{request_id}");
        let root = fixture.store.repository_path().to_path_buf();
        let root_gate = receipt::gate::RootGuard::new(&root);
        root_gate.arm(&park);
        fixture
            .db
            .connection
            .set_acquire_timeout(std::time::Duration::from_millis(200))
            .expect("a short window");
        let writer = Independent::new(&fixture);
        let anchor = format!("gate-fence:{PRINCIPAL}/{request_id}");
        root_gate.arm(&anchor);
        // The handle's begin gate pauses the publication fence's own `BEGIN` after its first poll,
        // so the phase is proved by the statement, not by the cleanup park that follows it.
        let hold = fixture.db.connection.hold_next_begin();

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "held writer");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(49),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        wait_parked(root.clone(), anchor.clone()).await;
        writer.hold_fence();
        root_gate.release(&anchor);
        // The fence's real `BEGIN` was polled: its answer is withheld by the gate while the writer
        // keeps SQLite's write lock, so the statement can only answer the fence deadline.
        tokio::time::timeout(std::time::Duration::from_secs(10), hold.entered())
            .await
            .expect("the publication fence's BEGIN was never polled");
        hold.release();
        // The deadline answers, and the worker enters its ordered release; the writer stays held.
        wait_parked(root, park.clone()).await;
        root_gate.release(&park);
        let answer = tokio::time::timeout(std::time::Duration::from_secs(10), writing)
            .await
            .expect("the cleanup did not answer under the held writer")
            .expect("the write task");
        let reject = expect_reject(answer, "the held writer's publication");
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "the cleanup's refusal is typed: {reject:?}"
        );
        // The cleanup's own refusal is the whole answer. The driver text is this workspace's SQLx
        // version's: if a dependency bump rewords it, pin the new observed text here, never a prefix.
        assert_eq!(
            reject.message,
            "the release transaction: error returned from database: (code: 5) database is locked",
            "the cleanup's own refusal did not reach the caller verbatim: {reject:?}"
        );
        // And the row it could not touch: still the caller's pending attempt, nothing released.
        assert_eq!(
            writer.intent(request_id),
            Some(("staging".to_owned(), String::new())),
            "the refused cleanup changed the intent it could not transact on"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            1,
            "the refused cleanup released a reservation it never owned the transaction for"
        );
        assert_eq!(writer.claims("spec.a", "published"), 0);

        writer.release_fence();
        let bytes = document("spec.a", "first", "held writer");
        let replayed = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            super::write(
                &fixture.db.connection,
                &fixture.store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(49),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &services,
            ),
        )
        .await
        .expect("the recovery write did not answer");
        assert!(
            matches!(replayed, SpokeResult::Ok(Receipt::Committed(_))),
            "the request the refused cleanup left behind is publishable: {replayed:?}"
        );
        assert!(head(&fixture, "spec.a").await.is_some(), "the write landed");
        assert_eq!(
            writer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "the recovered request carries its terminal receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "the recovery released the reservation the refused cleanup left"
        );
        assert_eq!(
            writer.claims("spec.a", "published"),
            1,
            "the recovered publication settled its claim"
        );
    }

    /// Q02 `I-000372`: a cancellation observed while the Git phase runs and while the fence's
    /// terminal is still undecided leaves one durable answer — the worker rolls its fence back, its
    /// release settles the publication the Git half made, and no claim is stranded.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn cancellation_at_the_git_and_terminal_phases_settles_the_receipt() {
        for phase in [Phase::Git, Phase::Terminal] {
            cancel_at(phase).await;
        }
    }

    /// Q02 `I-000372`: a caller cancelled while the fence's own `BEGIN` is in flight — the statement
    /// polled with its answer withheld by the handle's begin gate, and SQLite's write lock held by an
    /// independent writer — is finished by the worker on that same lease.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_while_the_fence_begin_is_in_flight_settles_the_receipt() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = "req-cancel-begin";
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        // The fence's `BEGIN` can only be kept busy after I1 is committed, so the writer takes the
        // lock at the step before the lease; the gate then withholds the statement's answer.
        let anchor = format!("gate-fence:{PRINCIPAL}/{request_id}");
        root_gate.arm(&anchor);
        let writer = Independent::new(&fixture);
        let hold = fixture.db.connection.hold_next_begin();

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "cancelled inside its begin");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(46),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root.clone(), anchor.clone()).await;
        writer.hold_fence();
        root_gate.release(&anchor);
        // The real `BEGIN` was polled and its answer is withheld: the phase is observed, not inferred.
        hold.entered().await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "the write returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;
        hold.release();
        writer.release_fence();

        let trace = trace_of(request_id).await;
        assert!(
            trace.cancelled,
            "the worker did not observe the caller's cancellation: {trace:?}"
        );
        assert!(
            trace.completion_ok && trace.answer_ok,
            "the fence did not complete its job's answer: {trace:?}"
        );
        assert_eq!(
            writer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "the cancelled publication left no terminal receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "published"),
            1,
            "the publication's claim did not settle with its receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "a reservation was stranded"
        );
        assert!(
            head(&fixture, "spec.a").await.is_some(),
            "the Git half the receipt records does not stand"
        );
    }

    /// Q02 `I-000372`/QC2: a multi-target batch cancelled at its terminal decision still gets the
    /// worker's own cleanup — no receipt the absent caller cannot read, and no reservation left on
    /// either target.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_cancelled_batch_still_gets_the_workers_cleanup() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = "req-cancel-batch-terminal";
        let park = format!("publication-i2:{PRINCIPAL}/{request_id}");
        let root = fixture.store.repository_path().to_path_buf();
        let root_gate = receipt::gate::RootGuard::new(&root);
        root_gate.arm(&park);

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes: Vec<Vec<u8>> = (0..2)
                .map(|index| document(&format!("spec.{index}"), "first", "cancelled batch"))
                .collect();
            let targets: Vec<Target> = bytes
                .iter()
                .enumerate()
                .map(|(index, bytes)| target(&format!("spec.{index}"), None, bytes))
                .collect();
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(50),
                    tool: "knowledge-port",
                    targets,
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        wait_parked(root, park.clone()).await;
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "the batch returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;
        root_gate.release(&park);

        let trace = trace_of(request_id).await;
        assert!(
            trace.cancelled && trace.completion_ok && trace.answer_ok,
            "the worker did not take the cancelled batch over: {trace:?}"
        );
        // Q01: the worker's own release settled the batch the Git half proved — the caller's absence
        // left neither target reserved and no receipt pending.
        let writer = Independent::new(&fixture);
        assert_eq!(
            trace.release,
            Some(sweep::Release::Settled),
            "the cancelled batch was not settled by the worker: {trace:?}"
        );
        assert_eq!(
            writer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "the cancelled batch carries its worker-written receipt"
        );
        for entry in ["spec.0", "spec.1"] {
            assert_eq!(
                writer.claims(entry, "published"),
                1,
                "{entry} did not settle with the batch receipt"
            );
            assert_eq!(
                writer.claims(entry, "reserved"),
                0,
                "{entry} kept a reservation the cancelled caller left"
            );
            assert!(
                head(&fixture, entry).await.is_some(),
                "{entry} did not publish"
            );
        }
    }

    /// Q02 `I-000371`/`I-000379`: a fence the deadline stops under an independent writer answers a
    /// typed refusal, runs its ordered release on the lease it still holds once the writer goes, and
    /// leaves the intent terminal with no reservation — the same request then publishes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_begin_releases_on_its_own_lease_once_the_writer_goes() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let request_id = "req-begin-handover";
        let park = format!("release:{PRINCIPAL}:{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&park);
        fixture
            .db
            .connection
            .set_acquire_timeout(std::time::Duration::from_millis(200))
            .expect("a short window");
        let writer = Independent::new(&fixture);
        // The fence's `BEGIN` can only be kept busy after I1 is committed and the attempt staged,
        // so the writer takes the lock at that step instead of before the write.
        let anchor = format!("gate-fence:{PRINCIPAL}/{request_id}");
        root_gate.arm(&anchor);

        let connection = fixture.db.connection.clone();
        let write_store = fixture.store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "failed begin");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(42),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root.clone(), anchor.clone()).await;
        writer.hold_fence();
        root_gate.release(&anchor);
        // The fence's `BEGIN` failed on the writer's lock and the worker entered its ordered release.
        wait_parked(root, park.clone()).await;
        // The cleanup runs on the lease the failed fence left, so no other caller can take it.
        let lease = fixture
            .db
            .connection
            .acquire_with_timeout(std::time::Duration::from_millis(50))
            .await
            .map(|_| ());
        assert!(
            matches!(&lease, Err(mindcore_sqlite::StoreError::AcquireTimeout)),
            "the cleanup did not run on the worker's own lease: {lease:?}"
        );
        // The writer goes while the cleanup is still in flight: its last transaction can acquire.
        writer.release_fence();
        root_gate.release(&park);

        // The fence's own BEGIN has to answer before this task does; the bound only keeps a broken
        // fence from hanging the suite and changes no production deadline.
        let reject = expect_reject(
            tokio::time::timeout(std::time::Duration::from_secs(10), writing)
                .await
                .expect("the fence's BEGIN did not answer")
                .expect("the write task"),
            "the failed fence",
        );
        assert_eq!(
            reject.code,
            SpokeRejectCode::InternalError,
            "a fence the deadline stopped is a typed refusal: {reject:?}"
        );
        assert!(
            reject
                .message
                .starts_with("the publication fence could not be completed"),
            "the release succeeded, so the fence's own failure is the answer: {reject:?}"
        );
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("released".to_owned()),
            "the cleanup did not reach its terminal intent state"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "the released intent kept a reservation"
        );
        assert_eq!(writer.claims("spec.a", "published"), 0);
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "a fence that never opened moved no head"
        );

        // Nothing is left for a recovery pass: the same request publishes on the connection alone.
        let bytes = document("spec.a", "first", "failed begin");
        let replayed = super::write(
            &fixture.db.connection,
            &fixture.store,
            &GateRequest {
                principal_id: PRINCIPAL,
                session_id: SESSION,
                request_id,
                request_digest: &digest(42),
                tool: "knowledge-port",
                targets: vec![target("spec.a", None, &bytes)],
                dependencies: None,
                lease_expires_at: LEASE,
            },
            &services,
        )
        .await;
        assert!(
            matches!(replayed, SpokeResult::Ok(Receipt::Committed(_))),
            "the request whose fence failed is publishable: {replayed:?}"
        );
        assert!(head(&fixture, "spec.a").await.is_some(), "the write landed");
    }

    /// Q02 `I-000372`: a cancellation observed while the worker's ordered release is in flight is
    /// finished by that worker — the intent releases, its reservation goes, and the registration
    /// drains — so no cleanup is stranded behind a caller that disappeared.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancellation_inside_the_release_finishes_the_cleanup() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let request_id = "req-cancel-release";
        let park = format!("release:{PRINCIPAL}:{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&park);
        // The publication panics inside its fence: its rollback is observed, then the worker's own
        // ordered release runs on the lease it holds.
        faults::arm(&format!("gate-publish-panic:{PRINCIPAL}/{request_id}"));

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "cancelled in its release");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(43),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root, park.clone()).await;
        let lease = fixture
            .db
            .connection
            .acquire_with_timeout(std::time::Duration::from_millis(50))
            .await
            .map(|_| ());
        assert!(
            matches!(&lease, Err(mindcore_sqlite::StoreError::AcquireTimeout)),
            "the release did not run on the worker's own lease: {lease:?}"
        );
        let writer = Independent::new(&fixture);
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("staging".to_owned()),
            "the release wrote its terminal row before the cancellation"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the worker was not registered while its cleanup was in flight"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "the write returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;

        root_gate.release(&park);
        // The registration ends with the cleanup's last statement, so it is the drain's own proof.
        let mut drained = false;
        for _ in 0..500 {
            if live.load(std::sync::atomic::Ordering::SeqCst) == 0 {
                drained = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(drained, "the cancelled caller's registration never drained");
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("released".to_owned()),
            "the cleanup the caller abandoned did not release the intent"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "the abandoned cleanup kept the reservation"
        );
        assert!(
            head(&fixture, "spec.a").await.is_none(),
            "a publication that panicked moved no head"
        );
    }

    /// Q02 `I-000373`: `close` cannot overtake a publication worker parked before its receipt. The
    /// drain registration is live then; the poll that completes `close` observes it at zero, and an
    /// independent connection afterwards finds the receipt persisted.
    #[tokio::test(flavor = "current_thread")]
    async fn close_waits_for_a_publication_parked_before_its_receipt() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let request_id = "req-close-i2";
        let park = format!("publication-i2:{PRINCIPAL}/{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&park);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "closed before its receipt");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(44),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root, park.clone()).await;
        let writer = Independent::new(&fixture);
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("staging".to_owned()),
            "the receipt is not written before I2"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the worker was not registered while it ran"
        );

        // The original close future is polled by hand and awaited once: no task of its own can run
        // between its readiness and the registration read below.
        let closer = fixture.db.connection.clone();
        let mut closing = std::pin::pin!(async move { closer.close().await });
        assert!(
            poll_close_once(&mut closing.as_mut()).await,
            "close answered while the worker still held its lease"
        );
        // An external handle is dropped while close is pending: the worker, its registration and
        // the request outlive it. (The fixture's own handle belongs to this tree's scaffolding and
        // cannot be dropped without removing the temporary root the worker is writing to.)
        drop(fixture.db.connection.clone());
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "dropping an external handle ended the worker's registration"
        );
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("staging".to_owned()),
            "the receipt was written while close was still waiting"
        );
        // The caller goes while its fence already stands: the receipt is still the worker's, and the
        // caller's own post-receipt discard can no longer add a registration to this registry.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "the write returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;

        root_gate.release(&park);
        // The registry is read in the poll that completes close: a nonzero count there fails this
        // case. What follows is an independent connection's read, taken after close resolved.
        // The bound only keeps a broken close from hanging the suite; it does not schedule the close
        // or the worker, whose order is what the assertions above pin.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            registration_at_close(&mut closing.as_mut(), &live),
        )
        .await
        .expect("the close did not finish")
        .expect("the close");
        assert_eq!(
            writer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "the independent read after close did not see the committed receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "published"),
            1,
            "the claim settled with the receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "the independent read after close still records a reservation"
        );
        let trace = trace_of(request_id).await;
        assert!(
            trace.cancelled && trace.completion_ok && trace.answer_ok,
            "the worker did not finish the receipt a closed handle waited for: {trace:?}"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the worker's registrations did not drain"
        );
    }

    /// Q02 `I-000373`: a second external handle on the same database, opened through the public store
    /// API rather than cloned from the fixture's own. It exists while `close` is pending and is
    /// dropped before close completes; the fixture's `TenantDb` is never dropped. This does not show
    /// that close completes while that handle is still alive.
    #[tokio::test(flavor = "current_thread")]
    async fn close_is_independent_of_an_external_handle_on_the_same_database() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let request_id = "req-close-external";
        let park = format!("publication-i2:{PRINCIPAL}/{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&park);
        // The external read-only handle is the one this case drops; the close future, its request
        // and the worker are not touched by it.
        let external = mindcore_sqlite::MindStore::open_read_only(&database(&fixture))
            .await
            .expect("a read-only handle on the tenant's database");

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "closed with an external handle");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(47),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root, park.clone()).await;
        let writer = Independent::new(&fixture);
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("staging".to_owned()),
            "the receipt is not written before I2"
        );
        let closer = fixture.db.connection.clone();
        let mut closing = std::pin::pin!(async move { closer.close().await });
        assert!(
            poll_close_once(&mut closing.as_mut()).await,
            "close answered while the worker still held its lease"
        );
        // The external handle is the one this case drops; the close future, its request and the
        // worker are not touched by it.
        drop(external);
        // The caller goes at the receipt boundary, so the registry holds only the worker's ownership
        // at the moment close resolves.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "the write returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;
        root_gate.release(&park);

        // The bound only keeps a broken close from hanging the suite; it does not schedule the close
        // or the worker, whose order is what the assertions above pin.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            registration_at_close(&mut closing.as_mut(), &live),
        )
        .await
        .expect("the close did not finish")
        .expect("the close");
        assert_eq!(
            writer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "the independent read after close did not see the committed receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "published"),
            1,
            "the claim settled with the receipt"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "the independent read after close still records a reservation"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the worker's registrations did not drain"
        );
    }

    /// Q02 `I-000373`: the fixture's own handle — the last external `ConnectionHandle` of the
    /// tenant's connection once its writer is gone — can be dropped without touching the `TenantDb`
    /// or the temporary root, and the close already requested on that connection still completes.
    #[tokio::test(flavor = "current_thread")]
    async fn close_completes_after_the_last_external_handle_is_dropped() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let request_id = "req-close-last-handle";
        let park = format!("publication-i2:{PRINCIPAL}/{request_id}");
        let root = fixture.store.repository_path().to_path_buf();
        let root_gate = receipt::gate::RootGuard::new(&root);
        root_gate.arm(&park);
        // Opened before the drop, so the rows are read by a connection that holds no handle.
        let observer = Independent::new(&fixture);

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let mut writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "closed by its last handle");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(48),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        wait_parked(root, park.clone()).await;
        assert_eq!(
            observer.intent(request_id).map(|(state, _)| state),
            Some("staging".to_owned()),
            "the receipt is not written before I2"
        );
        let closer = fixture.db.connection.clone();
        let mut closing = std::pin::pin!(async move { closer.close().await });
        assert!(
            poll_close_once(&mut closing.as_mut()).await,
            "close answered while the worker still held its lease"
        );
        // The writer's own clone goes with its task, so the fixture's handle is the last external one.
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(100), &mut writing)
                .await
                .is_err(),
            "the write returned before the caller was cancelled"
        );
        writing.abort();
        let _ = writing.await;

        // Only the record is dismantled: the temporary root stays alive, and its `TenantDb` fields
        // are moved out one by one so the last external handle can be dropped on its own.
        let Fixture {
            _temp,
            authorities,
            repos,
            db,
            store: _fixture_store,
        } = fixture;
        drop(repos);
        drop(authorities);
        let Ok(mindcore_sqlite::TenantDb { connection, .. }) = Arc::try_unwrap(db) else {
            panic!("another owner still holds the fixture's tenant record");
        };
        drop(connection);
        assert!(
            !_temp.path().as_os_str().is_empty(),
            "the temporary root is still held"
        );

        root_gate.release(&park);
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            registration_at_close(&mut closing.as_mut(), &live),
        )
        .await
        .expect("the close did not finish")
        .expect("the close");
        assert_eq!(
            observer.intent(request_id),
            Some(("settled".to_owned(), "committed".to_owned())),
            "the independent read after close did not see the committed receipt"
        );
        assert_eq!(
            observer.claims("spec.a", "published"),
            1,
            "the claim settled with the receipt"
        );
        assert_eq!(
            observer.claims("spec.a", "reserved"),
            0,
            "the independent read after close still records a reservation"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the worker's registrations did not drain"
        );
    }

    /// Q02 `I-000373`: `close` cannot overtake the worker's ordered release either: the worker is
    /// parked inside its cleanup with the lease and its registration held; the poll that completes
    /// `close` observes the registration at zero, and an independent connection afterwards finds the
    /// released intent.
    #[tokio::test(flavor = "current_thread")]
    async fn close_waits_for_a_publication_parked_inside_its_release() {
        let (services, _ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture_with_services(services.clone()).await;
        let live = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_mutating_work_registry(Arc::new(CountingRegistry {
                live: Arc::clone(&live),
            }));
        let request_id = "req-close-release";
        let park = format!("release:{PRINCIPAL}:{request_id}");
        let root_gate = receipt::gate::RootGuard::new(fixture.store.repository_path());
        root_gate.arm(&park);
        faults::arm(&format!("gate-publish-panic:{PRINCIPAL}/{request_id}"));

        let connection = fixture.db.connection.clone();
        let write_store = store.clone();
        let write_services = services.clone();
        let writing = tokio::spawn(async move {
            let bytes = document("spec.a", "first", "closed inside its release");
            super::write(
                &connection,
                &write_store,
                &GateRequest {
                    principal_id: PRINCIPAL,
                    session_id: SESSION,
                    request_id,
                    request_digest: &digest(45),
                    tool: "knowledge-port",
                    targets: vec![target("spec.a", None, &bytes)],
                    dependencies: None,
                    lease_expires_at: LEASE,
                },
                &write_services,
            )
            .await
        });

        let root = fixture.store.repository_path().to_path_buf();
        wait_parked(root, park.clone()).await;
        let lease = fixture
            .db
            .connection
            .acquire_with_timeout(std::time::Duration::from_millis(50))
            .await
            .map(|_| ());
        assert!(
            matches!(&lease, Err(mindcore_sqlite::StoreError::AcquireTimeout)),
            "the release did not run on the worker's own lease: {lease:?}"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the worker was not registered while its cleanup was in flight"
        );

        let closer = fixture.db.connection.clone();
        let mut closing = std::pin::pin!(async move { closer.close().await });
        assert!(
            poll_close_once(&mut closing.as_mut()).await,
            "close answered while the release still held its lease"
        );
        // An external handle is dropped while the release is in flight; the request survives it.
        drop(fixture.db.connection.clone());
        let writer = Independent::new(&fixture);
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("staging".to_owned()),
            "the release wrote its terminal row while close was still waiting"
        );

        root_gate.release(&park);
        // The registry is read in the poll that completes close; the reads below are taken after it,
        // on an independent connection.
        // The bound only keeps a broken close from hanging the suite; it does not schedule the close
        // or the worker, whose order is what the assertions above pin.
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            registration_at_close(&mut closing.as_mut(), &live),
        )
        .await
        .expect("the close did not finish")
        .expect("the close");
        assert_eq!(
            writer.intent(request_id).map(|(state, _)| state),
            Some("released".to_owned()),
            "the independent read after close did not see the released intent"
        );
        assert_eq!(
            writer.claims("spec.a", "reserved"),
            0,
            "the independent read after close still records a reservation"
        );
        assert_eq!(
            live.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "the worker's registrations did not drain"
        );
        let reject = expect_reject(writing.await.expect("the write task"), "the panicked write");
        assert_eq!(
            reject.message, "the host blocking service failed to finish a job",
            "the panic is contained as the host's own refusal: {reject:?}"
        );
    }
}
