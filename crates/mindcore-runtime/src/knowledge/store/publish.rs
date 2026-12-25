//! Single-document publication: one compare-and-swap against the staged parent,
//! then the credential is consumed.
//!
//! The refusal order is the seam's and is fixed: `AttemptRevoked`, then
//! `NotFound("attempt")`, then `StagingExpired`, then `InvalidDocument`, then
//! `StaleBase`.
//!
//! This module writes one head and deletes one credential. Related-set publication is
//! [`super::batch`]: it decides once and leaves every credential in place, so
//! settlement stays a separate step.
//!
//! The address a candidate is bound to is the one its commit recorded at `stage`;
//! the tree path is a property of that same commit and is not re-read here.

use mindcore_spi::knowledge::{
    AttemptCredential, DocumentVersion, KnowledgeError, StagedCandidate as Candidate,
};

use super::objects;
use super::stage::{self, resolve};
use super::{refs, Cas, Precondition, Repo};

/// `publish` for one document.
pub fn publish(
    repo: &Repo,
    attempt: &AttemptCredential,
    candidate: &Candidate,
) -> Result<DocumentVersion, KnowledgeError> {
    stage::require_live(repo, attempt)?;
    let _fence = stage::Fence::acquire(repo, &attempt.0)?;
    // Re-check under the fence: a `discard` that finished before this call must
    // not be overtaken by a publication that passed its liveness check earlier.
    stage::require_live(repo, attempt)?;
    let staged = resolve(repo, attempt, candidate)?;

    let name = refs::document_head(&candidate.document)?;
    let current = repo.read_ref(&name)?;
    let current_version = match &current {
        Some(commit) => objects::read_trailers(&repo.local(), *commit)?.version,
        None => 0,
    };
    let expected = staged.trailers.version - 1;
    if current_version != expected {
        return Err(KnowledgeError::StaleBase {
            document: stage::label(&candidate.document),
            expected,
            current: current_version,
        });
    }

    // Park after the pre-check, right before the swap: that is the only window a
    // non-cooperating writer has, and the only way a test can force a lost
    // create-CAS for a cooperating pair.
    #[cfg(test)]
    stage::gate::wait(&stage::head_cas_gate_key(
        repo,
        &candidate.document,
        &attempt.0,
    ));

    // Resolve pending-decision ownership before the head moves: once the swap succeeds the
    // version is committed either way, and a fault on the cleanup path afterwards must not turn
    // it into an error — the retry of that error would report `StaleBase` for a version this
    // very call saved. An unparseable credential carries no ref to consume, which is the same
    // answer as a claimed one: nothing for this call to remove.
    let unclaimed = match refs::parse_staging_credential(&candidate.staging.0) {
        // A pending decision on this attempt may still name this candidate — a non-strict
        // batch that returned `RefBusy` leaves its target decided with its credential in place.
        // The credential is the decision's until it settles, so it is not this call's to remove.
        Some((_, commit))
            if super::batch::claimed_by_pending(repo, &attempt.0, commit)?.is_none() =>
        {
            Some(commit)
        }
        _ => None,
    };

    // The head compare-and-swap is the publication. A create is `MustNotExist`; an
    // advance compares against the exact parent the staged commit recorded, not
    // against whatever head this call happened to read, so two same-version heads
    // can never be substituted for one another.
    match staged.parent {
        None => match repo.cas_create(&name, staged.commit)? {
            Cas::Applied => {}
            Cas::Refused(Precondition::Exists) => return Err(stale(repo, candidate, expected)?),
            Cas::Refused(other) => return Err(stage::busy(other)),
        },
        Some(parent) => match repo.cas_advance(&name, parent, staged.commit)? {
            Cas::Applied => {}
            Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {
                return Err(stale(repo, candidate, expected)?)
            }
            Cas::Refused(other) => return Err(stage::busy(other)),
        },
    }

    // Best-effort consumption: the head has moved, so the version is committed either way and
    // the caller is owed the answer — failing here would report an error for a publication that
    // already succeeded and strand its retry on `StaleBase`. A leftover credential stays
    // resolvable and is reclaimed when the attempt is revoked or a decision sweeps it; recovery
    // does not replay a live attempt's refs (`recover` phase 4), so nothing here may rely on it.
    if let Some(commit) = unclaimed {
        if let Ok(staging_ref) = refs::staging(&attempt.0, commit) {
            let _ = repo.cas_delete(&staging_ref, commit);
        }
    }
    Ok(DocumentVersion {
        document: candidate.document.clone(),
        version: staged.trailers.version,
    })
}

