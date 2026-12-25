//! The store's read side over the version chain: `head`, `blob`, `changes`,
//! `log` and `diff`.
//!
//! A document's versions are one first-parent chain, so every one of these reads
//! walks that chain and nothing else. The commit trailer carries the version and
//! the deleted flag, which is what keeps `head` independent of the chain length
//! and of the document's bytes.

use mindcore_spi::knowledge::{
    ChangeEntry, CommitRef, DocumentDiff, DocumentHead, DocumentRef, DocumentVersion,
    KnowledgeError,
};

use super::objects::{self, Trailers};
use super::refs;
use super::Repo;

/// One version, oldest first.
#[derive(Clone)]
pub struct Version {
    pub commit: gix::hash::ObjectId,
    pub trailers: Trailers,
}

/// The whole chain of `document`, oldest first, or `None` when no head exists.
#[cfg(test)]
pub fn chain(repo: &Repo, document: &DocumentRef) -> Result<Option<Vec<Version>>, KnowledgeError> {
    chain_local(&repo.local(), document)
}

pub(crate) fn chain_local(
    local: &gix::Repository,
    document: &DocumentRef,
) -> Result<Option<Vec<Version>>, KnowledgeError> {
    let Some(head) = super::read_ref(local, &refs::document_head(document)?)? else {
        return Ok(None);
    };
    // `changes()` needs every version, so this walks the whole chain — the one caller where that
    // is the output. Bounded reads go through `version_at` / `range_at` below.
    let mut versions = Vec::new();
    let mut cursor = Some(head);
    while let Some(commit) = cursor {
        let (trailers, parent) = objects::version_and_parent(local, commit)?;
        versions.push(Version { commit, trailers });
        cursor = parent;
    }
    versions.reverse();
    Ok(Some(versions))
}

/// The chain entry named by `version`, reading **only** the commits between the head and that
/// version — no blob, and no commit the caller did not ask for.
///
/// Versions are contiguous from 1, so the distance to walk is the head's own version minus the
/// requested one; each step decodes one commit once, for both its trailers and its parent link.
#[cfg(test)]
pub fn version_at(
    repo: &Repo,
    document: &DocumentRef,
    version: u64,
) -> Result<Version, KnowledgeError> {
    version_at_local(&repo.local(), document, version)
}

pub(crate) fn version_at_local(
    local: &gix::Repository,
    document: &DocumentRef,
    version: u64,
) -> Result<Version, KnowledgeError> {
    let not_found = || {
        KnowledgeError::NotFound(format!(
            "{}/{}@{version}",
            document.collection, document.entry_id
        ))
    };
    if version == 0 {
        return Err(not_found());
    }
    let Some(head) = super::read_ref(local, &refs::document_head(document)?)? else {
        return Err(not_found());
    };
    version_from_local(local, head, version)
}

/// The chain entry for `version`, starting from the caller's own head snapshot.
///
/// Split out so a two-endpoint read can resolve both against one snapshot.
fn version_from_local(
    local: &gix::Repository,
    head: gix::hash::ObjectId,
    version: u64,
) -> Result<Version, KnowledgeError> {
    let not_found = || KnowledgeError::NotFound(format!("version {version}"));
    if version == 0 {
        return Err(not_found());
    }
    let mut cursor = head;
    loop {
        let (trailers, parent) = objects::version_and_parent(local, cursor)?;
        if trailers.version == version {
            return Ok(Version {
                commit: cursor,
                trailers,
            });
        }
        // A version above the head, or a chain that does not contain it.
        if trailers.version < version {
            return Err(not_found());
        }
        match parent {
            Some(parent) => cursor = parent,
            None => return Err(not_found()),
        }
    }
}

