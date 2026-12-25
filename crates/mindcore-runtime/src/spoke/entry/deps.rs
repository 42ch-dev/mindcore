//! The declared dependency set: its parse, its pre-decision check and its post-publication finding.
//!
//! [`declare`] reads `entry.extensions.mindcore.dependencies` (§4.1) into the typed triples the
//! intent stores, in the canonical order `(collection, entry_id, version)`; the value is rebuilt
//! from the parsed members, never copied from the request bytes. [`check_dependencies_sync`] is §4.2:
//! one read of every named head after the last stage and before the decision point, `discard` on a
//! mismatch, and a refusal naming every mismatch in declaration order. [`observe_dependency_moves`]
//! is §4.3's Git half: the heads are re-read **before** I2 opens, and its answer is plain data.
//! Findings are written only by the settlement path (`Settlement` → `insert_finding_row`), inside
//! the guarded I2 that makes the receipt terminal, so no other caller can persist a finding.
//!
//! The set never enters `StageRequest` (§4.4): enforcement is orchestrator-side, and the triples
//! reach the commit through the `Write-Dependencies` trailer instead.
//!
//! **The caller is a later plan.** [`observe_dependency_moves`] is called from the receipt's
//! settlement path in this crate; what no caller does yet is the write gate itself — parsing
//! `entry.extensions.mindcore.dependencies`, calling [`declare`] when the intent is built and
//! [`check_dependencies_sync`] after the last stage — because that gate is
//! `knowledge-write-admission` tasks 2–3, which owns the per-tenant selection and the wire split the
//! gate needs. Until it lands, a write through today's daemon declares nothing and is checked
//! against nothing. The gap is visible here rather than silent, and the plan that closes it is
//! named.

use crate::knowledge::store::GitDocumentStore;
#[cfg(test)]
use mindcore_spi::knowledge::PublishOutcome;
use mindcore_spi::knowledge::{AttemptCredential, DocumentRef, DocumentStore};
use mindcore_sqlite::entry::{Dependency, DependencyMove, IntentTarget, WriteIntent};
use serde_json::{Map, Value};
use spoke_operations::{spoke_reject, SpokeRejectCode, SpokeResult};

macro_rules! ok {
    ($result:expr) => {
        match $result {
            SpokeResult::Ok(value) => value,
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        }
    };
}

/// `details.reason` of a declaration that repeats one `(collection, entry_id, version)` triple.
pub const DEPENDENCY_DUPLICATE: &str = "DEPENDENCY_DUPLICATE";

/// `details.reason` of a declaration naming one of the write's own targets.
pub const DEPENDENCY_SELF: &str = "DEPENDENCY_SELF";

/// `details.reason` of a check that found a declared version no longer at the head.
pub const DEPENDENCY_MOVED: &str = "DEPENDENCY_MOVED";

/// The wire bound on one declaration (§4.1).
const MAX_DEPENDENCIES: usize = 64;

/// Parse and canonicalize the wire declaration (§4.1).
///
/// `declaration` is `entry.extensions.mindcore.dependencies` as it arrived; `None` is an absent
/// member and declares nothing. A member that is not an object with a non-empty `collection` and
/// `entry_id` and an integer `version` of at least 1 is `INVALID_INPUT`; so is an array over 64
/// entries, and so is a document declared twice: §4.2 compares each declaration against the
/// document's single head, so two versions of one document could never both match and the write
/// would be refused as moved. The accepted set is sorted by `(collection, entry_id, version)` — the
/// version tie-breaker only orders distinct documents — so the stored value, the trailer order and
/// the check's order are all one canonical spelling.
pub fn declare(
    declaration: Option<&Value>,
    targets: &[IntentTarget],
) -> SpokeResult<Vec<Dependency>> {
    let Some(declaration) = declaration else {
        return SpokeResult::Ok(Vec::new());
    };
    let Some(members) = declaration.as_array() else {
        return invalid("the dependency declaration must be an array".to_string());
    };
    if members.len() > MAX_DEPENDENCIES {
        return invalid(format!(
            "a write may declare at most {MAX_DEPENDENCIES} dependencies"
        ));
    }
    let mut dependencies = Vec::with_capacity(members.len());
    for member in members {
        if !member.is_object() {
            return invalid(format!(
                "a dependency must be an object with collection, entry_id and version: {member}"
            ));
        }
        let Ok(dependency) = serde_json::from_value::<Dependency>(member.clone()) else {
            return invalid(format!(
                "a dependency must be an object with collection, entry_id and version: {member}"
            ));
        };
        if dependency.collection.is_empty() || dependency.entry_id.is_empty() {
            return invalid("a dependency's collection and entry id must be non-empty".to_string());
        }
        if dependency.version == 0 {
            return invalid(format!(
                "dependency {}/{} must name a version of at least 1",
                dependency.collection, dependency.entry_id
            ));
        }
        dependencies.push(dependency);
    }
    dependencies.sort_by(|left, right| {
        (&left.collection, &left.entry_id, left.version).cmp(&(
            &right.collection,
            &right.entry_id,
            right.version,
        ))
    });
    for pair in dependencies.windows(2) {
        if pair[0].collection == pair[1].collection && pair[0].entry_id == pair[1].entry_id {
            return invalid_reason(
                DEPENDENCY_DUPLICATE,
                format!(
                    "dependency {}/{} is declared more than once",
                    pair[0].collection, pair[0].entry_id
                ),
            );
        }
    }
    for dependency in &dependencies {
        if targets.iter().any(|target| {
            target.collection == dependency.collection && target.entry_id == dependency.entry_id
        }) {
            return invalid_reason(
                DEPENDENCY_SELF,
                format!(
                    "dependency {}/{} is one of the write's own targets",
                    dependency.collection, dependency.entry_id
                ),
            );
        }
    }
    SpokeResult::Ok(dependencies)
}