/// The `StaleBase` a lost head compare-and-swap reports, naming the version the
/// head now carries. The re-read is a witness, not a fact the caller may act on:
/// the head can move again between it and the answer.
///
/// Zero is the witness for an absent head only. A read that fails is a storage
/// fault and stays `ProviderFailed` — reporting it as version zero would tell the
/// caller the id is free.
fn stale(
    repo: &Repo,
    candidate: &Candidate,
    expected: u64,
) -> Result<KnowledgeError, KnowledgeError> {
    let name = refs::document_head(&candidate.document)?;
    let current = match repo.read_ref(&name)? {
        Some(commit) => objects::read_trailers(&repo.local(), commit)?.version,
        None => 0,
    };
    Ok(KnowledgeError::StaleBase {
        document: stage::label(&candidate.document),
        expected,
        current,
    })
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};

    use super::super::GitDocumentStore;
    use super::stale;

    fn entry(id: &str) -> DocumentRef {
        DocumentRef {
            collection: "mind:contract".to_owned(),
            entry_id: id.to_owned(),
        }
    }

    async fn store() -> (tempfile::TempDir, GitDocumentStore) {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        (dir, store)
    }

    async fn stage_one(
        store: &GitDocumentStore,
        attempt: &mindcore_spi::knowledge::AttemptCredential,
        document: &DocumentRef,
        base: Option<u64>,
        bytes: &[u8],
    ) -> mindcore_spi::knowledge::StagedCandidate {
        store
            .stage(StageRequest {
                document,
                path: "docs/a.md",
                bytes,
                expected_base: base,
                attempt,
            })
            .await
            .expect("stage")
    }

    #[tokio::test]
    async fn publish_answers_stale_base_when_another_writer_moved_the_head() {
        let (_dir, store) = store().await;
        let document = entry("raced");
        let first = store.begin_attempt().await.expect("attempt");
        let second = store.begin_attempt().await.expect("attempt");

        // Both candidates stage against the same absent head before either
        // publishes, which is the only window in which a publish-time fence can be
        // lost: `stage` itself always reads the live head.
        let one = stage_one(&store, &first, &document, None, b"# One\n").await;
        let two = stage_one(&store, &second, &document, None, b"# Two\n").await;
        store.publish(&first, &one).await.expect("publish one");

        assert_eq!(
            store.publish(&second, &two).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/raced".to_owned(),
                expected: 0,
                current: 1,
            })
        );
        // The losing candidate's credential is untouched, so the caller can see
        // what happened rather than being told it expired.
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
    }

    #[tokio::test]
    async fn a_publish_moves_one_version_and_keeps_the_prior_chain() {
        let (_dir, store) = store().await;
        let document = entry("chain");
        let attempt = store.begin_attempt().await.expect("attempt");
        let v1 = stage_one(&store, &attempt, &document, None, b"# V1\n").await;
        assert_eq!(
            store.publish(&attempt, &v1).await.expect("v1"),
            mindcore_spi::knowledge::DocumentVersion {
                document: document.clone(),
                version: 1
            }
        );
        let v2 = stage_one(&store, &attempt, &document, Some(1), b"# V2\n").await;
        assert_eq!(
            store.publish(&attempt, &v2).await.expect("v2"),
            mindcore_spi::knowledge::DocumentVersion {
                document: document.clone(),
                version: 2
            }
        );
        let changes = store.changes(&document).await.expect("changes");
        assert_eq!(
            changes
                .iter()
                .map(|entry| entry.version)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert_eq!(
            store
                .blob(&mindcore_spi::knowledge::DocumentVersion {
                    document,
                    version: 1
                })
                .await
                .expect("blob"),
            b"# V1\n".to_vec()
        );
    }

    #[tokio::test]
    async fn a_credential_publishes_at_most_once() {
        let (_dir, store) = store().await;
        let document = entry("once");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Once\n").await;
        store.publish(&attempt, &candidate).await.expect("publish");
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StagingExpired)
        );
    }

    #[tokio::test]
    async fn a_lost_create_race_reports_the_winning_version_and_keeps_the_credential() {
        let (_dir, store) = store().await;
        let document = entry("race-witness");
        let first = store.begin_attempt().await.expect("attempt");
        let second = store.begin_attempt().await.expect("attempt");
        // Both stage against the absent head, so only the publish-time CAS decides.
        let one = stage_one(&store, &first, &document, None, b"# One\n").await;
        let two = stage_one(&store, &second, &document, None, b"# Two\n").await;
        store.publish(&first, &one).await.expect("first wins");

        assert_eq!(
            store.publish(&second, &two).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/race-witness".to_owned(),
                expected: 0,
                // The winner's version, not the hardcoded zero.
                current: 1,
            })
        );
        // The loser keeps its credential, so the caller can tell a race from an
        // expired staging ref.
        assert_eq!(
            store.publish(&second, &two).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/race-witness".to_owned(),
                expected: 0,
                current: 1,
            }),
            "the refused credential must still resolve"
        );
    }

    #[tokio::test]
    async fn the_head_swap_names_the_parent_recorded_at_stage() {
        // Reaching the CAS branch needs the pre-check to pass, so the rival head
        // carries the same *version* and a different *commit*: only an exact-parent
        // compare can refuse it.
        let (_dir, store) = store().await;
        let document = entry("exact-parent");
        let attempt = store.begin_attempt().await.expect("attempt");
        let root = stage_one(&store, &attempt, &document, None, b"# A\n").await;
        store.publish(&attempt, &root).await.expect("v1");
        let root_id: gix::hash::ObjectId = root.commit.0.parse().expect("object id");

        // Stage version 2 against the recorded parent, then rewrite the head's
        // version-1 commit to a different object. The pre-check still sees 1.
        let v2 = stage_one(&store, &attempt, &document, Some(1), b"# B\n").await;
        let rival = crate::knowledge::store::objects::write_document(
            &store.repo().local(),
            &document,
            "docs/a.md",
            b"# rewritten\n",
            None,
            1,
        )
        .expect("rival v1");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        assert_eq!(
            store.repo().cas_advance(&name, root_id, rival),
            Ok(crate::knowledge::store::Cas::Applied)
        );

        // Same version, different commit: a version-only precondition would
        // publish, the recorded parent cannot be substituted.
        assert_eq!(
            store.publish(&attempt, &v2).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/exact-parent".to_owned(),
                expected: 1,
                current: 1,
            })
        );
        assert_eq!(
            store.repo().read_ref(&name).expect("read"),
            Some(rival),
            "the rival head is untouched"
        );
    }

    #[tokio::test]
    async fn a_lost_head_swap_reports_the_head_it_observed() {
        // The witness the create and update branches share. A sequential test
        // cannot force a lost CAS past the pre-check, so the function is presented
        // a real head directly — that is what pins the answer to the observed
        // version rather than a hardcoded zero.
        let (_dir, store) = store().await;
        let document = entry("witness");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# W\n").await;
        let commit = crate::knowledge::store::objects::write_document(
            &store.repo().local(),
            &document,
            "docs/a.md",
            b"# head\n",
            None,
            1,
        )
        .expect("commit");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        store.repo().cas_create(&name, commit).expect("create");

        assert_eq!(
            stale(store.repo(), &candidate, 0).expect("witness"),
            mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/witness".to_owned(),
                expected: 0,
                current: 1,
            }
        );
    }

    // A real thread: the test blocks on the gate while the parked publish runs.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_publish_that_lost_the_race_to_discard_moves_no_head() {
        // Two independently opened stores over one bare repository, the way two
        // processes would meet. The revocation is staged as the spec's interrupted
        // `discard`: the marker is already revoked while the credential still
        // resolves, which recovery completes by sweeping it.
        //
        // That shape is what makes head movement, rather than an expired credential,
        // the observable defect. A publish that skipped its in-fence re-read would
        // find a resolvable credential and a matching parent, and move the head on a
        // released attempt.
        let dir = tempfile::tempdir().expect("temp dir");
        let first =
            std::sync::Arc::new(GitDocumentStore::init(dir.path()).expect("bare repository"));
        let second = GitDocumentStore::open_raw(dir.path()).expect("second handle");

        let attempt = first.begin_attempt().await.expect("attempt");
        let document = entry("publish-race");
        let candidate = stage_one(&first, &attempt, &document, None, b"# Raced\n").await;
        let commit: gix::hash::ObjectId = candidate.commit.0.parse().expect("object id");

        let handle = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::fence_gate_key(
                first.repo(),
                &format!("attempt-{}", attempt.0),
            ),
        );
        let racing = {
            let first = std::sync::Arc::clone(&first);
            let attempt = attempt.clone();
            let candidate = candidate.clone();
            tokio::spawn(async move { first.publish(&attempt, &candidate).await })
        };
        handle.arrived().expect("the publish reached the gate");

        // The other handle releases the attempt while the publish is parked. The
        // marker is written first and the sweep second, so this is the spec's
        // interrupted-discard window: revoked, credential still resolvable.
        let (live, revoked) = {
            let sentinels = second.repo().sentinels();
            (sentinels.live, sentinels.revoked)
        };
        let name = crate::knowledge::store::refs::attempt(&attempt.0).expect("ref");
        assert_eq!(
            second.repo().cas_advance(&name, live, revoked),
            Ok(crate::knowledge::store::Cas::Applied)
        );
        // `discard` on an already-revoked marker is the idempotent answer, so the
        // attempt is terminal on the second handle before the publish resumes.
        second.discard(&attempt).await.expect("discard completes");
        // The credential survives the interrupted sweep, so a publish that skipped
        // its in-fence re-read would resolve it and move the head.
        assert!(
            second
                .repo()
                .list_refs(
                    &crate::knowledge::store::stage::staging_prefix(&attempt.0).expect("prefix")
                )
                .expect("listing")
                .iter()
                .any(|(_, target)| *target == commit),
            "the interrupted discard must leave the credential resolvable"
        );
        handle.release();

        let outcome = racing.await.expect("task");
        // The head is asserted first because it is the defect that matters: a
        // publish that skipped the in-fence re-read resolves the surviving
        // credential, finds its parent current, and publishes — so the refusal below
        // is only the second half of the evidence.
        assert_eq!(
            second.head(&document).await.expect("head"),
            None,
            "a publish ordered after a completed discard must not move the head; \
             outcome was {outcome:?}"
        );
        assert_eq!(
            outcome,
            Err(mindcore_spi::knowledge::KnowledgeError::AttemptRevoked),
            "revoked must win over expired, and the parking credential must survive"
        );
        // The credential is still there: an already-revoked `discard` is the
        // idempotent answer and leaves the sweep to recovery, so a publish that had
        // run would also have consumed it. Its survival is a second witness that no
        // publication happened.
        assert!(second
            .repo()
            .list_refs(&crate::knowledge::store::stage::staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .iter()
            .any(|(_, target)| *target == commit));
    }

    #[tokio::test]
    async fn a_stored_version_zero_is_corrupt_not_an_absent_head() {
        // Versions start at one and zero spells "no head". A commit that stores
        // zero must not read as a free id: the witness would otherwise answer
        // `StaleBase { current: 0 }` for an occupied document.
        let (_dir, store) = store().await;
        let document = entry("zero-version");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# W\n").await;
        let (address, _) =
            crate::knowledge::store::objects::address_of(&document).expect("address");
        let zero = crate::knowledge::store::objects::write_record_document(
            &store.repo().local(),
            &format!(
                "mindcore document v0\n\nDocument-Version: 0\nDocument-State: live\n\
                 Document-Address: {address}/{}\n",
                crate::knowledge::store::refs::enc("entry id", document.entry_id.as_bytes())
                    .expect("name")
            ),
        )
        .expect("commit");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        store.repo().cas_create(&name, zero).expect("create");

        assert!(matches!(
            stale(store.repo(), &candidate, 0),
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
        assert!(matches!(
            store.head(&document).await,
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
    }

    #[tokio::test]
    async fn gate_keys_are_unique_per_test() {
        // Arming a key that is already armed is a test bug the gate refuses rather
        // than silently displacing the other test's registration.
        let key = format!("gate-uniqueness-{}", std::process::id());
        let first = crate::knowledge::store::stage::gate::arm(&key);
        let second = std::panic::catch_unwind(|| crate::knowledge::store::stage::gate::arm(&key));
        assert!(second.is_err(), "double arming must be refused");
        first.release();

        // An armed key that no operation reaches fails the test quickly instead of
        // hanging the suite: the arrival wait is bounded.
        let unreached = crate::knowledge::store::stage::gate::arm_within(
            &format!("{key}-unreached"),
            std::time::Duration::from_millis(20),
        );
        let outcome = unreached.arrived();
        assert!(
            outcome.is_err_and(|message| message.contains("no operation reached")),
            "a missed key must fail fast and name itself"
        );

        // An armed key that is dropped unarms, so nothing is left parked on it.
        let abandoned = crate::knowledge::store::stage::gate::arm(&key);
        drop(abandoned);
        let again = crate::knowledge::store::stage::gate::arm(&key);
        again.release();
    }

    // A real thread: the test blocks on the gate while the parked publish runs.
    //
    // Distinct from the interrupted-discard race: there the credential outlives a
    // revoked attempt, here both attempts stay live and only the head
    // compare-and-swap decides.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_lost_create_cas_reports_the_winner_and_keeps_the_credential() {
        // Both candidates are staged against the absent head, so the version
        // pre-check passes for each; only the create compare-and-swap decides. The
        // loser is parked between that pre-check and its swap until the winner has
        // published, so the loss is a fact rather than a race between two sequential
        // calls.
        let (_dir, store) = store().await;
        let store = std::sync::Arc::new(store);
        let document = entry("forced-create");
        let winner = store.begin_attempt().await.expect("attempt");
        let loser = store.begin_attempt().await.expect("attempt");
        let first = stage_one(&store, &winner, &document, None, b"# First\n").await;
        let second = stage_one(&store, &loser, &document, None, b"# Second\n").await;
        // A second handle over the same repository is the competing writer this handle's tenant
        // exclusion cannot see. It is opened before the race: recovery takes the attempt fences
        // the parked publish will hold.
        let winner_store =
            GitDocumentStore::open(store.repository_path()).expect("a second handle");

        let handle = crate::knowledge::store::stage::gate::arm(
            &crate::knowledge::store::stage::head_cas_gate_key(store.repo(), &document, &loser.0),
        );
        let racing = {
            let store = std::sync::Arc::clone(&store);
            let loser = loser.clone();
            let second = second.clone();
            tokio::spawn(async move { store.publish(&loser, &second).await })
        };
        handle.arrived().expect("the publish reached the gate");
        // The loser is parked between its pre-check and its swap, so the head still moves there
        // and only the create compare-and-swap decides.
        winner_store
            .publish(&winner, &first)
            .await
            .expect("winner publishes");
        handle.release();

        assert_eq!(
            racing.await.expect("task"),
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/forced-create".to_owned(),
                expected: 0,
                current: 1,
            }),
            "the loser must name the winning version, not zero"
        );
        // The losing credential still resolves, so the caller can tell a lost race
        // from an expired staging ref.
        assert_eq!(
            store.publish(&loser, &second).await,
            Err(mindcore_spi::knowledge::KnowledgeError::StaleBase {
                document: "mind:contract/forced-create".to_owned(),
                expected: 0,
                current: 1,
            })
        );
        assert_eq!(
            store
                .head(&document)
                .await
                .expect("head")
                .map(|head| head.version),
            Some(1)
        );
    }

    #[tokio::test]
    async fn a_failed_witness_read_is_a_provider_failure_not_an_absent_head() {
        // `stale` reports zero only for an absent head. A ref whose contents cannot
        // be read is a storage fault: answering `StaleBase { current: 0 }` would tell
        // the caller the id is free.
        let (dir, store) = store().await;
        let document = entry("witness-fault");
        let attempt = store.begin_attempt().await.expect("attempt");
        let candidate = stage_one(&store, &attempt, &document, None, b"# W\n").await;
        let commit = crate::knowledge::store::objects::write_document(
            &store.repo().local(),
            &document,
            "docs/a.md",
            b"# head\n",
            None,
            1,
        )
        .expect("commit");
        let name = crate::knowledge::store::refs::document_head(&document).expect("ref");
        store.repo().cas_create(&name, commit).expect("create");
        // Corrupt the head commit's loose object so the trailer read fails while the
        // ref still exists.
        let hex = commit.to_string();
        let loose = dir.path().join("objects").join(&hex[..2]).join(&hex[2..]);
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644))
                .expect("writable");
            std::fs::write(&loose, b"not a zlib stream").expect("corrupt");
        }
        assert!(matches!(
            stale(store.repo(), &candidate, 0),
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
        // The same fault through the public read, so the mapping is not only the
        // witness helper's.
        assert!(matches!(
            store.head(&document).await,
            Err(mindcore_spi::knowledge::KnowledgeError::ProviderFailed(_))
        ));
    }
}
