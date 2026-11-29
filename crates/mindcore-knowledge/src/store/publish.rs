//! Single-document publication: one compare-and-swap against the staged parent,
//! then the credential is consumed.
//!
//! The refusal order is the seam's and is fixed: `AttemptRevoked`, then
//! `NotFound("attempt")`, then `StagingExpired`, then `InvalidDocument`, then
//! `StaleBase`.
//!
//! A batch never settles here: `publish_batch`'s decision ref and the retained
//! staging credentials belong to the later task that owns settlement, so this
//! module writes one head and deletes one credential.

use mindcore_spi::knowledge::{
    AttemptCredential, DocumentVersion, KnowledgeError, StagedCandidate as Candidate,
};

use super::objects;
use super::stage::{self, resolve};
use super::{refs, Cas, Precondition, Repo};

/// `publish` for one document.
pub async fn publish(
    repo: &Repo,
    attempt: &AttemptCredential,
    candidate: &Candidate,
) -> Result<DocumentVersion, KnowledgeError> {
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

    // The head compare-and-swap is the publication: a create is
    // `MustNotExist`, an advance is `MustExistAndMatch` the staged parent.
    match current {
        None => match repo.cas_create(&name, staged.commit)? {
            Cas::Applied => {}
            Cas::Refused(Precondition::Exists) => {
                return Err(KnowledgeError::StaleBase {
                    document: stage::label(&candidate.document),
                    expected,
                    current: 0,
                })
            }
            Cas::Refused(other) => return Err(stage::busy(other)),
        },
        Some(parent) => match repo.cas_advance(&name, parent, staged.commit)? {
            Cas::Applied => {}
            Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {
                let current = repo
                    .read_ref(&name)?
                    .map(|commit| {
                        objects::read_trailers(&repo.local(), commit)
                            .map(|trailers| trailers.version)
                    })
                    .transpose()?
                    .unwrap_or(0);
                return Err(KnowledgeError::StaleBase {
                    document: stage::label(&candidate.document),
                    expected,
                    current,
                });
            }
            Cas::Refused(other) => return Err(stage::busy(other)),
        },
    }

    // The credential is consumed only after the head moved, so a crash leaves it
    // resolvable and the caller can observe what happened.
    let Some((_, commit)) = refs::parse_staging_credential(&candidate.staging.0) else {
        return Ok(DocumentVersion {
            document: candidate.document.clone(),
            version: staged.trailers.version,
        });
    };
    match repo.cas_delete(&refs::staging(&attempt.0, commit)?, commit)? {
        Cas::Applied => {}
        Cas::Refused(Precondition::Mismatch | Precondition::Missing) => {}
        Cas::Refused(other) => return Err(stage::busy(other)),
    }
    Ok(DocumentVersion {
        document: candidate.document.clone(),
        version: staged.trailers.version,
    })
}

/// The capability name the seam uses for related-set publication. This provider
/// answers it until the batch task takes that member over; it is not the read-only
/// face, because one document does publish here.
pub const CAPABILITY_RELATED_SET: &str = "knowledge.publish";

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};

    use super::super::GitDocumentStore;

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
}
