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
#[derive(Clone, Copy)]
pub struct Version {
    pub commit: gix::hash::ObjectId,
    pub trailers: Trailers,
}

/// The whole chain of `document`, oldest first, or `None` when no head exists.
pub fn chain(repo: &Repo, document: &DocumentRef) -> Result<Option<Vec<Version>>, KnowledgeError> {
    let name = refs::document_head(document)?;
    let Some(mut commit) = repo.read_ref(&name)? else {
        return Ok(None);
    };
    let local = repo.local();
    let mut versions = Vec::new();
    loop {
        let trailers = objects::read_trailers(&local, commit)?;
        versions.push(Version { commit, trailers });
        match objects::first_parent(&local, commit)? {
            Some(parent) => commit = parent,
            None => break,
        }
    }
    versions.reverse();
    Ok(Some(versions))
}

/// `head`: the version and deleted flag of the head commit, from one ref read
/// and one commit read.
pub async fn head(
    repo: &Repo,
    document: &DocumentRef,
) -> Result<Option<DocumentHead>, KnowledgeError> {
    let name = refs::document_head(document)?;
    let Some(commit) = repo.read_ref(&name)? else {
        return Ok(None);
    };
    let trailers = objects::read_trailers(&repo.local(), commit)?;
    Ok(Some(DocumentHead {
        document: document.clone(),
        version: trailers.version,
        deleted: trailers.deleted,
    }))
}

/// One version's document bytes, the tombstone version included.
pub async fn blob(repo: &Repo, version: &DocumentVersion) -> Result<Vec<u8>, KnowledgeError> {
    let versions =
        chain(repo, &version.document)?.ok_or_else(|| KnowledgeError::NotFound(label(version)))?;
    let record = versions
        .get(usize::try_from(version.version.saturating_sub(1)).unwrap_or(usize::MAX))
        .filter(|record| record.trailers.version == version.version)
        .ok_or_else(|| KnowledgeError::NotFound(label(version)))?;
    objects::read_document(&repo.local(), record.commit)
}

/// Every version of `document`, oldest first.
pub async fn changes(
    repo: &Repo,
    document: &DocumentRef,
) -> Result<Vec<ChangeEntry>, KnowledgeError> {
    let versions = chain(repo, document)?.ok_or_else(|| {
        KnowledgeError::NotFound(format!("{}/{}", document.collection, document.entry_id))
    })?;
    Ok(entries(&versions))
}

/// Versions `from..=to`, oldest first, both resolved against one chain.
pub async fn log(
    repo: &Repo,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<Vec<ChangeEntry>, KnowledgeError> {
    let versions = range(repo, from, to)?;
    Ok(entries(&versions))
}

/// The section delta between two versions of one document.
pub async fn diff(
    repo: &Repo,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<DocumentDiff, KnowledgeError> {
    if from.document != to.document {
        return Err(KnowledgeError::InvalidDocument(
            "diff spans two documents".to_owned(),
        ));
    }
    let versions = range(repo, from, to)?;
    let local = repo.local();
    let from_bytes = objects::read_document(&local, versions[0].commit)?;
    let to_bytes = objects::read_document(
        &local,
        versions
            .last()
            .map_or(versions[0].commit, |version| version.commit),
    )?;
    let from_sections = heading_ids(&from_bytes);
    let to_sections = heading_ids(&to_bytes);
    Ok(DocumentDiff {
        from: from.clone(),
        to: to.clone(),
        deleted: versions
            .last()
            .is_some_and(|version| version.trailers.deleted),
        added_sections: to_sections
            .iter()
            .filter(|id| !from_sections.contains(id))
            .cloned()
            .collect(),
        removed_sections: from_sections
            .iter()
            .filter(|id| !to_sections.contains(id))
            .cloned()
            .collect(),
    })
}

/// The chain slice `from..=to`. A reversed range is a caller error; a version the
/// chain does not hold at the position its trailer names is `NotFound`.
fn range(
    repo: &Repo,
    from: &DocumentVersion,
    to: &DocumentVersion,
) -> Result<Vec<Version>, KnowledgeError> {
    if from.document != to.document {
        return Err(KnowledgeError::InvalidDocument(
            "log range spans two documents".to_owned(),
        ));
    }
    if from.version > to.version {
        return Err(KnowledgeError::InvalidDocument(
            "log range is newest-first".to_owned(),
        ));
    }
    let versions = chain(repo, &to.document)?.ok_or_else(|| KnowledgeError::NotFound(label(to)))?;
    let start = usize::try_from(from.version.saturating_sub(1)).unwrap_or(usize::MAX);
    let end = usize::try_from(to.version).unwrap_or(usize::MAX);
    if from.version == 0
        || to.version == 0
        || end > versions.len()
        || versions[start].trailers.version != from.version
        || versions[end - 1].trailers.version != to.version
    {
        return Err(KnowledgeError::NotFound(format!(
            "{}/{} log {}..{}",
            to.document.collection, to.document.entry_id, from.version, to.version
        )));
    }
    Ok(versions[start..end].to_vec())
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

/// A fence closes on its own marker, at least as long as the opening run, with
/// nothing after it but whitespace. An unclosed fence therefore runs to EOF.
fn is_closing_fence(trimmed: &str, marker: char, open_len: usize) -> bool {
    let run = trimmed.chars().take_while(|c| *c == marker).count();
    run >= open_len && trimmed[run..].trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fenced_headings_are_not_sections() {
        let bytes = b"# Alpha\n\n## Beta\n\n```\n# Decoy\n```\n";
        assert_eq!(heading_ids(bytes), vec!["Alpha", "Beta"]);
        assert!(heading_ids(b"####### level-seven\n").is_empty());
    }
}
