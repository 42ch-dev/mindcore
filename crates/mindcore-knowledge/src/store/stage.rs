//! Attempt lifecycle and staged candidates.
//!
//! An attempt is one ref under `attempts/` holding one of two sentinel commits —
//! live or revoked — so liveness is one ref read and one id comparison. The id is
//! a nanosecond stamp plus a counter, and the create is retried when the name is
//! taken; no Mind-wide sequence, lock or counter exists.
//!
//! A staged candidate is a commit already written plus one ref under
//! `staging/<attempt>/<commit>`. The commit is written first and the ref second, so
//! a crash between them leaves an unreachable object and no ref, which is
//! invisible.
//!
//! `discard` writes the revocation marker before removing the staging set, so a
//! crash in between leaves staging refs that recovery deletes.

use std::sync::atomic::{AtomicU64, Ordering};

use mindcore_spi::knowledge::{
    AttemptCredential, CommitRef, DocumentRef, KnowledgeError, StageRequest, StagedCandidate,
    StagingCredential,
};

use super::objects::{self, Trailers};
use super::{refs, Cas, Precondition, Repo};

/// How many attempt names a colliding mint tries before giving up.
const MINT_ATTEMPTS: u32 = 8;

/// Attempt-id counter. It only decorrelates two mints inside one nanosecond; the
/// ref create is what decides a name, so no two processes share this value.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// What an attempt's marker currently says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttemptState {
    Live,
    Revoked,
}

/// `begin_attempt`: create `attempts/<a>` at the live sentinel, `MustNotExist`.
pub async fn begin_attempt(repo: &Repo) -> Result<AttemptCredential, KnowledgeError> {
    let live = repo.sentinels().live;
    let (seconds, nanos) = stamp()?;
    let start = COUNTER.fetch_add(1, Ordering::Relaxed);
    for offset in 0..MINT_ATTEMPTS {
        let attempt = format!("{seconds}{nanos:09}-{}", start + u64::from(offset));
        let name = refs::attempt(&attempt)?;
        match repo.cas_create(&name, live)? {
            Cas::Applied => return Ok(AttemptCredential(attempt)),
            Cas::Refused(Precondition::Exists) => continue,
            Cas::Refused(other) => return Err(busy(other)),
        }
    }
    Err(KnowledgeError::ProviderFailed(format!(
        "no free attempt name after {MINT_ATTEMPTS} tries"
    )))
}

/// Read `attempts/<attempt>`. `Ok(None)` is an attempt this store never issued.
pub fn state(
    repo: &Repo,
    attempt: &AttemptCredential,
) -> Result<Option<AttemptState>, KnowledgeError> {
    let name = refs::attempt(&attempt.0)?;
    let Some(target) = repo.read_ref(&name)? else {
        return Ok(None);
    };
    match repo.sentinels().classify(&target) {
        Some(true) => Ok(Some(AttemptState::Live)),
        Some(false) => Ok(Some(AttemptState::Revoked)),
        None => Err(KnowledgeError::ProviderFailed(format!(
            "attempt {} holds an unknown marker",
            attempt.0
        ))),
    }
}

/// The seam's checks 1 and 2, in that order: revoked before absent.
pub fn require_live(repo: &Repo, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
    match state(repo, attempt)? {
        Some(AttemptState::Live) => Ok(()),
        Some(AttemptState::Revoked) => Err(KnowledgeError::AttemptRevoked),
        None => Err(KnowledgeError::NotFound("attempt".to_owned())),
    }
}

/// `stage`: fence the request against the head, write the commit, then create the
/// staging ref.
pub async fn stage(
    repo: &Repo,
    request: StageRequest<'_>,
) -> Result<StagedCandidate, KnowledgeError> {
    require_live(repo, request.attempt)?;

    let head = super::history::head(repo, request.document).await?;
    let parent = match (request.expected_base, &head) {
        // `Some(n)` names an existing version, so an absent head can never match
        // it — `Some(0)` included. Zero appears only in the payload.
        (Some(expected), head) => {
            if head.as_ref().map(|head| head.version) != Some(expected) {
                return Err(KnowledgeError::StaleBase {
                    document: label(request.document),
                    expected,
                    current: head.as_ref().map_or(0, |head| head.version),
                });
            }
            let name = refs::document_head(request.document)?;
            repo.read_ref(&name)?
        }
        (None, None) => {
            if request.bytes.is_empty() {
                return Err(KnowledgeError::InvalidDocument(
                    "create with empty bytes".to_owned(),
                ));
            }
            None
        }
        // A tombstone is a head, so a dead id is still occupied.
        (None, Some(_)) => {
            return Err(KnowledgeError::AlreadyExists(
                request.document.entry_id.clone(),
            ))
        }
    };

    let version = head.as_ref().map_or(1, |head| head.version + 1);
    let commit =
        objects::write_document(&repo.local(), request.path, request.bytes, parent, version)?;

    match repo.cas_create(&refs::staging(&request.attempt.0, commit)?, commit)? {
        Cas::Applied => {}
        Cas::Refused(other) => return Err(busy(other)),
    }
    Ok(StagedCandidate {
        document: request.document.clone(),
        commit: CommitRef(commit.to_string()),
        version,
        staging: StagingCredential(format!("{}/{}", request.attempt.0, commit)),
    })
}