/// The post-staging check (§4.2), for the worker that already holds the tenant's ownership.
///
/// Reads every declared head once, and on the first mismatch — after the whole set has been read,
/// so one refusal names all of them — discards the attempt's staged candidates and refuses
/// `DEPENDENCY_MOVED`. The revocation uses the synchronous body because the calling write already
/// holds the tenant exclusion: taking it again here would deadlock the publication against itself.
/// It runs before the refusal leaves this function, so a caller that receives it cannot publish
/// this attempt's candidates. An intent that never recorded an attempt has no staging set.
pub fn check_dependencies_sync(store: &GitDocumentStore, intent: &WriteIntent) -> SpokeResult<()> {
    if intent.dependencies.is_empty() {
        return SpokeResult::Ok(());
    }
    let moved = ok!(moved_dependencies_sync(store, &intent.dependencies));
    if moved.is_empty() {
        return SpokeResult::Ok(());
    }
    if let Some(attempt) = &intent.attempt {
        let attempt = AttemptCredential(attempt.clone());
        if let Err(error) = store.discard_sync(&attempt) {
            if let Some(reject) = error.host_blocking_refusal() {
                return SpokeResult::Reject(reject);
            }
            return internal(format!(
                "the staged candidates could not be discarded after a dependency move: {error}"
            ));
        }
    }
    moved_refusal(&moved)
}

/// The post-publication finding (§4.3), observed: one head read per declared dependency.
///
/// This is the **Git half**, and it must run before the caller opens I2
/// (`tenant-authority.md` §2.1: no Git operation runs inside a SQLite transaction, and a read
/// counts). The moved set it answers is plain data; the settlement path writes it with the receipt.
///
/// An unmoved set, or an intent that declared nothing, answers an empty vector: nothing is
/// recorded and the write stands.
pub async fn observe_dependency_moves(
    store: &GitDocumentStore,
    intent: &WriteIntent,
) -> SpokeResult<Vec<DependencyMove>> {
    if intent.dependencies.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    moved_dependencies(store, &intent.dependencies).await
}

/// The same observation for a worker that already owns the Git cleanup.
///
/// The release's direct Git segment runs on the publication worker, so it reads the heads with the
/// store's synchronous primitive instead of submitting to the queue it is occupying.
pub(crate) fn observe_dependency_moves_sync(
    store: &GitDocumentStore,
    intent: &WriteIntent,
) -> SpokeResult<Vec<DependencyMove>> {
    if intent.dependencies.is_empty() {
        return SpokeResult::Ok(Vec::new());
    }
    moved_dependencies_sync(store, &intent.dependencies)
}