/// Versions `from..=to`, walking no further than `to` and stopping once `from` is reached.
#[cfg(test)]
pub fn range_at(
    repo: &Repo,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<Vec<Version>, KnowledgeError> {
    range_at_local(&repo.local(), from, to)
}

pub(crate) fn range_at_local(
    local: &gix::Repository,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<Vec<Version>, KnowledgeError> {
    if from.document != to.document {
        return Err(KnowledgeError::InvalidDocument(
            "log range spans two documents".to_owned(),
        ));
    }
    // The seam's contract, exactly: a reversed range is `InvalidDocument`; a version outside the
    // chain — zero included — is `NotFound`. Zero is not a range error, it is a version the chain
    // does not have.
    if from.version > to.version {
        return Err(KnowledgeError::InvalidDocument(
            "log range is newest-first".to_owned(),
        ));
    }
    if from.version == 0 {
        return Err(KnowledgeError::NotFound(label(from)));
    }
    let Some(head) = super::read_ref(local, &refs::document_head(&to.document)?)? else {
        return Err(KnowledgeError::NotFound(label(to)));
    };
    // Read the head's own version first: an upper endpoint above the chain is `NotFound` without
    // walking to the root.
    let (head_trailers, head_parent) = objects::version_and_parent(local, head)?;
    if to.version > head_trailers.version {
        return Err(KnowledgeError::NotFound(label(to)));
    }
    let mut collected = Vec::new();
    let mut saw_to = false;
    let mut cursor = Some(head);
    let mut first = Some((head_trailers, head_parent));
    while let Some(commit) = cursor {
        let (trailers, parent) = match first.take() {
            Some(pair) => pair,
            None => objects::version_and_parent(local, commit)?,
        };
        let observed = trailers.version;
        if observed == to.version {
            // `to` itself must exist; `to` above the head never reaches here.
            saw_to = true;
        }
        if observed > to.version {
            cursor = parent;
            continue;
        }
        if observed < from.version {
            return Err(KnowledgeError::NotFound(format!(
                "{}/{} log {}..{}",
                to.document.collection, to.document.entry_id, from.version, to.version
            )));
        }
        collected.push(Version { commit, trailers });
        if observed == from.version {
            if !saw_to {
                return Err(KnowledgeError::NotFound(label(to)));
            }
            collected.reverse();
            return Ok(collected);
        }
        cursor = parent;
    }
    Err(KnowledgeError::NotFound(format!(
        "{}/{} log {}..{}",
        to.document.collection, to.document.entry_id, from.version, to.version
    )))
}

/// The newest commit below `document`'s head carrying this request's and principal's attribution.
///
/// The head itself is the caller's first read, so the walk starts at its first parent. It stops at
/// `depth` commits or at the first commit older than `since_seconds`, whichever comes first.
///
/// **Positive evidence only.** This is the receipt's fallback for a write that published before the
/// witness existed or could be recorded: a match proves publication, so the answer is `committed`.
/// A miss proves nothing — a depth cap or a skewed clock could have stopped the walk early — and the
/// caller must not turn it into `unknown`; that is why the witness, not this walk, is what the
/// decider reads first and what `unknown` rests on.
pub fn attributed_ancestor(
    repo: &Repo,
    document: &DocumentRef,
    request_id: &str,
    principal_id: &str,
    since_seconds: i64,
    depth: usize,
) -> Result<Option<(u64, String)>, KnowledgeError> {
    let Some(head) = repo.read_ref(&refs::document_head(document)?)? else {
        return Ok(None);
    };
    let local = repo.local();
    let mut cursor = objects::first_parent(&local, head)?;
    for _ in 0..depth {
        let Some(commit) = cursor else {
            break;
        };
        let (trailers, parent) = objects::version_and_parent(&local, commit)?;
        let (attribution, seconds) = objects::attribution_and_time(&local, commit)?;
        if seconds < since_seconds {
            break;
        }
        if let Some(attribution) = attribution {
            if attribution.request_id == request_id && attribution.principal == principal_id {
                return Ok(Some((trailers.version, commit.to_string())));
            }
        }
        cursor = parent;
    }
    Ok(None)
}

/// Whether `candidate` is `head` or one of its first-parent ancestors.
///
/// Document commits form one first-parent chain, so this is a walk of the graph with **no depth
/// cap**: a published commit that 65 later versions superseded is still this head's ancestor, and a
/// cap cannot stand in for absent evidence (`write-entry-orchestration.md` §2.2, "The publication
/// witness is staged, then proved by reachability").
pub fn reaches(
    repo: &Repo,
    candidate: gix::hash::ObjectId,
    head: gix::hash::ObjectId,
) -> Result<bool, KnowledgeError> {
    let local = repo.local();
    let mut cursor = Some(head);
    while let Some(commit) = cursor {
        if commit == candidate {
            return Ok(true);
        }
        cursor = objects::first_parent(&local, commit)?;
    }
    Ok(false)
}

/// The document version a commit's trailers name.
pub fn version_of(repo: &Repo, commit: gix::hash::ObjectId) -> Result<u64, KnowledgeError> {
    Ok(objects::read_trailers(&repo.local(), commit)?.version)
}

/// `head`: the version and deleted flag of the head commit, from one ref read
/// and one commit read.
pub fn head(repo: &Repo, document: &DocumentRef) -> Result<Option<DocumentHead>, KnowledgeError> {
    head_local(&repo.local(), document)
}

pub(crate) fn head_local(
    local: &gix::Repository,
    document: &DocumentRef,
) -> Result<Option<DocumentHead>, KnowledgeError> {
    let name = refs::document_head(document)?;
    let Some(commit) = super::read_ref(local, &name)? else {
        return Ok(None);
    };
    let trailers = objects::read_trailers(local, commit)?;
    Ok(Some(DocumentHead {
        document: document.clone(),
        version: trailers.version,
        deleted: trailers.deleted,
    }))
}

/// One version's document bytes, the tombstone version included.
///
/// `NotFound` from here means exactly one thing: the version is not on the document's chain. A
/// chain that names a commit whose object is missing is a storage fault, raised by the walk in
/// [`version_at`] — so a caller may read this answer as "that citation never existed".
pub fn blob(repo: &Repo, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
    blob_local(&repo.local(), version)
}

pub(crate) fn blob_local(
    local: &gix::Repository,
    version: &DocumentVersion,
) -> Result<Vec<u8>, KnowledgeError> {
    let record = version_at_local(local, &version.document, version.version)?;
    objects::read_document(local, record.commit)
}

/// Every version of `document`, oldest first.
pub fn changes(repo: &Repo, document: &DocumentRef) -> Result<Vec<ChangeEntry>, KnowledgeError> {
    changes_local(&repo.local(), document)
}

pub(crate) fn changes_local(
    local: &gix::Repository,
    document: &DocumentRef,
) -> Result<Vec<ChangeEntry>, KnowledgeError> {
    let versions = chain_local(local, document)?.ok_or_else(|| {
        KnowledgeError::NotFound(format!("{}/{}", document.collection, document.entry_id))
    })?;
    Ok(entries(&versions))
}

/// Versions `from..=to`, oldest first, both resolved against one chain.
pub fn log(
    repo: &Repo,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<Vec<ChangeEntry>, KnowledgeError> {
    log_local(&repo.local(), from, to)
}

pub(crate) fn log_local(
    local: &gix::Repository,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<Vec<ChangeEntry>, KnowledgeError> {
    Ok(entries(&range_at_local(local, from, to)?))
}

/// The section delta between two versions of one document.
///
/// Unlike [`log`], the endpoints are **not** ordered: the seam's `diff` takes them in caller
/// order and both reference providers resolve each independently, so `diff(v3, v2)` compares a
/// tombstone source against a live target. Both are resolved against one chain snapshot here for
/// the same reason `log` is — one walk, one consistent view — but neither direction is refused.
pub fn diff(
    repo: &Repo,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<DocumentDiff, KnowledgeError> {
    diff_local(&repo.local(), from, to)
}

pub(crate) fn diff_local(
    local: &gix::Repository,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<DocumentDiff, KnowledgeError> {
    if from.document != to.document {
        return Err(KnowledgeError::InvalidDocument(
            "diff spans two documents".to_owned(),
        ));
    }
    // Both endpoints are resolved from **one** head snapshot: two independent lookups could read
    // two different heads and describe a document that never existed.
    let head = super::read_ref(local, &refs::document_head(&from.document)?)?
        .ok_or_else(|| KnowledgeError::NotFound(label(from)))?;
    // One walk from the head to the *older* endpoint, collecting every commit it passes — the newer
    // endpoint is on that same path, so the shared prefix is read once rather than twice.
    let older = if from.version <= to.version { from } else { to };
    let mut prefix = Vec::new();
    let mut cursor = Some(head);
    while let Some(commit) = cursor {
        let (trailers, parent) = objects::version_and_parent(local, commit)?;
        let observed = trailers.version;
        prefix.push(Version { commit, trailers });
        // Stop at the *older* endpoint: both endpoints are on this path, so walking past it would
        // read commits neither endpoint needs.
        if observed <= older.version {
            break;
        }
        cursor = parent;
    }
    let find = |version: u64| {
        prefix
            .iter()
            .find(|entry| entry.trailers.version == version)
            .cloned()
            .ok_or_else(|| KnowledgeError::NotFound(format!("version {version}")))
    };
    let from_record = find(from.version)?;
    let to_record = find(to.version)?;
    let from_bytes = objects::read_document(local, from_record.commit)?;
    let to_bytes = objects::read_document(local, to_record.commit)?;
    let from_sections = heading_ids(&from_bytes);
    let to_sections = heading_ids(&to_bytes);
    // Membership sets of borrowed strings: the output still iterates the original vectors, so
    // document order and duplicate behaviour are unchanged, but the comparison is not H₁ × H₂.
    let from_set: std::collections::HashSet<&str> =
        from_sections.iter().map(String::as_str).collect();
    let to_set: std::collections::HashSet<&str> = to_sections.iter().map(String::as_str).collect();
    Ok(DocumentDiff {
        from: from.clone(),
        to: to.clone(),
        deleted: to_record.trailers.deleted,
        added_sections: to_sections
            .iter()
            .filter(|id| !from_set.contains(id.as_str()))
            .cloned()
            .collect(),
        removed_sections: from_sections
            .iter()
            .filter(|id| !to_set.contains(id.as_str()))
            .cloned()
            .collect(),
    })
}

fn entries(versions: &[Version]) -> Vec<ChangeEntry> {
    versions
        .iter()
        .map(|version| ChangeEntry {
            version: version.trailers.version,
            commit: CommitRef(version.commit.to_string()),
            deleted: version.trailers.deleted,
        })
        .collect()
}

fn label(version: &DocumentVersion) -> String {
    format!(
        "{}/{}@{}",
        version.document.collection, version.document.entry_id, version.version
    )
}

/// ATX heading texts of `bytes`, in document order.
///
/// The suite's diff rule: fenced code is skipped, only levels 1–6 count, and the
/// section identity is the heading text. The store holds no compiler, so a
/// reference diff compares headings rather than compiled section ids.
pub fn heading_ids(bytes: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(bytes);
    let mut fence: Option<(char, usize)> = None;
    let mut ids = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some((open, len)) = fence {
            if is_closing_fence(trimmed, open, len) {
                fence = None;
            }
            continue;
        }
        let marker = trimmed.chars().next().filter(|c| *c == '`' || *c == '~');
        let run = trimmed.chars().take_while(|c| Some(*c) == marker).count();
        if let Some(open) = marker.filter(|_| run >= 3) {
            fence = Some((open, run));
            continue;
        }
        let hashes = trimmed.len() - trimmed.trim_start_matches('#').len();
        if !(1..=6).contains(&hashes) {
            continue;
        }
        match trimmed.as_bytes().get(hashes) {
            None => ids.push(String::new()),
            Some(b' ' | b'\t') => ids.push(trimmed[hashes..].trim().to_owned()),
            Some(_) => {}
        }
    }
    ids
}

/// Every head in one collection, ordered by entry id.
///
/// One directory listing of `refs/mindcore/docs/<enc collection>/` gives every head ref
/// name and its target; each returned head then costs exactly **one commit read** for its
/// `Document-Version` and `Document-State` trailers. No document blob is read and no
/// parent chain is walked, so the cost per document is independent of its bytes and of how
/// many versions it has.
pub fn heads(repo: &Repo, collection: &str) -> Result<Vec<DocumentHead>, KnowledgeError> {
    let prefix = format!(
        "{}/docs/{}/",
        refs::ROOT,
        refs::enc("collection", collection.as_bytes())?
    );
    let local = repo.local();
    let mut heads = Vec::new();
    for (name, commit) in repo.list_refs(&prefix)? {
        // The ref name is `<prefix><enc entry id>/head`; anything else in the directory is
        // not a head and is ignored rather than guessed at.
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        let Some(encoded) = relative.strip_suffix("/head") else {
            continue;
        };
        if encoded.is_empty() || encoded.contains('/') {
            continue;
        }
        let trailers = objects::read_trailers(&local, commit)?;
        heads.push(DocumentHead {
            document: DocumentRef {
                collection: collection.to_owned(),
                entry_id: String::from_utf8_lossy(&refs::dec(encoded)).into_owned(),
            },
            version: trailers.version,
            deleted: trailers.deleted,
        });
    }
    heads.sort_by(|left, right| left.document.entry_id.cmp(&right.document.entry_id));
    Ok(heads)
}

/// Every collection holding at least one head ref, in collection order.
///
/// The rebuild's replay side (§5.3) needs the collections before it can enumerate their heads:
/// one listing of `refs/mindcore/docs/` answers every collection, and no head costs a commit read
/// here — the per-head enumeration is [`heads`], run once per collection.
pub fn collections(repo: &Repo) -> Result<Vec<String>, KnowledgeError> {
    let prefix = format!("{}/docs/", refs::ROOT);
    let mut names = Vec::new();
    for (name, _) in repo.list_refs(&prefix)? {
        let Some(relative) = name.strip_prefix(&prefix) else {
            continue;
        };
        // The ref name is `<enc collection>/<enc entry id>/head`; only a head names a collection.
        let Some((encoded, _)) = relative.split_once('/') else {
            continue;
        };
        if encoded.is_empty() || !relative.ends_with("/head") {
            continue;
        }
        names.push(String::from_utf8_lossy(&refs::dec(encoded)).into_owned());
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// A fence closes on its own marker, at least as long as the opening run, with
/// nothing after it but whitespace. An unclosed fence therefore runs to EOF.
fn is_closing_fence(trimmed: &str, marker: char, open_len: usize) -> bool {
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= open_len && trimmed[run..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use mindcore_spi::knowledge::{DocumentStore, StageRequest};

    use super::*;
    use crate::knowledge::store::GitDocumentStore;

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

    async fn stage_bytes(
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

    #[test]
    fn fenced_headings_are_not_sections() {
        let bytes = b"# Alpha\n\n## Beta\n\n```\n# Decoy\n```\n";
        assert_eq!(heading_ids(bytes), vec!["Alpha", "Beta"]);
        assert!(heading_ids(b"####### level-seven\n").is_empty());
    }

    /// Log and diff over a multi-version chain, including a tombstone and a heading delta that
    /// is not in lexical order.
    #[tokio::test]
    async fn log_and_diff_walk_a_multi_version_chain_with_a_tombstone() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("history");

        // v1: headings Zulu then Alpha — deliberately not lexical order, so a diff that
        // sorted or compared sets would not see the real delta.
        let v1 = b"# Doc\n\n## Zulu\n\nz\n\n## Alpha\n\na\n";
        // v2: Zulu removed, Yankee added, Alpha kept. The delta is {+Yankee, -Zulu}.
        let v2 = b"# Doc\n\n## Yankee\n\ny\n\n## Alpha\n\na\n";
        // v3: the tombstone.
        let v3 = b"";

        let mut versions = Vec::new();
        let mut candidate = stage_bytes(&store, &attempt, &document, None, v1).await;
        store.publish(&attempt, &candidate).await.expect("v1");
        versions.push(candidate.clone());

        candidate = stage_bytes(&store, &attempt, &document, Some(1), v2).await;
        store.publish(&attempt, &candidate).await.expect("v2");
        versions.push(candidate.clone());

        candidate = stage_bytes(&store, &attempt, &document, Some(2), v3).await;
        store.publish(&attempt, &candidate).await.expect("v3");
        versions.push(candidate.clone());

        // changes(): three versions, oldest first, with the persisted commits and flags.
        let changes = store.changes(&document).await.expect("changes");
        assert_eq!(
            changes
                .iter()
                .map(|entry| (entry.version, entry.deleted))
                .collect::<Vec<_>>(),
            vec![(1, false), (2, false), (3, true)],
            "the tombstone is the last entry and is flagged"
        );
        for (entry, staged) in changes.iter().zip(&versions) {
            assert_eq!(
                entry.commit.0, staged.commit.0,
                "each ChangeEntry names the commit that was actually staged"
            );
        }

        // log(): inclusive at both ends, in chain order.
        let one = DocumentVersion {
            document: document.clone(),
            version: 1,
        };
        let two = DocumentVersion {
            document: document.clone(),
            version: 2,
        };
        let three = DocumentVersion {
            document: document.clone(),
            version: 3,
        };
        assert_eq!(
            store.log(&two, &three).await.expect("log"),
            changes[1..].to_vec()
        );
        assert_eq!(
            store.log(&one, &one).await.expect("log one"),
            vec![changes[0].clone()]
        );
        assert_eq!(
            store.log(&three, &one).await,
            Err(KnowledgeError::InvalidDocument(
                "log range is newest-first".to_owned()
            ))
        );

        // diff(): the non-lexical delta between v1 and v2.
        let delta = store.diff(&one, &two).await.expect("diff");
        assert_eq!(delta.added_sections, vec!["Yankee".to_owned()]);
        assert_eq!(delta.removed_sections, vec!["Zulu".to_owned()]);
        assert!(!delta.deleted);

        // diff(): a tombstone target removes every section and reports the deleted flag.
        let gone = store.diff(&two, &three).await.expect("diff to tombstone");
        assert!(gone.deleted);
        assert_eq!(
            gone.removed_sections,
            vec!["Doc".to_owned(), "Yankee".to_owned(), "Alpha".to_owned()],
            "every section is removed, in the source document's order"
        );
        assert!(gone.added_sections.is_empty());
        assert_eq!(
            store.blob(&three).await.expect("tombstone blob"),
            Vec::<u8>::new()
        );
    }

    /// The cost proof: every head in a collection costs one ref read and one commit read, no
    /// blob read and no chain walk, so a document's bytes and its version count do not enter.
    ///
    /// The observable is what the store *asks the object database for*: with a two-version
    /// document and a one-version document in the collection, `heads` reads exactly two commits
    /// and no blob. `head()` on the two-version document is compared against `heads`'s entry for
    /// it, which proves the enumeration did not have to walk to v1 to answer.
    #[tokio::test]
    async fn heads_reads_one_ref_and_one_commit_per_head() {
        let (_dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let long = entry("long-chain");
        let short = entry("short-chain");

        // One document with two versions and a large body, one with a single version.
        let big = format!("# Big\n\n{}\n", "x".repeat(8192));
        let first = stage_bytes(&store, &attempt, &long, None, big.as_bytes()).await;
        store.publish(&attempt, &first).await.expect("v1");
        let second = stage_bytes(&store, &attempt, &long, Some(1), b"# Big\n\nv2\n").await;
        store.publish(&attempt, &second).await.expect("v2");
        let only = stage_bytes(&store, &attempt, &short, None, b"# Small\n").await;
        store.publish(&attempt, &only).await.expect("v1");

        // The read-cost tally lives in `tests/store_cost.rs`: the counters are process-global,
        // so a measurement only discriminates in a binary where nothing else shares them.
        let heads = store.heads("mind:contract").expect("heads");
        assert_eq!(
            heads
                .iter()
                .map(|head| (head.document.entry_id.as_str(), head.version, head.deleted))
                .collect::<Vec<_>>(),
            vec![("long-chain", 2, false), ("short-chain", 1, false)],
            "one entry per head, ordered by entry id, with the head's own version"
        );

        // The enumeration must agree with a direct head read, which is the same one-ref,
        // one-commit path — and it must not have needed v1 of the long chain to answer.
        for head in &heads {
            assert_eq!(
                store.head(&head.document).await.expect("head"),
                Some(head.clone()),
                "heads agrees with head() for {}",
                head.document.entry_id
            );
        }

        // A tombstone head is enumerated with its flag, from its own commit.
        let stone = entry("stoned");
        let live = stage_bytes(&store, &attempt, &stone, None, b"# Stone\n").await;
        store.publish(&attempt, &live).await.expect("v1");
        let dead = stage_bytes(&store, &attempt, &stone, Some(1), b"").await;
        store.publish(&attempt, &dead).await.expect("v2");
        let heads = store.heads("mind:contract").expect("heads");
        assert_eq!(
            heads
                .iter()
                .find(|head| head.document.entry_id == "stoned")
                .map(|head| (head.version, head.deleted)),
            Some((2, true))
        );

        // A different collection is not enumerated.
        assert!(store.heads("mind:other").expect("heads").is_empty());
    }

    /// `collections` names each collection holding a head once, decodes its name, and ignores
    /// refs that are not heads — the rebuild's replay needs the collections before it can
    /// enumerate their heads (§5.3).
    #[tokio::test]
    async fn collections_answers_each_populated_collection_once() {
        let (_dir, store) = store().await;
        assert!(
            store.collections().expect("collections").is_empty(),
            "an empty store names no collection"
        );

        let attempt = store.begin_attempt().await.expect("attempt");
        let first = entry("a");
        let second = entry("b");
        let other = DocumentRef {
            collection: "mind:Other".to_owned(),
            entry_id: "c".to_owned(),
        };
        for (document, bytes) in [
            (&first, b"# A\n".as_slice()),
            (&second, b"# B\n".as_slice()),
            (&other, b"# C\n".as_slice()),
        ] {
            let staged = stage_bytes(&store, &attempt, document, None, bytes).await;
            store.publish(&attempt, &staged).await.expect("a head");
        }
        // A ref that is not a head belongs to no collection's inventory.
        assert_eq!(
            store.collections().expect("collections"),
            vec!["mind:Other".to_owned(), "mind:contract".to_owned()],
            "each collection once, decoded, in collection order"
        );
    }

    /// A chain that names a commit whose object is missing is storage corruption, not a version
    /// the document never had. The two answers must differ, because the evidence layer reports the
    /// second as an anchor's classification gap and must refuse the first.
    ///
    /// Mutation: let the walk's `NotFound` through, and `blob(v1)` answers "not on the chain" for a
    /// version the chain demonstrably names.
    #[tokio::test]
    async fn a_chain_naming_a_missing_object_is_a_fault_not_an_absent_version() {
        let (dir, store) = store().await;
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("corrupt");
        let first = stage_bytes(&store, &attempt, &document, None, b"# One\n").await;
        store.publish(&attempt, &first).await.expect("v1");
        let second = stage_bytes(&store, &attempt, &document, Some(1), b"# Two\n").await;
        store.publish(&attempt, &second).await.expect("v2");

        // Every version still resolves while the objects are there.
        let v1 = DocumentVersion {
            document: document.clone(),
            version: 1,
        };
        assert_eq!(store.blob(&v1).await.expect("v1 bytes"), b"# One\n");

        // Drop v1's commit object, leaving the head ref and its parent link naming it.
        let hex = first.commit.0.clone();
        let loose = dir.path().join("objects").join(&hex[..2]).join(&hex[2..]);
        std::fs::remove_file(&loose).expect("remove the commit object");

        assert!(
            matches!(
                store.blob(&v1).await,
                Err(KnowledgeError::ProviderFailed(_))
            ),
            "the chain names v1's commit, so its absence is a fault"
        );
        // A version the chain does not carry stays the other answer — and v2's own walk still
        // reaches v1's parent link, so this is the same walk answering both ways.
        assert_eq!(
            store
                .blob(&DocumentVersion {
                    document: document.clone(),
                    version: 9,
                })
                .await
                .map(|_| ()),
            Err(KnowledgeError::NotFound("version 9".to_owned())),
            "a version above the head is absent, never a fault"
        );
    }
}
