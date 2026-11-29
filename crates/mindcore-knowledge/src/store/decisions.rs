//! The attempt→decisions index the fenced ownership check reads.
//!
//! `write-entry-orchestration.md` §2.5 keys a decision by its operation id, so `batch/` cannot be
//! listed per attempt: a settlement that asked "does this attempt carry another decision?" by
//! listing the namespace cost `B(B+1)/2` ref visits for `B` independent decisions (QC3-3). This
//! index is that question's answer, kept under the attempt fence beside the fence files, never as a
//! ref:
//!
//! - [`record`] runs in `publish_batch` under the attempt fence, **before** the decision ref is
//!   created, so a visible decision always has its entry.
//! - [`listed`] answers the attempt's decisions; a settlement then point-reads each decision ref and
//!   its record, which is bounded by the attempt's own work.
//! - [`forget`] runs under the fence when the decision ref is deleted; a stale entry left by a crash
//!   names an absent ref, which the readers skip.
//!
//! The index is auxiliary: an absent file (a repository written before it existed) makes the
//! ownership check fall back to one namespace listing, never to a wrong "last owner" answer.

use std::path::PathBuf;

use mindcore_spi::knowledge::KnowledgeError;

use super::refs::OperationId;
use super::Repo;

fn directory(repo: &Repo) -> PathBuf {
    repo.path().join("mindcore-decisions")
}

fn path(repo: &Repo, attempt: &str) -> PathBuf {
    directory(repo).join(crate::digest::digest(attempt.as_bytes()))
}

fn read(repo: &Repo, attempt: &str) -> Result<Vec<String>, KnowledgeError> {
    match std::fs::read_to_string(path(repo, attempt)) {
        Ok(body) => Ok(body
            .lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(KnowledgeError::ProviderFailed(format!(
            "the decision index of attempt {attempt} could not be read: {error}"
        ))),
    }
}

/// The decisions recorded on `attempt`, in write order.
pub(crate) fn listed(repo: &Repo, attempt: &str) -> Result<Vec<OperationId>, KnowledgeError> {
    let mut operations = Vec::new();
    for line in read(repo, attempt)? {
        let Some(operation) = decode(&line) else {
            return Err(KnowledgeError::ProviderFailed(format!(
                "the decision index of attempt {attempt} names an unreadable operation: {line}"
            )));
        };
        operations.push(operation);
    }
    Ok(operations)
}

/// Record `operation` as decided on `attempt`.
pub(crate) fn record(
    repo: &Repo,
    attempt: &str,
    operation: &OperationId,
) -> Result<(), KnowledgeError> {
    let mut lines = read(repo, attempt)?;
    let encoded = encode(operation);
    if !lines.iter().any(|line| line == &encoded) {
        lines.push(encoded);
        write(repo, attempt, &lines)?;
    }
    Ok(())
}

/// Drop `operation` from `attempt`'s index.
pub(crate) fn forget(
    repo: &Repo,
    attempt: &str,
    operation: &OperationId,
) -> Result<(), KnowledgeError> {
    let mut lines = read(repo, attempt)?;
    let encoded = encode(operation);
    let before = lines.len();
    lines.retain(|line| line != &encoded);
    if lines.len() != before || lines.is_empty() {
        write(repo, attempt, &lines)?;
    }
    Ok(())
}

fn write(repo: &Repo, attempt: &str, lines: &[String]) -> Result<(), KnowledgeError> {
    let directory = directory(repo);
    std::fs::create_dir_all(&directory).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("the decision index directory: {error}"))
    })?;
    let path = path(repo, attempt);
    let staged = path.with_extension("staged");
    let mut body = lines.join("\n");
    body.push('\n');
    std::fs::write(&staged, body).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("the decision index of {attempt}: {error}"))
    })?;
    std::fs::rename(&staged, &path).map_err(|error| {
        KnowledgeError::ProviderFailed(format!("the decision index of {attempt}: {error}"))
    })
}

fn encode(operation: &OperationId) -> String {
    match operation {
        OperationId::Bare(value) => format!("b\t{value}"),
        OperationId::Qualified {
            principal,
            request_digest,
        } => format!("q\t{principal}\t{request_digest}"),
    }
}

fn decode(line: &str) -> Option<OperationId> {
    if let Some(value) = line.strip_prefix("b\t") {
        return OperationId::bare(value).ok();
    }
    let (principal, request_digest) = line.strip_prefix("q\t")?.split_once('\t')?;
    let digest_ok = request_digest.len() == 32
        && request_digest
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'));
    if principal.is_empty() || !digest_ok {
        return None;
    }
    Some(OperationId::Qualified {
        principal: principal.to_owned(),
        request_digest: request_digest.to_owned(),
    })
}
