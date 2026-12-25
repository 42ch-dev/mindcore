//! The write intent's lifecycle over one tenant authority database: I1, I1′, I3.
//!
//! The statement layer in `mindcore_sqlite::entry` owns one rule per transaction; this module owns
//! the questions the gate asks of that layer, each answered by the composition that leaves no
//! half-written state:
//!
//! - [`admit`] is I1 (`write-entry-orchestration.md` §1.4) plus the digest-reuse rule (§1.3):
//!   `(principal_id, request_id)` is the intent key, so a replay of the same bytes is the same
//!   logical write and a replay carrying different bytes is a conflict.
//! - [`retry`] is I1′: it advances under the sequence the caller observed when it decided the
//!   retry, so two retries that decided from one observation cannot both advance.
//! - [`release`] is I3: it releases under the sequence its revocation was based on and deletes
//!   this request's own reservations, so a newer attempt is left standing.
//!
//! [`retry`] and [`release`] take the row the caller observed and never read it again. A fresh
//! read inside either rule would turn a stale observation into a valid one: the release would
//! hand a newer attempt's sequence to the guarded update and free claims whose Git marker is still
//! live, and the retry would accept whatever a concurrent winner had just written and advance a
//! second time without revoking it.
//!
//! The transitions reachable here are `staging → released` (I3), `staging → staging` and
//! `released → staging` (I1′). `staging → settled` is I2's and is written by the receipt's owners;
//! `settled` is terminal, so [`retry`] answers `None` and the caller decides from the row again.

use mindcore_sqlite::entry::{
    advance_intent, insert_intent, read_intent_in, release_claims_on, AdmittedTarget, ClaimTarget,
    NewIntent, WriteIntent,
};
use mindcore_sqlite::{ConnectionHandle, ConnectionLease};
use spoke_operations::{SpokeReject, SpokeRejectCode, SpokeResult};

#[cfg(test)]
use mindcore_sqlite::entry::read_intent;

/// The `details.reason` of a refusal naming a request id already used with different bytes.
pub const REQUEST_DIGEST_MISMATCH: &str = mindcore_sqlite::entry::REQUEST_DIGEST_MISMATCH;

/// The store's operation key for one write: the request id scoped by its target Mind, so two Minds
/// reusing one caller id are two operations in the document store as well as two intents.
pub(crate) fn operation_request_id(collection: &str, request_id: &str) -> String {
    format!("{collection}\u{0}{request_id}")
}

/// What I1 did with the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// The key was free: the intent is `staging` and its targets are `reserved`.
    Fresh,
    /// The key already holds this request's bytes: the caller decides from that row and stages
    /// nothing, because the write it names may already be in flight or decided.
    Replay,
}

/// Transaction I1 behind the digest-reuse rule.
///
/// The insert is the decision, and a taken key is answered by the row it collided with: the same
/// bytes are [`Admission::Replay`] (the caller re-decides from that row,
/// `write-entry-orchestration.md` §2.4) and different bytes are an `IDEMPOTENCY_CONFLICT`, leaving
/// the first intent untouched. The insert reserves nothing a replay keeps — its transaction rolls
/// back as a whole — so a replayed request writes no row and moves no claim.
pub async fn admit(
    connection: &ConnectionHandle,
    intent: &NewIntent<'_>,
) -> SpokeResult<Admission> {
    match insert_intent(connection, intent).await {
        SpokeResult::Ok(()) => SpokeResult::Ok(Admission::Fresh),
        SpokeResult::Reject(reject) if reject.code == SpokeRejectCode::IdempotencyConflict => {
            // The only conflict I1 answers is the intent key: the bytes decide what it meant.
            match read_intent_in(
                connection,
                intent.collection,
                intent.principal_id,
                intent.request_id,
            )
            .await
            {
                SpokeResult::Ok(Some(existing)) => same_request(&existing, intent.request_digest),
                SpokeResult::Ok(None) => SpokeResult::Reject(reject),
                SpokeResult::Reject(read) => SpokeResult::Reject(read),
            }
        }
        SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
    }
}