/// Every declared dependency whose head version differs from the declared one, read with the
/// synchronous primitive of a worker that already owns the Git queue.
fn moved_dependencies_sync(
    store: &GitDocumentStore,
    dependencies: &[Dependency],
) -> SpokeResult<Vec<DependencyMove>> {
    let mut moved = Vec::new();
    for dependency in dependencies {
        let document = DocumentRef {
            collection: dependency.collection.clone(),
            entry_id: dependency.entry_id.clone(),
        };
        let observed = match store.head_sync(&document) {
            Ok(Some(head)) => head.version,
            Ok(None) => 0,
            Err(error) => {
                if let Some(reject) = error.host_blocking_refusal() {
                    return SpokeResult::Reject(reject);
                }
                return internal(format!(
                    "the head of dependency {}/{} could not be read: {error}",
                    dependency.collection, dependency.entry_id
                ));
            }
        };
        if observed != dependency.version {
            moved.push(DependencyMove {
                collection: dependency.collection.clone(),
                entry_id: dependency.entry_id.clone(),
                declared_version: dependency.version,
                observed_version: observed,
            });
        }
    }
    SpokeResult::Ok(moved)
}

/// Every declared dependency whose head version differs from the declared one, in declaration
/// order. An absent head counts as version 0, which no declaration may name.
async fn moved_dependencies(
    store: &GitDocumentStore,
    dependencies: &[Dependency],
) -> SpokeResult<Vec<DependencyMove>> {
    let mut moved = Vec::new();
    for dependency in dependencies {
        let document = DocumentRef {
            collection: dependency.collection.clone(),
            entry_id: dependency.entry_id.clone(),
        };
        let observed = match store.head(&document).await {
            Ok(Some(head)) => head.version,
            Ok(None) => 0,
            Err(error) => {
                if let Some(reject) = error.host_blocking_refusal() {
                    return SpokeResult::Reject(reject);
                }
                return internal(format!(
                    "the head of dependency {}/{} could not be read: {error}",
                    dependency.collection, dependency.entry_id
                ));
            }
        };
        if observed != dependency.version {
            moved.push(DependencyMove {
                collection: dependency.collection.clone(),
                entry_id: dependency.entry_id.clone(),
                declared_version: dependency.version,
                observed_version: observed,
            });
        }
    }
    SpokeResult::Ok(moved)
}

/// `INVALID_INPUT {reason: DEPENDENCY_MOVED}` carrying every mismatch.
fn moved_refusal(moved: &[DependencyMove]) -> SpokeResult<()> {
    let moved = match serde_json::to_value(moved) {
        Ok(moved) => moved,
        Err(error) => {
            return internal(format!(
                "the moved dependencies could not be encoded: {error}"
            ))
        }
    };
    let mut details = Map::new();
    details.insert(
        "reason".to_string(),
        Value::String(DEPENDENCY_MOVED.to_string()),
    );
    details.insert("moved".to_string(), moved);
    spoke_reject(
        SpokeRejectCode::InvalidInput,
        "the declared dependencies moved during staging".to_string(),
        Some(details),
    )
}

fn invalid<T>(message: String) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InvalidInput, message, None)
}

fn invalid_reason<T>(reason: &str, message: String) -> SpokeResult<T> {
    let mut details = Map::new();
    details.insert("reason".to_string(), Value::String(reason.to_string()));
    spoke_reject(SpokeRejectCode::InvalidInput, message, Some(details))
}

