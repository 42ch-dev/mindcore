//! git provider: the suite's call site for `GitDocumentStore`.
//!
//! The read and write-refusal groups against the bare-Git provider. The
//! writable-publication group is the batch task's; the write-refusal group's probe
//! exercises the capability answer this provider gives related-set publication in
//! the meantime.

use std::sync::Arc;

use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{Compiler, DocumentStore, MemoryReadBinding, ReadBinding};

use super::{read, seed_versions, writable, write_refusal, LineCompiler};

/// The provider under test, its seeded fixture, and the binding composed over it.
async fn store() -> (
    tempfile::TempDir,
    Arc<dyn DocumentStore>,
    Arc<dyn ReadBinding>,
) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store: Arc<dyn DocumentStore> =
        Arc::new(GitDocumentStore::init(dir.path()).expect("bare repository"));
    seed_versions(store.as_ref()).await;
    let reader: Arc<dyn ReadBinding> = Arc::new(MemoryReadBinding::new(
        Arc::clone(&store),
        Arc::new(LineCompiler) as Arc<dyn Compiler>,
    ));
    (dir, store, reader)
}

/// An empty Git store for cases that do not want the seeded fixture.
pub(super) async fn empty_store() -> (tempfile::TempDir, Arc<dyn DocumentStore>) {
    let dir = tempfile::tempdir().expect("temp dir");
    let store: Arc<dyn DocumentStore> =
        Arc::new(GitDocumentStore::init(dir.path()).expect("bare repository"));
    (dir, store)
}

#[tokio::test]
async fn git_provider_passes_the_read_group() {
    let (_dir, store, reader) = store().await;
    read::read_group(store.as_ref(), reader.as_ref()).await;
}

#[tokio::test]
async fn git_provider_passes_the_write_refusal_group() {
    let (_dir, store, _reader) = store().await;
    write_refusal::write_refusal_group(store.as_ref()).await;
}

/// AC7: the writable-publication group, the third and last of the suite's groups.
#[tokio::test]
async fn git_provider_passes_the_writable_publication_group() {
    let (_dir, store, _reader) = store().await;
    writable::writable_publication_group(store.as_ref()).await;
}