/// Answer a key that already holds an intent by comparing the bytes the two requests carry.
///
/// The digest covers the operation request object, so two different payloads never share one
/// (§1.3): an equal digest is the same logical write, and a different one is a reused id.
fn same_request(existing: &WriteIntent, request_digest: &str) -> SpokeResult<Admission> {
    if existing.request_digest == request_digest {
        return SpokeResult::Ok(Admission::Replay);
    }
    let mut details = serde_json::Map::new();
    details.insert(
        "reason".to_string(),
        serde_json::Value::String(REQUEST_DIGEST_MISMATCH.to_string()),
    );
    SpokeResult::Reject(SpokeReject {
        code: SpokeRejectCode::IdempotencyConflict,
        message: "this request id already holds an intent for a different payload".to_string(),
        details: Some(details),
    })
}

/// Transaction I1′: advance the observed intent to `staging` under a new attempt.
///
/// `observed` is the row the caller decided the retry from — the receipt read that answered
/// `unknown` (§2.4) — and its sequence is passed unchanged to the guarded update. Two retries that
/// decided from one observation therefore carry the same sequence, and the second one's update
/// matches nothing: it re-reads the row and re-decides instead of advancing a second time under an
/// attempt nobody revoked. `None` is the answer to every way the row did not move (a settled row,
/// an advance or release by another pass, an absent key), and every one of them has the same next
/// step. The caller's targets must be the observed row's own set; the statement layer refuses
/// anything else.
pub async fn retry(
    connection: &ConnectionHandle,
    observed: &WriteIntent,
    attempt: &str,
    lease_expires_at: &str,
    targets: &[AdmittedTarget<'_>],
) -> SpokeResult<Option<i64>> {
    // Test evidence for the cancellation window: the retry has entered its statement.
    #[cfg(test)]
    retry_probe::enter(&observed.request_id);
    advance_intent(
        connection,
        &observed.principal_id,
        &observed.request_id,
        observed.attempt_seq,
        attempt,
        lease_expires_at,
        targets,
    )
    .await
}

/// Test-visible evidence that one install retry entered its statement.
///
/// The cancellation fixture needs to cancel a real `gate::write` *inside* `intent::retry`, not at a
/// seam before it. A test holds the authority database's write lock, waits for this signal, and only
/// then aborts the caller.
#[cfg(test)]
pub(crate) mod retry_probe {
    use std::collections::HashSet;
    use std::sync::{Condvar, LazyLock, Mutex};

    /// Every request whose retry has entered its statement and has not yet been observed. A keyed
    /// set, not one global slot: tests run in parallel and must never observe each other's retry.
    static STATE: LazyLock<(Mutex<HashSet<String>>, Condvar)> =
        LazyLock::new(|| (Mutex::new(HashSet::new()), Condvar::new()));

    pub(crate) fn enter(request_id: &str) {
        let (state, signal) = &*STATE;
        state
            .lock()
            .expect("the retry probe")
            .insert(request_id.to_owned());
        signal.notify_all();
    }

    /// Wait (bounded) until **that** request's retry entered its statement.
    pub(crate) fn wait_entered(request_id: &str, timeout: std::time::Duration) -> bool {
        let (state, signal) = &*STATE;
        let deadline = std::time::Instant::now() + timeout;
        let mut seen = state.lock().expect("the retry probe");
        loop {
            if seen.contains(request_id) {
                return true;
            }
            let now = std::time::Instant::now();
            if now >= deadline {
                return false;
            }
            let (guard, outcome) = signal
                .wait_timeout(seen, deadline - now)
                .expect("the retry probe");
            seen = guard;
            if outcome.timed_out() && !seen.contains(request_id) {
                return false;
            }
        }
    }

    /// Forget the observed entry, so a later test with a reused id starts clean.
    pub(crate) fn take(request_id: &str) {
        let (state, _) = &*STATE;
        state.lock().expect("the retry probe").remove(request_id);
    }
}

/// Transaction I3: release the observed intent and delete this request's reservations.
///
/// `observed` is the snapshot the caller's R1/R2 revocation was based on (§5.3), and its sequence
/// is the only one the guarded update accepts: a release that arrives after a retry advanced the
/// row matches nothing, answers `false` and deletes nothing, so a newer attempt keeps its
/// reservation until its own attempt is revoked. The targets are the observed row's — an intent's
/// targets are the write's identity and never change — which is why the release deletes every
/// claim this request holds and no other. A `settled` intent, an intent another pass already
/// released, and an absent key all answer `false`.
pub async fn release(connection: &ConnectionHandle, observed: &WriteIntent) -> SpokeResult<bool> {
    let mut lease = match crate::spoke::entry::acquire(connection).await {
        SpokeResult::Ok(lease) => lease,
        SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
    };
    release_on(&mut lease, observed).await
}

/// Transaction I3 on a lease the release worker already holds.
pub(crate) async fn release_on(
    lease: &mut ConnectionLease,
    observed: &WriteIntent,
) -> SpokeResult<bool> {
    let targets: Vec<ClaimTarget<'_>> = observed
        .targets
        .iter()
        .map(|target| ClaimTarget {
            collection: &target.collection,
            entry_id: &target.entry_id,
        })
        .collect();
    release_claims_on(
        lease,
        &observed.principal_id,
        &observed.request_id,
        observed.attempt_seq,
        &targets,
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_sqlite::entry::{
        read_claim, ClaimState, IntentState, ReceiptState, TargetOperation, CLAIM_RESERVED,
    };
    use mindcore_sqlite::{TenantAuthorities, TenantDb};
    use serde_json::{json, Value};
    use spoke_operations::jcs_sha256_hex;
    use std::sync::Arc;
    use tempfile::TempDir;

    const PRINCIPAL: &str = "peer.acme";
    const REQUEST: &str = "req-0001";
    const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
    const COLLECTION: &str = "mind_wren";

    struct Tenant {
        _temp: TempDir,
        db: Arc<TenantDb>,
    }

    async fn tenant() -> Tenant {
        let temp = TempDir::new().expect("temporary root");
        let authorities = expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        );
        let db = expect_ok(authorities.for_tenant("acme").await, "acme");
        Tenant { _temp: temp, db }
    }

    /// One write request's identity: the key and the digest of the bytes it carries.
    struct Record {
        principal_id: String,
        request_id: String,
        digest: String,
    }

    impl Record {
        fn new(principal_id: &str, request_id: &str, body: &Value) -> Self {
            Self {
                principal_id: principal_id.to_string(),
                request_id: request_id.to_string(),
                digest: expect_ok(jcs_sha256_hex(body), "the request digest"),
            }
        }

        fn intent<'a>(&'a self, targets: &'a [AdmittedTarget<'a>]) -> NewIntent<'a> {
            NewIntent {
                collection: COLLECTION,
                principal_id: &self.principal_id,
                request_id: &self.request_id,
                session_id: "session-7",
                request_digest: &self.digest,
                tool: "knowledge-port",
                compiler: "canonical-knowledge/2",
                targets,
                dependencies: &[],
                lease_expires_at: LEASE,
            }
        }
    }

    fn target(entry_id: &'static str) -> AdmittedTarget<'static> {
        AdmittedTarget {
            collection: COLLECTION,
            entry_id,
            operation: TargetOperation::Create,
        }
    }

    fn expect_ok<T>(result: SpokeResult<T>, context: &str) -> T {
        match result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => panic!("{context}: {reject:?}"),
        }
    }

    fn expect_reject<T: std::fmt::Debug>(result: SpokeResult<T>, context: &str) -> SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(value) => panic!("{context}: expected a refusal, got {value:?}"),
        }
    }

    fn reason(reject: &SpokeReject) -> Option<&str> {
        reject.details.as_ref()?.get("reason")?.as_str()
    }

    async fn intent(
        connection: &mindcore_sqlite::ConnectionHandle,
        principal_id: &str,
        request_id: &str,
    ) -> Option<WriteIntent> {
        expect_ok(
            read_intent(connection, principal_id, request_id).await,
            "the intent",
        )
    }

    /// The row a caller sees when it makes a decision, and hands to [`retry`] or [`release`].
    async fn observe(connection: &mindcore_sqlite::ConnectionHandle) -> WriteIntent {
        intent(connection, PRINCIPAL, REQUEST)
            .await
            .expect("the intent the caller observes")
    }

    async fn intent_count(connection: &mindcore_sqlite::ConnectionHandle) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM write_intents")
            .fetch_one(&mut *connection.acquire().await.expect("the tenant's connection"))
            .await
            .expect("the intent count")
    }

    async fn claim(
        connection: &mindcore_sqlite::ConnectionHandle,
    ) -> Option<mindcore_sqlite::entry::Claim> {
        expect_ok(
            read_claim(connection, COLLECTION, "spec.policy").await,
            "the claim",
        )
    }

    /// Transaction I2 is the receipt's owners'; a terminal row is what it leaves behind.
    async fn settle(
        connection: &mindcore_sqlite::ConnectionHandle,
        principal_id: &str,
        request_id: &str,
    ) {
        let settled = sqlx::query(
            "UPDATE write_intents SET state = 'settled', receipt = 'committed', \
                 outcomes = '[]', updated_at = ? WHERE principal_id = ? AND request_id = ?",
        )
        .bind("2030-01-01T00:00:01.000000000Z")
        .bind(principal_id)
        .bind(request_id)
        .execute(&mut *connection.acquire().await.expect("the tenant's connection"))
        .await
        .expect("the settled row");
        assert_eq!(settled.rows_affected(), 1, "the fixture settles one row");
    }

    #[tokio::test]
    async fn admitting_a_request_stages_its_intent_and_reserves_its_target() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];

        let admission = expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "the admission",
        );
        assert_eq!(admission, Admission::Fresh);

        let stored = observe(&tenant.db.connection).await;
        assert_eq!(stored.state, IntentState::Staging);
        assert_eq!(stored.attempt, None);
        assert_eq!(stored.attempt_seq, 0);
        assert_eq!(stored.request_digest, record.digest);
        assert_eq!(stored.session_id, "session-7");
        assert_eq!(stored.targets.len(), 1);
        assert_eq!(stored.targets[0].entry_id, "spec.policy");

        let claim = claim(&tenant.db.connection)
            .await
            .expect("the admission reserves its target");
        assert_eq!(claim.state, ClaimState::Reserved);
        assert_eq!(claim.principal_id.as_deref(), Some(PRINCIPAL));
        assert_eq!(claim.request_id.as_deref(), Some(REQUEST));
    }

    #[tokio::test]
    async fn replaying_the_same_bytes_answers_replay_and_writes_nothing() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];

        expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "first",
        );
        let before = observe(&tenant.db.connection).await;

        let admission = expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "the replay",
        );
        assert_eq!(admission, Admission::Replay);
        assert_eq!(
            observe(&tenant.db.connection).await,
            before,
            "a replay rewrites no column"
        );
    }

    #[tokio::test]
    async fn a_replayed_id_with_different_bytes_is_refused() {
        let tenant = tenant().await;
        let first = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let second = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v2"}));
        assert_ne!(first.digest, second.digest, "different bytes, one key");
        let targets = [target("spec.policy")];

        expect_ok(
            admit(&tenant.db.connection, &first.intent(&targets)).await,
            "the first admission",
        );
        let stored = observe(&tenant.db.connection).await;

        let reject = expect_reject(
            admit(&tenant.db.connection, &second.intent(&targets)).await,
            "the reused id",
        );
        assert_eq!(reject.code, SpokeRejectCode::IdempotencyConflict);
        assert_eq!(reason(&reject), Some(REQUEST_DIGEST_MISMATCH));
        assert_eq!(
            observe(&tenant.db.connection).await,
            stored,
            "the first intent stands untouched"
        );
    }

    #[tokio::test]
    async fn two_principals_hold_one_request_id_independently() {
        let tenant = tenant().await;
        let acme = Record::new("peer.acme", REQUEST, &json!({"state": "one"}));
        let globex = Record::new("peer.globex", REQUEST, &json!({"state": "two"}));
        let acme_targets = [target("spec.acme")];
        let globex_targets = [target("spec.globex")];

        assert_eq!(
            expect_ok(
                admit(&tenant.db.connection, &acme.intent(&acme_targets)).await,
                "acme"
            ),
            Admission::Fresh
        );
        assert_eq!(
            expect_ok(
                admit(&tenant.db.connection, &globex.intent(&globex_targets)).await,
                "globex"
            ),
            Admission::Fresh,
            "the same id under another principal is another key"
        );
        assert_eq!(intent_count(&tenant.db.connection).await, 2);
    }

    #[tokio::test]
    async fn a_concurrent_admission_race_records_one_intent() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];

        let request_intent = record.intent(&targets);
        let (left, right) = tokio::join!(
            admit(&tenant.db.connection, &request_intent),
            admit(&tenant.db.connection, &request_intent),
        );
        let left = expect_ok(left, "the left admission");
        let right = expect_ok(right, "the right admission");
        assert_ne!(left, right, "one race admits and one replays");
        assert_eq!(intent_count(&tenant.db.connection).await, 1);

        let claim = claim(&tenant.db.connection)
            .await
            .expect("the admitted target is reserved");
        assert_eq!(claim.request_id.as_deref(), Some(REQUEST));
    }

    #[tokio::test]
    async fn releasing_a_staging_intent_frees_its_reservation_once() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];
        expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "admit",
        );

        let observed = observe(&tenant.db.connection).await;
        assert!(
            expect_ok(
                release(&tenant.db.connection, &observed).await,
                "the release"
            ),
            "a staging intent releases"
        );
        let released = observe(&tenant.db.connection).await;
        assert_eq!(released.state, IntentState::Released);
        assert_eq!(released.attempt_seq, 0);
        assert!(
            claim(&tenant.db.connection).await.is_none(),
            "the release deletes this request's reservation"
        );

        assert!(
            !expect_ok(
                release(&tenant.db.connection, &observed).await,
                "the second release"
            ),
            "a released intent has nothing left to release"
        );
        assert_eq!(
            observe(&tenant.db.connection).await,
            released,
            "a second release moves nothing"
        );
    }

    #[tokio::test]
    async fn a_released_intent_returns_to_staging_only_through_a_retry() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];
        expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "admit",
        );

        let observed = observe(&tenant.db.connection).await;
        expect_ok(
            release(&tenant.db.connection, &observed).await,
            "the first release",
        );
        let released = observe(&tenant.db.connection).await;

        let seq = expect_ok(
            retry(
                &tenant.db.connection,
                &released,
                "attempt-a",
                LEASE,
                &targets,
            )
            .await,
            "the first retry",
        );
        assert_eq!(seq, Some(1));
        let staged = observe(&tenant.db.connection).await;
        assert_eq!(staged.state, IntentState::Staging);
        assert_eq!(staged.attempt.as_deref(), Some("attempt-a"));
        assert_eq!(staged.attempt_seq, 1);
        assert_eq!(
            claim(&tenant.db.connection)
                .await
                .expect("the retry re-reserves the target")
                .state,
            ClaimState::Reserved
        );

        // The second round trip releases and advances the sequence it observed, not a fixed one.
        expect_ok(
            release(&tenant.db.connection, &staged).await,
            "the second release",
        );
        let released = observe(&tenant.db.connection).await;
        let seq = expect_ok(
            retry(
                &tenant.db.connection,
                &released,
                "attempt-b",
                LEASE,
                &targets,
            )
            .await,
            "the second retry",
        );
        assert_eq!(seq, Some(2));
        let staged = observe(&tenant.db.connection).await;
        assert_eq!(staged.attempt.as_deref(), Some("attempt-b"));
        assert_eq!(staged.attempt_seq, 2);
        assert_eq!(
            claim(&tenant.db.connection)
                .await
                .expect("the second retry re-reserves the target")
                .state,
            ClaimState::Reserved
        );
    }

    #[tokio::test]
    async fn two_retries_from_one_observation_advance_once() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];
        expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "admit",
        );
        let staged = observe(&tenant.db.connection).await;
        expect_ok(release(&tenant.db.connection, &staged).await, "the release");

        // Both retries decided from this one row, so both carry its sequence — and the second
        // enters I1′ after the first has committed.
        let observed = observe(&tenant.db.connection).await;
        let first = expect_ok(
            retry(
                &tenant.db.connection,
                &observed,
                "attempt-a",
                LEASE,
                &targets,
            )
            .await,
            "the first retry",
        );
        let second = expect_ok(
            retry(
                &tenant.db.connection,
                &observed,
                "attempt-b",
                LEASE,
                &targets,
            )
            .await,
            "the second retry",
        );

        assert_eq!(first, Some(1), "the observation authorised one advance");
        assert_eq!(
            second, None,
            "the loser matches nothing and has to re-decide"
        );
        let stored = observe(&tenant.db.connection).await;
        assert_eq!(stored.attempt_seq, 1);
        assert_eq!(stored.state, IntentState::Staging);
        assert_eq!(
            stored.attempt.as_deref(),
            Some("attempt-a"),
            "the winner's attempt is the one recorded"
        );
        assert_eq!(
            claim(&tenant.db.connection)
                .await
                .expect("the winner's reservation stands")
                .state,
            ClaimState::Reserved
        );
    }

    #[tokio::test]
    async fn a_release_off_a_revoked_attempt_frees_nothing() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];
        expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "admit",
        );

        // The release decision's snapshot is the one its R1/R2 revocation ran against.
        let decided = observe(&tenant.db.connection).await;
        expect_ok(
            release(&tenant.db.connection, &decided).await,
            "the release",
        );
        let released = observe(&tenant.db.connection).await;
        expect_ok(
            retry(
                &tenant.db.connection,
                &released,
                "attempt-b",
                LEASE,
                &targets,
            )
            .await,
            "the retry that advances past the revoked attempt",
        );
        let advanced = observe(&tenant.db.connection).await;
        assert_eq!(advanced.attempt_seq, 1);
        assert_eq!(advanced.state, IntentState::Staging);

        assert!(
            !expect_ok(
                release(&tenant.db.connection, &decided).await,
                "the stale release"
            ),
            "the revoked attempt's sequence releases nothing"
        );
        assert_eq!(
            observe(&tenant.db.connection).await,
            advanced,
            "the newer attempt's row is untouched"
        );
        assert_eq!(
            claim(&tenant.db.connection)
                .await
                .expect("the newer attempt keeps its reservation")
                .state,
            ClaimState::Reserved
        );
    }

    #[tokio::test]
    async fn a_settled_intent_never_returns_to_staging() {
        let tenant = tenant().await;
        let record = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let targets = [target("spec.policy")];
        expect_ok(
            admit(&tenant.db.connection, &record.intent(&targets)).await,
            "admit",
        );
        settle(&tenant.db.connection, PRINCIPAL, REQUEST).await;
        let settled = observe(&tenant.db.connection).await;

        assert_eq!(
            expect_ok(
                retry(
                    &tenant.db.connection,
                    &settled,
                    "attempt-a",
                    LEASE,
                    &targets
                )
                .await,
                "the retry"
            ),
            None,
            "a settled intent has no attempt to stage"
        );
        let after = observe(&tenant.db.connection).await;
        assert_eq!(after, settled, "the terminal row is untouched");
        assert_eq!(after.state, IntentState::Settled);
        assert_eq!(after.receipt, Some(ReceiptState::Committed));

        assert!(
            !expect_ok(
                release(&tenant.db.connection, &settled).await,
                "the release"
            ),
            "a settled intent cannot be released"
        );
        let claim = claim(&tenant.db.connection)
            .await
            .expect("the settled intent's claim is left as it was");
        assert_eq!(claim.state, ClaimState::Reserved);
    }

    #[tokio::test]
    async fn a_retry_that_cannot_obtain_its_target_leaves_the_intent_released() {
        let tenant = tenant().await;
        let first = Record::new(PRINCIPAL, REQUEST, &json!({"state": "v1"}));
        let second = Record::new(PRINCIPAL, "req-0002", &json!({"state": "v2"}));
        let targets = [target("spec.policy")];
        expect_ok(
            admit(&tenant.db.connection, &first.intent(&targets)).await,
            "the first admission",
        );
        let staged = observe(&tenant.db.connection).await;
        expect_ok(release(&tenant.db.connection, &staged).await, "the release");
        expect_ok(
            admit(&tenant.db.connection, &second.intent(&targets)).await,
            "the competing admission",
        );

        let released = observe(&tenant.db.connection).await;
        let reject = expect_reject(
            retry(
                &tenant.db.connection,
                &released,
                "attempt-a",
                LEASE,
                &targets,
            )
            .await,
            "the retry",
        );
        assert_eq!(reject.code, SpokeRejectCode::RevisionConflict);
        assert_eq!(reason(&reject), Some(CLAIM_RESERVED));
        assert_eq!(
            observe(&tenant.db.connection).await,
            released,
            "the advanced rows roll back together"
        );
        assert_eq!(
            claim(&tenant.db.connection)
                .await
                .expect("the competing request still holds the claim")
                .request_id
                .as_deref(),
            Some("req-0002")
        );
    }
}