fn internal<T>(message: String) -> SpokeResult<T> {
    spoke_reject(SpokeRejectCode::InternalError, message, None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mindcore_spi::knowledge::{CommitRef, StageRequest, StagedCandidate, UnpublishedReason};
    use mindcore_sqlite::entry::{
        read_findings, read_intent, settle_intent, AdmittedTarget, ClaimTarget, FindingRow,
        NewIntent, ReceiptState, Settlement, TargetOperation,
    };
    use mindcore_sqlite::{TenantAuthorities, TenantDb};
    use serde_json::json;
    use std::sync::Arc;
    use tempfile::TempDir;

    const PRINCIPAL: &str = "peer.acme";
    const REQUEST: &str = "req-deps";
    const LEASE: &str = "2030-01-01T00:00:00.000000000Z";
    const COLLECTION: &str = "mind_wren";

    struct Fixture {
        _temp: TempDir,
        _authorities: Arc<TenantAuthorities>,
        _repos: crate::spoke::entry::TenantRepos,
        db: Arc<TenantDb>,
        store: Arc<GitDocumentStore>,
    }

    async fn fixture() -> Fixture {
        let temp = TempDir::new().expect("temporary root");
        let authorities = Arc::new(expect_ok(
            TenantAuthorities::open(temp.path().join("root")).await,
            "the authority root",
        ));
        let repos = crate::spoke::entry::TenantRepos::new(Arc::clone(&authorities));
        let db = expect_ok(authorities.for_tenant("acme").await, "acme");
        let store = expect_ok(repos.for_tenant("acme").await, "acme's store");
        Fixture {
            _temp: temp,
            _authorities: authorities,
            _repos: repos,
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

    fn expect_reject<T: std::fmt::Debug>(
        result: SpokeResult<T>,
        context: &str,
    ) -> spoke_operations::SpokeReject {
        match result {
            SpokeResult::Reject(reject) => reject,
            SpokeResult::Ok(value) => panic!("{context}: expected a refusal, got {value:?}"),
        }
    }

    fn reason(reject: &spoke_operations::SpokeReject) -> Option<&str> {
        reject.details.as_ref()?.get("reason")?.as_str()
    }

    fn document(entry_id: &str) -> DocumentRef {
        DocumentRef {
            collection: COLLECTION.to_string(),
            entry_id: entry_id.to_string(),
        }
    }

    fn target(entry_id: &'static str) -> AdmittedTarget<'static> {
        AdmittedTarget {
            collection: COLLECTION,
            entry_id,
            operation: TargetOperation::Create,
        }
    }

    fn dependencies(value: &[(&str, u64)]) -> Vec<Dependency> {
        value
            .iter()
            .map(|(entry_id, version)| Dependency {
                collection: COLLECTION.to_string(),
                entry_id: entry_id.to_string(),
                version: *version,
            })
            .collect()
    }

    /// Publish one document through the seam and answer its version and commit.
    async fn publish(store: &GitDocumentStore, entry_id: &str, body: &str) -> (u64, String) {
        let attempt = store.begin_attempt().await.expect("the publishing attempt");
        let document = document(entry_id);
        let base = store
            .head(&document)
            .await
            .expect("the dependency head")
            .map(|head| head.version);
        let candidate = store
            .stage(StageRequest {
                document: &document,
                path: &format!("spec/{entry_id}"),
                bytes: body.as_bytes(),
                expected_base: base,
                attempt: &attempt,
            })
            .await
            .expect("the dependency stage");
        let published = store
            .publish(&attempt, &candidate)
            .await
            .expect("the dependency publish");
        (published.version, candidate.commit.0.clone())
    }

    /// Admit the write under test with `dependencies` and answer the row it left.
    async fn admit(fixture: &Fixture, dependencies: &[Dependency]) -> WriteIntent {
        let digest = "0".repeat(64);
        let targets = [AdmittedTarget {
            collection: COLLECTION,
            entry_id: "spec.ours",
            operation: TargetOperation::Create,
        }];
        let intent = NewIntent {
            collection: COLLECTION,
            principal_id: PRINCIPAL,
            request_id: REQUEST,
            session_id: "session-7",
            request_digest: &digest,
            tool: "knowledge-port",
            compiler: "canonical-knowledge/2",
            targets: &targets,
            dependencies,
            lease_expires_at: LEASE,
        };
        let admission = expect_ok(
            crate::spoke::entry::intent::admit(&fixture.db.connection, &intent).await,
            "the admission",
        );
        assert_eq!(admission, crate::spoke::entry::intent::Admission::Fresh);
        reload(fixture).await
    }

    async fn reload(fixture: &Fixture) -> WriteIntent {
        expect_ok(
            read_intent(&fixture.db.connection, PRINCIPAL, REQUEST).await,
            "the intent",
        )
        .expect("the admitted intent")
    }

    /// Record the write's live attempt on the intent and stage the document under test.
    async fn fence_and_stage(
        fixture: &Fixture,
        observed: &WriteIntent,
    ) -> (AttemptCredential, StagedCandidate) {
        let attempt = fixture
            .store
            .begin_attempt()
            .await
            .expect("the write's attempt");
        let targets = [target("spec.ours")];
        let advanced = expect_ok(
            crate::spoke::entry::intent::retry(
                &fixture.db.connection,
                observed,
                &attempt.0,
                LEASE,
                &targets,
            )
            .await,
            "the attempt fence",
        );
        assert_eq!(advanced, Some(1));
        let document = document("spec.ours");
        let candidate = fixture
            .store
            .stage(StageRequest {
                document: &document,
                path: "spec/ours",
                bytes: b"# ours\n",
                expected_base: None,
                attempt: &attempt,
            })
            .await
            .expect("the write's stage");
        (attempt, candidate)
    }

    #[test]
    fn the_declaration_is_parsed_canonically() {
        let declaration = json!([
            {"collection": COLLECTION, "entry_id": "spec.c", "version": 2},
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1},
            {"collection": COLLECTION, "entry_id": "spec.b", "version": 1},
        ]);
        let parsed = expect_ok(
            declare(Some(&declaration), &[]),
            "the canonical declaration",
        );
        assert_eq!(
            parsed,
            dependencies(&[("spec.a", 1), ("spec.b", 1), ("spec.c", 2)])
        );

        assert!(
            expect_ok(declare(None, &[]), "an absent declaration").is_empty(),
            "an absent member declares nothing"
        );
    }

    #[test]
    fn the_declaration_refusals_are_named() {
        let targets = [IntentTarget {
            collection: COLLECTION.to_string(),
            entry_id: "spec.ours".to_string(),
        }];

        let duplicate = json!([
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1},
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1},
        ]);
        let reject = expect_reject(declare(Some(&duplicate), &targets), "the duplicate");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&reject), Some(DEPENDENCY_DUPLICATE));

        let two_versions = json!([
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1},
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 2},
        ]);
        let reject = expect_reject(declare(Some(&two_versions), &targets), "the two versions");
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(
            reason(&reject),
            Some(DEPENDENCY_DUPLICATE),
            "one document has one head, so two declared versions could never both match"
        );

        let self_named = json!([
            {"collection": COLLECTION, "entry_id": "spec.ours", "version": 1},
        ]);
        let reject = expect_reject(declare(Some(&self_named), &targets), "the self dependency");
        assert_eq!(reason(&reject), Some(DEPENDENCY_SELF));

        let malformed = [
            json!([{"collection": COLLECTION, "entry_id": "spec.a"}]),
            json!([{"collection": COLLECTION, "entry_id": "spec.a", "version": 0}]),
            json!([{"collection": "", "entry_id": "spec.a", "version": 1}]),
            json!([{"collection": COLLECTION, "entry_id": "", "version": 1}]),
        ];
        for value in malformed {
            let reject = expect_reject(declare(Some(&value), &targets), "the malformed member");
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(reason(&reject), None, "a malformed member names no rule");
        }
        // A member is an object, never a positional sequence or a scalar: the derived
        // deserializer would otherwise accept `["mind_wren", "spec.a", 1]` as the struct.
        let non_objects = [
            json!([["mind_wren", "spec.a", 1]]),
            json!(["spec.a"]),
            json!([3]),
            json!([null]),
        ];
        for value in non_objects {
            let reject = expect_reject(declare(Some(&value), &targets), "the non-object member");
            assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
            assert_eq!(reason(&reject), None, "a malformed member names no rule");
        }
        let too_many: Vec<Value> = (0..=MAX_DEPENDENCIES)
            .map(|index| json!({"collection": COLLECTION, "entry_id": format!("spec.{index}"), "version": 1}))
            .collect();
        let reject = expect_reject(
            declare(Some(&Value::Array(too_many)), &targets),
            "the oversized declaration",
        );
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
    }

    #[tokio::test]
    async fn the_parsed_declaration_is_the_canonical_stored_value() {
        let fixture = fixture().await;
        let declaration = json!([
            {"collection": COLLECTION, "entry_id": "spec.b", "version": 2},
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1},
        ]);
        let parsed = expect_ok(declare(Some(&declaration), &[]), "the declaration");
        admit(&fixture, &parsed).await;

        let stored: String =
            sqlx::query_scalar("SELECT dependencies FROM write_intents WHERE request_id = ?")
                .bind(REQUEST)
                .fetch_one(
                    &mut *fixture
                        .db
                        .connection
                        .acquire()
                        .await
                        .expect("the tenant's connection"),
                )
                .await
                .expect("the stored dependencies");
        assert_eq!(
            stored,
            r#"[{"collection":"mind_wren","entry_id":"spec.a","version":1},{"collection":"mind_wren","entry_id":"spec.b","version":2}]"#
        );
    }

    /// Q01-AC21: the dependency check is one job on the host's worker, so a worker that refuses
    /// the job keeps the host's own refusal; the check's own cause never overwrites it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_failed_discard_keeps_the_hosts_refusal() {
        let fixture = fixture().await;
        publish(&fixture.store, "spec.a", "# a v1\n").await;
        let declared = dependencies(&[("spec.a", 1)]);
        let admitted = admit(&fixture, &declared).await;
        fence_and_stage(&fixture, &admitted).await;
        // The dependency moves after the stage: the check must discard the staged set.
        publish(&fixture.store, "spec.a", "# a v2\n").await;

        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        let intent = reload(&fixture).await;
        let reject = match crate::spoke::entry::git_job(&store, move |store| {
            check_dependencies_sync(store, &intent)
        })
        .await
        {
            Ok(_) => panic!("the host refused the job, so it cannot answer"),
            Err(reject) => reject,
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

    /// Q01-AC18: a dependency head whose blocking job did not finish answers the host's own
    /// refusal instead of a flattened storage sentence.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_join_failure_keeps_the_hosts_refusal() {
        let fixture = fixture().await;
        let observed = admit(&fixture, &dependencies(&[("spec.a", 1)])).await;
        let store = fixture
            .store
            .as_ref()
            .clone()
            .with_host_services(crate::spoke::entry::host_fixture::failing());
        let reject = expect_reject(
            observe_dependency_moves(&store, &observed).await,
            "the failed dependency read",
        );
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

    /// Q01-AC15: the declared-dependency heads are Git reads, so they run on the host's worker and
    /// never on the task that awaits the write.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_dependency_heads_are_read_on_the_host_worker() {
        let (services, ran_on) = crate::spoke::entry::host_fixture::threaded();
        let fixture = fixture().await;
        let observed = admit(&fixture, &dependencies(&[("spec.a", 1)])).await;
        let store = fixture.store.as_ref().clone().with_host_services(services);
        let awaiting = std::thread::current().id();
        let moved = expect_ok(
            observe_dependency_moves(&store, &observed).await,
            "the moved dependencies",
        );
        assert_eq!(
            moved.len(),
            1,
            "the absent head moved under the declaration"
        );
        let ran = ran_on.lock().expect("worker record");
        assert!(
            !ran.is_empty(),
            "the dependency read ran on the host's worker"
        );
        assert!(
            ran.iter().all(|id| *id != awaiting),
            "every dependency head was read off the awaiting task: {ran:?}"
        );
    }

    #[tokio::test]
    async fn a_dependency_that_moves_during_staging_refuses_every_mismatch_and_discards() {
        let fixture = fixture().await;
        publish(&fixture.store, "spec.a", "# a v1\n").await;

        let declared = dependencies(&[("spec.b", 3), ("spec.a", 1)]);
        let admitted = admit(&fixture, &declared).await;
        let (attempt, candidate) = fence_and_stage(&fixture, &admitted).await;

        // The dependency moves after the stage and before the check.
        publish(&fixture.store, "spec.a", "# a v2\n").await;

        let reject = expect_reject(
            check_dependencies_sync(&fixture.store, &reload(&fixture).await),
            "the moved dependency",
        );
        assert_eq!(reject.code, SpokeRejectCode::InvalidInput);
        assert_eq!(reason(&reject), Some(DEPENDENCY_MOVED));
        assert_eq!(
            reject
                .details
                .as_ref()
                .and_then(|details| details.get("moved")),
            Some(&json!([
                {
                    "collection": COLLECTION,
                    "entry_id": "spec.a",
                    "declared_version": 1,
                    "observed_version": 2
                },
                {
                    "collection": COLLECTION,
                    "entry_id": "spec.b",
                    "declared_version": 3,
                    "observed_version": 0
                }
            ])),
            "every mismatch, in the intent's canonical order"
        );

        // `discard` ran before the refusal: the marker is revoked and no candidate can publish.
        assert_eq!(
            fixture
                .store
                .attempt_state(&attempt.0)
                .expect("the discarded attempt"),
            Some(crate::knowledge::store::AttemptState::Revoked)
        );
        assert!(
            fixture.store.publish(&attempt, &candidate).await.is_err(),
            "a discarded attempt publishes nothing"
        );
        assert_eq!(
            fixture
                .store
                .head(&document("spec.ours"))
                .await
                .expect("the write's head"),
            None
        );
    }

    /// Write one settlement through the only production findings path: the guarded I2 that moves
    /// the intent to `settled` writes the finding with it. The fixture's row is not yet terminal,
    /// so the transaction wins.
    async fn settle_finding(
        fixture: &Fixture,
        request_id: &str,
        principal_id: &str,
        outcomes: &[PublishOutcome],
        moves: &[DependencyMove],
    ) -> SpokeResult<()> {
        let rows = match read_intent(&fixture.db.connection, principal_id, request_id).await {
            SpokeResult::Ok(Some(intent)) => intent.targets,
            SpokeResult::Ok(None) => Vec::new(),
            SpokeResult::Reject(reject) => return SpokeResult::Reject(reject),
        };
        let published = rows
            .iter()
            .filter(|target| {
                outcomes.iter().any(|outcome| {
                    matches!(
                        outcome,
                        PublishOutcome::Published { document, .. }
                            if document.collection == target.collection
                                && document.entry_id == target.entry_id
                    )
                })
            })
            .map(|target| ClaimTarget {
                collection: &target.collection,
                entry_id: &target.entry_id,
            })
            .collect::<Vec<_>>();
        let findings = outcomes
            .iter()
            .filter_map(|outcome| match outcome {
                PublishOutcome::Published {
                    document,
                    version,
                    commit,
                } => Some(FindingRow {
                    principal_id,
                    request_id,
                    document_collection: &document.collection,
                    document_entry_id: &document.entry_id,
                    document_version: *version,
                    document_commit: &commit.0,
                }),
                PublishOutcome::Unpublished { .. } => None,
            })
            .collect::<Vec<_>>();
        let settlement = Settlement {
            collection: COLLECTION,
            principal_id,
            request_id,
            receipt: ReceiptState::Committed,
            outcomes: "[]",
            published: &published,
            unpublished: &[],
            findings: &findings,
            moves,
        };
        match settle_intent(&fixture.db.connection, &settlement).await {
            SpokeResult::Ok(true) => SpokeResult::Ok(()),
            SpokeResult::Ok(false) => SpokeResult::Ok(()),
            SpokeResult::Reject(reject) => SpokeResult::Reject(reject),
        }
    }

    #[tokio::test]
    async fn a_dependency_that_moves_after_the_check_publishes_and_records_one_finding_once() {
        let fixture = fixture().await;
        publish(&fixture.store, "spec.a", "# a v1\n").await;

        let declaration = json!([
            {"collection": COLLECTION, "entry_id": "spec.a", "version": 1},
        ]);
        let parsed = expect_ok(declare(Some(&declaration), &[]), "the declaration");
        let admitted = admit(&fixture, &parsed).await;
        let (attempt, candidate) = fence_and_stage(&fixture, &admitted).await;

        let intent = reload(&fixture).await;
        expect_ok(
            check_dependencies_sync(&fixture.store, &intent),
            "the passing check",
        );

        // The move lands inside the detection window: after the check, before publication.
        publish(&fixture.store, "spec.a", "# a v2\n").await;
        let version = fixture
            .store
            .publish(&attempt, &candidate)
            .await
            .expect("the publication")
            .version;
        let published = PublishOutcome::Published {
            document: document("spec.ours"),
            version,
            commit: CommitRef(candidate.commit.0.clone()),
        };

        // Git first, then I2: the observation opens no transaction, and the prepared moves are the
        // only data the transaction sees.
        let moves = expect_ok(
            observe_dependency_moves(&fixture.store, &intent).await,
            "the post-publication observation",
        );
        expect_ok(
            settle_finding(
                &fixture,
                REQUEST,
                PRINCIPAL,
                std::slice::from_ref(&published),
                &moves,
            )
            .await,
            "the post-publication check",
        );
        let findings = expect_ok(
            read_findings(&fixture.db.connection, PRINCIPAL, REQUEST).await,
            "the findings",
        );
        assert_eq!(findings.len(), 1, "exactly one finding for one document");
        assert_eq!(findings[0].document_collection, COLLECTION);
        assert_eq!(findings[0].document_entry_id, "spec.ours");
        assert_eq!(findings[0].document_version, 1);
        assert_eq!(findings[0].document_commit, candidate.commit.0);
        assert_eq!(
            serde_json::from_str::<Value>(&findings[0].moves).expect("the stored moves"),
            json!([{
                "collection": COLLECTION,
                "entry_id": "spec.a",
                "declared_version": 1,
                "observed_version": 2
            }])
        );

        // A repeated post-check (a replay, or the sweeper re-running the record step) writes none.
        let moves = expect_ok(
            observe_dependency_moves(&fixture.store, &intent).await,
            "the repeated observation",
        );
        // A repeated post-check finds the row already settled: the guarded transition wins nothing,
        // so no second finding is written.
        expect_ok(
            settle_finding(&fixture, REQUEST, PRINCIPAL, &[published], &moves).await,
            "the repeated post-publication check",
        );
        assert_eq!(
            expect_ok(
                read_findings(&fixture.db.connection, PRINCIPAL, REQUEST).await,
                "the findings after a repeat",
            )
            .len(),
            1
        );
    }

    #[tokio::test]
    async fn an_unmoved_dependency_records_no_finding_and_an_unpublished_target_names_none() {
        let fixture = fixture().await;
        publish(&fixture.store, "spec.a", "# a v1\n").await;

        let admitted = admit(&fixture, &dependencies(&[("spec.a", 1)])).await;
        let (attempt, candidate) = fence_and_stage(&fixture, &admitted).await;
        let intent = reload(&fixture).await;
        expect_ok(
            check_dependencies_sync(&fixture.store, &intent),
            "the passing check",
        );
        let version = fixture
            .store
            .publish(&attempt, &candidate)
            .await
            .expect("the publication")
            .version;

        let moves = expect_ok(
            observe_dependency_moves(&fixture.store, &intent).await,
            "the post-publication observation",
        );
        expect_ok(
            settle_finding(
                &fixture,
                REQUEST,
                PRINCIPAL,
                &[PublishOutcome::Published {
                    document: document("spec.ours"),
                    version,
                    commit: CommitRef(candidate.commit.0.clone()),
                }],
                &moves,
            )
            .await,
            "the post-publication check",
        );
        assert!(
            expect_ok(
                read_findings(&fixture.db.connection, PRINCIPAL, REQUEST).await,
                "the findings",
            )
            .is_empty(),
            "an unmoved dependency leaves no finding"
        );

        // A target that did not publish names no document; a moved set cannot attach to it.
        publish(&fixture.store, "spec.a", "# a v2\n").await;
        let moves = expect_ok(
            observe_dependency_moves(&fixture.store, &intent).await,
            "the observation over a moved dependency",
        );
        expect_ok(
            settle_finding(
                &fixture,
                REQUEST,
                PRINCIPAL,
                &[PublishOutcome::Unpublished {
                    document: document("spec.ours"),
                    reason: UnpublishedReason::RefBusy,
                }],
                &moves,
            )
            .await,
            "the post-publication check over an unpublished target",
        );
        assert!(expect_ok(
            read_findings(&fixture.db.connection, PRINCIPAL, REQUEST).await,
            "the findings after an unpublished target",
        )
        .is_empty());
    }

    // The failed set: the second finding names a commit that violates the finding's CHECK, so the
    // settlement transaction fails after the first row has been written into it. The assertion below
    // names that second row, which is what shows the first one was written before the failure; the
    // rollback then leaves neither.
    #[tokio::test]
    async fn a_failed_post_check_leaves_no_finding_row() {
        let fixture = fixture().await;
        publish(&fixture.store, "spec.a", "# a v1\n").await;

        let admitted = admit(&fixture, &dependencies(&[("spec.a", 1)])).await;
        let (attempt, candidate) = fence_and_stage(&fixture, &admitted).await;
        let intent = reload(&fixture).await;
        expect_ok(
            check_dependencies_sync(&fixture.store, &intent),
            "the passing check",
        );
        let version = fixture
            .store
            .publish(&attempt, &candidate)
            .await
            .expect("the publication")
            .version;
        publish(&fixture.store, "spec.a", "# a v2\n").await;

        let moves = expect_ok(
            observe_dependency_moves(&fixture.store, &intent).await,
            "the post-publication observation",
        );
        let good = PublishOutcome::Published {
            document: document("spec.ours"),
            version,
            commit: CommitRef(candidate.commit.0.clone()),
        };

        let bad = PublishOutcome::Published {
            document: document("spec.twin"),
            version,
            commit: CommitRef("not-a-commit".to_string()),
        };
        let reject = expect_reject(
            settle_finding(&fixture, REQUEST, PRINCIPAL, &[good, bad], &moves).await,
            "the failed post-publication check",
        );
        assert_eq!(reject.code, SpokeRejectCode::InternalError);
        assert!(
            format!("{reject:?}").contains("document_commit"),
            "the failure is the second row's commit CHECK: the first row was written before it"
        );

        // The caller's rollback is what makes the set atomic: the count is still the one row the
        // earlier settle wrote, so nothing of the failing call survived it.
        assert!(
            expect_ok(
                read_findings(&fixture.db.connection, PRINCIPAL, REQUEST).await,
                "the findings after the rollback",
            )
            .is_empty(),
            "a failed set leaves no finding row"
        );
    }
}