/// What a resolved staging credential proves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Staged {
    pub commit: gix::hash::ObjectId,
    pub trailers: Trailers,
}

/// Resolve a credential to its staged commit.
///
/// The credential is an opaque string in the seam, so its syntax is parsed here:
/// a value that does not name this attempt's ref, or whose ref is gone, is
/// `StagingExpired`. A ref that still holds a different object is the same answer —
/// a credential is only a claim on one commit.
///
/// The document's address is the caller's, not the commit's: neither the staging
/// ref nor the commit trailer block has a field for it (see the layout spec's
/// commit shape). Trusting it does not widen authority, because holding the
/// attempt credential already permits staging any address under that attempt.
pub fn resolve(
    repo: &Repo,
    attempt: &AttemptCredential,
    candidate: &StagedCandidate,
) -> Result<Staged, KnowledgeError> {
    let Some((attempt_id, commit)) = refs::parse_staging_credential(&candidate.staging.0) else {
        return Err(KnowledgeError::StagingExpired);
    };
    if attempt_id != attempt.0 {
        return Err(KnowledgeError::StagingExpired);
    }
    match repo.read_ref(&refs::staging(attempt_id, commit)?)? {
        Some(target) if target == commit => {}
        _ => return Err(KnowledgeError::StagingExpired),
    }
    let trailers = objects::read_trailers(&repo.local(), commit)?;
    let named = gix::hash::ObjectId::from_hex(candidate.commit.0.as_bytes()).ok();
    if named != Some(commit) || candidate.version != trailers.version {
        return Err(KnowledgeError::InvalidDocument(format!(
            "candidate disagrees with its staged record: {}",
            label(&candidate.document)
        )));
    }
    Ok(Staged { commit, trailers })
}

/// `discard`: the revoked marker first, then the staging set.
pub async fn discard(repo: &Repo, attempt: &AttemptCredential) -> Result<(), KnowledgeError> {
    match state(repo, attempt)? {
        Some(AttemptState::Revoked) => return Ok(()),
        Some(AttemptState::Live) => {}
        None => return Err(KnowledgeError::NotFound("attempt".to_owned())),
    }
    let live = repo.sentinels().live;
    let revoked = repo.sentinels().revoked;
    match repo.cas_advance(&refs::attempt(&attempt.0)?, live, revoked)? {
        Cas::Applied => {}
        // Another writer released it first, so the marker is revoked either way.
        Cas::Refused(Precondition::Mismatch) => return Ok(()),
        Cas::Refused(other) => return Err(busy(other)),
    }
    sweep_staging(repo, &attempt.0)
}

/// Delete every staging ref of `attempt`; a ref that moved or went is not an error.
pub fn sweep_staging(repo: &Repo, attempt: &str) -> Result<(), KnowledgeError> {
    for (name, target) in repo.list_refs(&staging_prefix(attempt)?)? {
        match repo.cas_delete(&name, target)? {
            Cas::Applied => {}
            Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {}
            Cas::Refused(other) => return Err(busy(other)),
        }
    }
    Ok(())
}

/// `refs/mindcore/staging/<enc attempt>/` — the prefix every candidate of one
/// attempt shares, so a sweep is one directory listing.
pub fn staging_prefix(attempt: &str) -> Result<String, KnowledgeError> {
    Ok(format!(
        "{}/{}",
        refs::STAGING_ROOT,
        refs::enc("attempt", attempt.as_bytes())?
    ))
}

/// The diagnostic spelling of an address; never a key.
pub fn label(document: &DocumentRef) -> String {
    format!("{}/{}", document.collection, document.entry_id)
}

/// Map a lost precondition onto the seam's answer. Outside a batch a busy ref lock
/// is a provider failure; task 3 adds the batch-side `RefBusy` outcome.
pub fn busy(precondition: Precondition) -> KnowledgeError {
    match precondition {
        Precondition::Busy => KnowledgeError::ProviderFailed("ref lock is busy".to_owned()),
        other => KnowledgeError::ProviderFailed(format!("ref edit refused: {other:?}")),
    }
}

