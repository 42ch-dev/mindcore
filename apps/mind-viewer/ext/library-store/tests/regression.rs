// Black-box regression tests for alias preservation, blob pruning and digest
// vectors after the sha2 0.11 alignment.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use mind_viewer_library_store::core::{DocInput, Store};
use tempfile::TempDir;

const KNOWN_ABC_DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn open_store() -> (TempDir, Store, PathBuf) {
    let temp = TempDir::new().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let root = base.join("store");
    let store = Store::open(&root).unwrap();
    (temp, store, root)
}

fn doc(path: &str, text: &str) -> DocInput {
    DocInput {
        path: path.to_string(),
        text: text.to_string(),
    }
}

fn blob_names(root: &Path, library_id: &str) -> BTreeSet<String> {
    let dir = root.join("libraries").join(library_id).join("blobs");
    fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn reupserting_primary_with_same_content_preserves_aliases() {
    let (_temp, store, root) = open_store();
    let library = store.create_library("Corpus", None).unwrap();

    let first = store
        .upsert_documents(
            &library.id,
            &[doc("a.md", "content X"), doc("b.md", "content X")],
            &[],
        )
        .unwrap();
    assert_eq!(first.documents.len(), 1);
    assert_eq!(first.documents[0].path, "a.md");
    assert_eq!(first.documents[0].aliases, vec!["b.md".to_string()]);

    let again = store
        .upsert_documents(&library.id, &[doc("a.md", "content X")], &[])
        .unwrap();
    assert_eq!(again.documents.len(), 1);
    assert_eq!(again.documents[0].path, "a.md");
    assert_eq!(again.documents[0].aliases, vec!["b.md".to_string()]);
    assert_eq!(
        store.read_document(&library.id, "b.md").unwrap().text,
        "content X"
    );
    assert_eq!(blob_names(&root, &library.id).len(), 1);
}

#[test]
fn replacing_document_content_prunes_the_old_blob() {
    let (_temp, store, root) = open_store();
    let library = store.create_library("Corpus", None).unwrap();

    let first = store
        .upsert_documents(&library.id, &[doc("a.md", "content X")], &[])
        .unwrap();
    let old_digest = first.documents[0].digest.clone();
    assert!(blob_names(&root, &library.id).contains(&old_digest));

    let replaced = store
        .upsert_documents(&library.id, &[doc("a.md", "content Y")], &[])
        .unwrap();
    let new_digest = replaced.documents[0].digest.clone();
    assert_ne!(old_digest, new_digest);

    let blobs = blob_names(&root, &library.id);
    assert!(!blobs.contains(&old_digest));
    assert!(blobs.contains(&new_digest));
    assert_eq!(
        store.read_document(&library.id, "a.md").unwrap().text,
        "content Y"
    );
}

#[test]
fn removing_document_prunes_only_unreferenced_blobs() {
    let (_temp, store, root) = open_store();
    let library = store.create_library("Corpus", None).unwrap();

    let upserted = store
        .upsert_documents(
            &library.id,
            &[doc("a.md", "alpha"), doc("b.md", "beta")],
            &[],
        )
        .unwrap();
    let digest_a = upserted
        .documents
        .iter()
        .find(|document| document.path == "a.md")
        .unwrap()
        .digest
        .clone();
    let digest_b = upserted
        .documents
        .iter()
        .find(|document| document.path == "b.md")
        .unwrap()
        .digest
        .clone();

    let remaining = store
        .remove_documents(&library.id, &["a.md".to_string()])
        .unwrap();
    assert_eq!(remaining.documents.len(), 1);
    assert_eq!(
        remaining.documents[0].digest, digest_b,
        "the remaining document keeps its blob"
    );
    let blobs = blob_names(&root, &library.id);
    assert!(!blobs.contains(&digest_a));
    assert!(blobs.contains(&digest_b));
    assert_eq!(
        store.read_document(&library.id, "b.md").unwrap().text,
        "beta"
    );
}

#[test]
fn sha256_known_vector_still_matches() {
    let (_temp, store, root) = open_store();
    let library = store.create_library("Corpus", None).unwrap();

    let upserted = store
        .upsert_documents(&library.id, &[doc("abc.md", "abc")], &[])
        .unwrap();
    assert_eq!(upserted.documents[0].digest, KNOWN_ABC_DIGEST);
    assert!(blob_names(&root, &library.id).contains(KNOWN_ABC_DIGEST));
}