fn stamp() -> Result<(u64, u32), KnowledgeError> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|error| KnowledgeError::ProviderFailed(format!("system clock: {error}")))?;
    Ok((now.as_secs(), now.subsec_nanos()))
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{DocumentHead, DocumentStore};

    use super::*;
    use crate::store::objects;
    use crate::store::GitDocumentStore;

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
        attempt: &AttemptCredential,
        document: &DocumentRef,
        base: Option<u64>,
        bytes: &[u8],
    ) -> Result<StagedCandidate, KnowledgeError> {
        store
            .stage(StageRequest {
                document,
                path: "docs/a.md",
                bytes,
                expected_base: base,
                attempt,
            })
            .await
    }

    #[tokio::test]
    async fn some_zero_on_an_empty_head_is_a_stale_fence_not_a_create() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("absent");

        assert_eq!(
            stage_one(&store, &attempt, &document, Some(0), b"# A\n").await,
            Err(KnowledgeError::StaleBase {
                document: "mind:contract/absent".to_owned(),
                expected: 0,
                current: 0,
            })
        );
        // The refusal wrote nothing: no head, and no staging ref to sweep.
        assert_eq!(store.head(&document).await.expect("head"), None);
        assert!(store
            .repo()
            .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
    }

    #[tokio::test]
    async fn none_on_a_tombstone_is_already_exists() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("stone");

        let first = stage_one(&store, &attempt, &document, None, b"# Stone\n")
            .await
            .expect("create");
        store.publish(&attempt, &first).await.expect("publish");
        let tombstone = stage_one(&store, &attempt, &document, Some(1), b"")
            .await
            .expect("tombstone");
        store.publish(&attempt, &tombstone).await.expect("publish");

        // The id is occupied by a dead version, so a create is refused and no
        // update fence can pretend the head is absent.
        assert_eq!(
            stage_one(&store, &attempt, &document, None, b"# Stone\n\nrevived\n").await,
            Err(KnowledgeError::AlreadyExists("stone".to_owned()))
        );
        assert_eq!(
            store.head(&document).await.expect("head"),
            Some(DocumentHead {
                document,
                version: 2,
                deleted: true,
            })
        );
    }

    #[tokio::test]
    async fn a_create_with_empty_bytes_is_refused() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        assert_eq!(
            stage_one(&store, &attempt, &entry("blank"), None, b"").await,
            Err(KnowledgeError::InvalidDocument(
                "create with empty bytes".to_owned()
            ))
        );
    }

    #[tokio::test]
    async fn a_revoked_attempt_answers_revoked_even_without_its_staging_ref() {
        let (_dir, store) = store().await;
        let _ = objects::Sentinels::write(&store.repo().local()).expect("sentinels");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("dropped");
        let candidate = stage_one(&store, &attempt, &document, None, b"# Dropped\n")
            .await
            .expect("stage");

        // Simulate a crash mid-discard: the marker is revoked and the staging ref is
        // already gone. Revoked still wins over `StagingExpired`.
        store.discard(&attempt).await.expect("discard");
        assert!(store
            .repo()
            .list_refs(&staging_prefix(&attempt.0).expect("prefix"))
            .expect("listing")
            .is_empty());
        assert_eq!(
            store.publish(&attempt, &candidate).await,
            Err(KnowledgeError::AttemptRevoked)
        );
        assert_eq!(
            stage_one(&store, &attempt, &document, None, b"# Dropped\n").await,
            Err(KnowledgeError::AttemptRevoked)
        );
    }

    #[tokio::test]
    async fn discard_answers_not_found_for_an_attempt_it_never_issued() {
        let (_dir, store) = store().await;
        assert_eq!(
            store
                .discard(&AttemptCredential("never-issued".to_owned()))
                .await,
            Err(KnowledgeError::NotFound("attempt".to_owned()))
        );
        // Idempotent once issued: the marker is kept forever.
        let attempt = store.begin_attempt().await.expect("attempt");
        store.discard(&attempt).await.expect("first discard");
        assert_eq!(store.discard(&attempt).await, Ok(()));
        assert_eq!(
            state(store.repo(), &attempt).expect("state"),
            Some(AttemptState::Revoked)
        );
    }

    #[tokio::test]
    async fn a_staging_credential_that_is_malformed_is_expired_not_a_panic() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        for credential in ["", "no-slash", "attempt/not-hex", "attempt/00"] {
            let candidate = StagedCandidate {
                document: entry("x"),
                commit: mindcore_spi::knowledge::CommitRef("00".to_owned()),
                version: 1,
                staging: StagingCredential(credential.to_owned()),
            };
            assert_eq!(
                store.publish(&attempt, &candidate).await,
                Err(KnowledgeError::StagingExpired),
                "{credential:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_attempt_is_not_found_after_the_revoked_check() {
        let (_dir, store) = store().await;
        let attempt = AttemptCredential("unknown".to_owned());
        assert_eq!(
            stage_one(&store, &attempt, &entry("a"), None, b"# A\n").await,
            Err(KnowledgeError::NotFound("attempt".to_owned()))
        );
    }

    #[tokio::test]
    async fn an_attempt_marker_holding_neither_sentinel_is_a_provider_failure() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        // Point the marker at a document commit: neither live nor revoked.
        let commit = objects::write_document(&store.repo().local(), "docs/a", b"x", None, 1)
            .expect("commit");
        let name = refs::attempt(&attempt.0).expect("ref");
        let current = store.repo().read_ref(&name).expect("read").expect("marker");
        assert_eq!(
            store.repo().cas_advance(&name, current, commit),
            Ok(Cas::Applied)
        );
        assert!(matches!(
            state(store.repo(), &attempt),
            Err(KnowledgeError::ProviderFailed(_))
        ));
    }
}
