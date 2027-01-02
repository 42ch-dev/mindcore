// Black-box contract tests for the viewer-local content-addressed library store.
// These tests drive only the public `core` API and never reach native storage
// layout directly, so the persisted format stays free to change.

use std::path::{Path, PathBuf};

use mind_viewer_library_store::core::{
    DocInput, Document, ExcludedInput, Library, RunInput, RunRecord, Store, StoreError,
};
use tempfile::TempDir;

const KNOWN_ABC_DIGEST: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

fn temp_base() -> (TempDir, PathBuf) {
    let temp = TempDir::new().unwrap();
    // Canonicalizing the scratch base keeps platform temp symlinks out of the
    // root path itself, so symlink refusal tests stay about the store's rules.
    let base = temp.path().canonicalize().unwrap();
    (temp, base)
}

fn open_store(base: &Path) -> (Store, PathBuf) {
    let root = base.join("libraries");
    let store = Store::open(&root).unwrap();
    (store, root)
}

fn doc(path: &str, text: &str) -> DocInput {
    DocInput {
        path: path.to_string(),
        text: text.to_string(),
    }
}

fn excl(path: &str, bytes: u64, reason: &str, sentence: &str) -> ExcludedInput {
    ExcludedInput {
        path: path.to_string(),
        bytes,
        reason: reason.to_string(),
        sentence: sentence.to_string(),
    }
}

fn run_input(library_id: &str, mind_id: &str, run_id: &str) -> RunInput {
    RunInput {
        library_id: library_id.to_string(),
        mind_id: mind_id.to_string(),
        run_id: run_id.to_string(),
        doc_digests: vec!["d1".to_string(), "d2".to_string()],
        harness: "harness-x".to_string(),
        tier: "standard".to_string(),
        model: "model-y".to_string(),
        embedder_config: serde_json::json!({"provider": "local", "dims": 8}),
        self_loop_summary: Some("loop summary".to_string()),
        note: Some("run note".to_string()),
    }
}

fn expect_err<T>(result: Result<T, StoreError>, code: &str) -> StoreError {
    match result {
        Ok(_) => panic!("expected {code} error, got Ok"),
        Err(error) => {
            assert_eq!(error.code().to_string(), code);
            assert!(!error.to_string().is_empty());
            assert!(!format!("{error:?}").is_empty());
            error
        }
    }
}

fn assert_no_root(value: &str, root: &Path) {
    let needle = root.to_string_lossy();
    assert!(
        !value.contains(needle.as_ref()),
        "value leaks the absolute root: {value}"
    );
}

fn assert_library_no_root(library: &Library, root: &Path) {
    for value in [
        &library.id,
        &library.name,
        &library.description,
        &library.created_at,
        &library.updated_at,
    ] {
        assert_no_root(value, root);
    }
    for document in &library.documents {
        assert_no_root(&document.path, root);
        assert_no_root(&document.digest, root);
        for alias in &document.aliases {
            assert_no_root(alias, root);
        }
    }
    for item in &library.excluded {
        assert_no_root(&item.path, root);
        assert_no_root(&item.reason, root);
        assert_no_root(&item.sentence, root);
    }
}

fn assert_run_no_root(record: &RunRecord, root: &Path) {
    for value in [
        record.id.as_str(),
        record.library_id.as_str(),
        record.mind_id.as_str(),
        record.run_id.as_str(),
        record.harness.as_str(),
        record.tier.as_str(),
        record.model.as_str(),
        record.created_at.as_str(),
    ] {
        assert_no_root(value, root);
    }
    for digest in &record.doc_digests {
        assert_no_root(digest, root);
    }
    if let Some(summary) = &record.self_loop_summary {
        assert_no_root(summary, root);
    }
    if let Some(note) = &record.note {
        assert_no_root(note, root);
    }
    assert_no_root(&record.embedder_config.to_string(), root);
}

fn assert_digest(value: &str) {
    assert_eq!(value.len(), 64, "digest must be 64 characters: {value}");
    assert!(
        value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)),
        "digest must be lowercase hex: {value}"
    );
}

fn assert_iso8601_utc(value: &str) {
    assert!(value.len() >= 20, "iso timestamp too short: {value}");
    let bytes = value.as_bytes();
    assert!(bytes[..4].iter().all(u8::is_ascii_digit), "year: {value}");
    assert_eq!(bytes[4], b'-', "separator: {value}");
    assert!(bytes[5..7].iter().all(u8::is_ascii_digit), "month: {value}");
    assert_eq!(bytes[7], b'-', "separator: {value}");
    assert!(bytes[8..10].iter().all(u8::is_ascii_digit), "day: {value}");
    assert_eq!(bytes[10], b'T', "separator: {value}");
    assert!(
        bytes[11..13].iter().all(u8::is_ascii_digit),
        "hour: {value}"
    );
    assert_eq!(bytes[13], b':', "separator: {value}");
    assert!(
        bytes[14..16].iter().all(u8::is_ascii_digit),
        "minute: {value}"
    );
    assert_eq!(bytes[16], b':', "separator: {value}");
    assert!(
        bytes[17..19].iter().all(u8::is_ascii_digit),
        "second: {value}"
    );
    let mut rest = &value[19..];
    if let Some(fraction) = rest.strip_prefix('.') {
        let cut = fraction
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(fraction.len());
        assert!(cut > 0, "fraction digits: {value}");
        rest = &fraction[cut..];
    }
    assert!(rest == "Z" || rest == "+00:00", "utc suffix: {value}");
}

fn iso_key(value: &str) -> (u32, u32, u32, u32, u32, u32, u32) {
    assert_iso8601_utc(value);
    let number =
        |range: std::ops::Range<usize>| -> u32 { value[range].parse().expect("iso digits") };
    let nanos = match value.get(19..).unwrap_or("").strip_prefix('.') {
        Some(fraction) => {
            let digits: String = fraction
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            let mut padded = digits;
            while padded.len() < 9 {
                padded.push('0');
            }
            padded[..9].parse().expect("iso fraction")
        }
        None => 0,
    };
    (
        number(0..4),
        number(5..7),
        number(8..10),
        number(11..13),
        number(14..16),
        number(17..19),
        nanos,
    )
}

fn find_document<'a>(library: &'a Library, path: &str) -> &'a Document {
    library
        .documents
        .iter()
        .find(|document| document.path == path)
        .unwrap_or_else(|| panic!("missing document {path}"))
}

fn documents_snapshot(library: &Library) -> Vec<(String, String, u64, Vec<String>)> {
    library
        .documents
        .iter()
        .map(|document| {
            (
                document.path.clone(),
                document.digest.clone(),
                document.bytes,
                document.aliases.clone(),
            )
        })
        .collect()
}

fn tree(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, base: &Path, out: &mut Vec<String>) {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let relative = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .to_string();
            out.push(relative);
            if path.is_dir() {
                walk(&path, base, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out
}

#[test]
fn open_rejects_relative_parent_and_symlink_roots_without_leaking_root() {
    let (_temp, base) = temp_base();

    let relative = Path::new("relative/libraries");
    expect_err(Store::open(relative), "INVALID_ROOT");

    let with_parent = base.join("nested").join("..").join("libraries");
    let error = expect_err(Store::open(&with_parent), "INVALID_ROOT");
    assert_no_root(&error.to_string(), &with_parent);

    let real_root = base.join("real-root");
    std::fs::create_dir_all(&real_root).unwrap();
    let link_root = base.join("link-root");
    std::os::unix::fs::symlink(&real_root, &link_root).unwrap();
    let error = expect_err(Store::open(&link_root), "INVALID_ROOT");
    assert_no_root(&error.to_string(), &link_root);

    let real_dir = base.join("real-dir");
    std::fs::create_dir_all(&real_dir).unwrap();
    let link_dir = base.join("link-dir");
    std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();
    let through_link = link_dir.join("child");
    let error = expect_err(Store::open(&through_link), "INVALID_ROOT");
    assert_no_root(&error.to_string(), &through_link);

    // A missing absolute root is created and returned values never leak it.
    let created = base.join("missing").join("libraries");
    let store = Store::open(&created).unwrap();
    assert!(created.is_dir());
    let library = store.create_library("Notes", Some("first")).unwrap();
    assert_library_no_root(&library, &created);
}

#[test]
fn library_crud_updates_meta_and_delete_cascades_runs() {
    let (_temp, base) = temp_base();
    let (store, root) = open_store(&base);

    assert!(store.list_libraries().unwrap().is_empty());
    expect_err(store.create_library("", None), "INVALID_INPUT");
    expect_err(store.create_library("   ", Some("x")), "INVALID_INPUT");

    let first = store.create_library("Notes", Some("field notes")).unwrap();
    let second = store.create_library("Journal", None).unwrap();
    assert_library_no_root(&first, &root);
    assert_library_no_root(&second, &root);
    assert!(!first.id.is_empty());
    assert!(!second.id.is_empty());
    assert_ne!(first.id, second.id);
    for id in [&first.id, &second.id] {
        assert!(
            id.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-'),
            "library id must use only [a-z0-9_-]: {id}"
        );
    }
    assert_eq!(first.name, "Notes");
    assert_eq!(first.description, "field notes");
    assert_eq!(second.name, "Journal");
    assert_eq!(second.description, "");
    assert!(first.documents.is_empty());
    assert!(first.excluded.is_empty());
    assert_iso8601_utc(&first.created_at);
    assert_iso8601_utc(&first.updated_at);

    let listed = store.list_libraries().unwrap();
    assert_eq!(listed.len(), 2);
    let mut listed_ids: Vec<&str> = listed.iter().map(|item| item.id.as_str()).collect();
    listed_ids.sort_unstable();
    let mut expected_ids = vec![first.id.as_str(), second.id.as_str()];
    expected_ids.sort_unstable();
    assert_eq!(listed_ids, expected_ids);

    let fetched = store.get_library(&first.id).unwrap();
    assert_eq!(fetched.id, first.id);
    assert_eq!(fetched.name, "Notes");
    assert_eq!(fetched.description, "field notes");
    assert_eq!(fetched.created_at, first.created_at);

    let updated = store
        .update_meta(&first.id, Some("Renamed"), Some("new description"))
        .unwrap();
    assert_eq!(updated.name, "Renamed");
    assert_eq!(updated.description, "new description");
    assert_eq!(updated.created_at, first.created_at);
    assert_iso8601_utc(&updated.updated_at);
    assert_library_no_root(&updated, &root);

    let renamed_only = store
        .update_meta(&first.id, None, Some("desc only"))
        .unwrap();
    assert_eq!(renamed_only.name, "Renamed");
    assert_eq!(renamed_only.description, "desc only");

    let name_only = store
        .update_meta(&first.id, Some("Name only"), None)
        .unwrap();
    assert_eq!(name_only.name, "Name only");
    assert_eq!(name_only.description, "desc only");

    expect_err(store.get_library("missing-library"), "NOT_FOUND");
    expect_err(store.get_library("../escape"), "INVALID_ID");
    expect_err(store.get_library("a/b"), "INVALID_ID");
    expect_err(store.get_library(""), "INVALID_ID");
    expect_err(store.get_library(".."), "INVALID_ID");
    expect_err(
        store.update_meta("missing-library", Some("x"), None),
        "NOT_FOUND",
    );

    store
        .record_run(run_input(&first.id, "mind-1", "run-1"))
        .unwrap();
    assert_eq!(store.list_runs(Some(&first.id), None).unwrap().len(), 1);
    store.delete_library(&first.id).unwrap();
    expect_err(store.get_library(&first.id), "NOT_FOUND");
    assert!(store.list_runs(Some(&first.id), None).unwrap().is_empty());
    assert!(store.list_runs(None, None).unwrap().is_empty());
    assert_eq!(store.list_libraries().unwrap().len(), 1);
    assert_eq!(store.get_library(&second.id).unwrap().name, "Journal");
}

#[test]
fn upsert_documents_hashes_exact_bytes_dedupes_aliases_and_sorts() {
    let (_temp, base) = temp_base();
    let (store, root) = open_store(&base);
    let library = store.create_library("Corpus", None).unwrap();

    let upserted = store
        .upsert_documents(
            &library.id,
            &[
                doc("zeta.md", "abc"),
                doc("notes/alpha.md", "same body"),
                doc("notes/beta.md", "same body"),
                doc("middle.md", "middle body"),
                doc("unicode.md", "你好\n"),
            ],
            &[
                excl("skipped/z.md", 10, "not_text", "sentence z"),
                excl("skipped/a.md", 20, "system", "sentence a"),
                excl("skipped/z.md", 30, "temp", "sentence z updated"),
            ],
        )
        .unwrap();
    assert_library_no_root(&upserted, &root);

    let paths: Vec<&str> = upserted
        .documents
        .iter()
        .map(|document| document.path.as_str())
        .collect();
    assert_eq!(
        paths,
        vec!["middle.md", "notes/alpha.md", "unicode.md", "zeta.md"]
    );
    for document in &upserted.documents {
        assert_digest(&document.digest);
    }

    let known = find_document(&upserted, "zeta.md");
    assert_eq!(known.digest, KNOWN_ABC_DIGEST);
    assert_eq!(known.bytes, 3);
    assert!(known.aliases.is_empty());

    let aliased = find_document(&upserted, "notes/alpha.md");
    assert_eq!(aliased.bytes, 9);
    assert_eq!(aliased.aliases, vec!["notes/beta.md".to_string()]);
    assert!(upserted
        .documents
        .iter()
        .all(|document| document.path != "notes/beta.md"));

    let unicode = find_document(&upserted, "unicode.md");
    assert_eq!(unicode.bytes, 7);

    let middle = find_document(&upserted, "middle.md");
    assert_eq!(middle.bytes, 11);
    assert_ne!(known.digest, aliased.digest);
    assert_ne!(known.digest, middle.digest);
    assert_ne!(aliased.digest, unicode.digest);

    let excluded_paths: Vec<&str> = upserted
        .excluded
        .iter()
        .map(|item| item.path.as_str())
        .collect();
    assert_eq!(excluded_paths, vec!["skipped/a.md", "skipped/z.md"]);
    assert_eq!(upserted.excluded[0].bytes, 20);
    assert_eq!(upserted.excluded[0].reason, "system");
    assert_eq!(upserted.excluded[0].sentence, "sentence a");
    assert_eq!(upserted.excluded[1].bytes, 30);
    assert_eq!(upserted.excluded[1].reason, "temp");
    assert_eq!(upserted.excluded[1].sentence, "sentence z updated");
}

#[test]
fn upsert_documents_replaces_same_path_idempotently() {
    let (_temp, base) = temp_base();
    let (store, _root) = open_store(&base);
    let library = store.create_library("Corpus", None).unwrap();

    let first = store
        .upsert_documents(&library.id, &[doc("notes.md", "first version")], &[])
        .unwrap();
    assert_eq!(first.documents.len(), 1);
    assert_eq!(first.documents[0].bytes, 13);

    let replaced = store
        .upsert_documents(&library.id, &[doc("notes.md", "second version")], &[])
        .unwrap();
    assert_eq!(replaced.documents.len(), 1);
    assert_eq!(replaced.documents[0].path, "notes.md");
    assert_eq!(replaced.documents[0].bytes, 14);
    assert_ne!(first.documents[0].digest, replaced.documents[0].digest);
    assert_eq!(
        store.read_document(&library.id, "notes.md").unwrap().text,
        "second version"
    );

    let repeated = store
        .upsert_documents(&library.id, &[doc("notes.md", "second version")], &[])
        .unwrap();
    assert_eq!(repeated.documents.len(), 1);
    assert_eq!(repeated.documents[0].digest, replaced.documents[0].digest);

    expect_err(
        store.upsert_documents("missing-library", &[doc("a.md", "x")], &[]),
        "NOT_FOUND",
    );
    expect_err(
        store.upsert_documents("../escape", &[doc("a.md", "x")], &[]),
        "INVALID_ID",
    );
}

#[test]
fn remove_documents_removes_primary_and_alias_only() {
    let (_temp, base) = temp_base();
    let (store, _root) = open_store(&base);
    let library = store.create_library("Corpus", None).unwrap();

    let after_upsert = store
        .upsert_documents(
            &library.id,
            &[
                doc("a.md", "same"),
                doc("b.md", "same"),
                doc("c.md", "other"),
            ],
            &[],
        )
        .unwrap();
    assert_eq!(after_upsert.documents.len(), 2);
    assert_eq!(
        find_document(&after_upsert, "a.md").aliases,
        vec!["b.md".to_string()]
    );

    let after_alias = store
        .remove_documents(&library.id, &["b.md".to_string()])
        .unwrap();
    assert_eq!(after_alias.documents.len(), 2);
    assert!(find_document(&after_alias, "a.md").aliases.is_empty());
    expect_err(store.read_document(&library.id, "b.md"), "NOT_FOUND");
    assert_eq!(
        store.read_document(&library.id, "a.md").unwrap().text,
        "same"
    );

    let after_primary = store
        .remove_documents(&library.id, &["a.md".to_string()])
        .unwrap();
    assert_eq!(after_primary.documents.len(), 1);
    assert_eq!(after_primary.documents[0].path, "c.md");
    expect_err(store.read_document(&library.id, "a.md"), "NOT_FOUND");
    expect_err(store.read_document(&library.id, "b.md"), "NOT_FOUND");

    expect_err(
        store.remove_documents(&library.id, &["../escape.md".to_string()]),
        "INVALID_PATH",
    );
    expect_err(
        store.remove_documents("missing-library", &["c.md".to_string()]),
        "NOT_FOUND",
    );
}

#[test]
fn read_document_returns_exact_text_for_primary_and_alias() {
    let (_temp, base) = temp_base();
    let (store, root) = open_store(&base);
    let library = store.create_library("Corpus", None).unwrap();
    let exact = "\u{feff}  leading\r\nline two\t\nlast line\n";

    let upserted = store
        .upsert_documents(
            &library.id,
            &[
                doc("docs/one.md", exact),
                doc("docs/alias-of-one.md", exact),
            ],
            &[],
        )
        .unwrap();
    assert_eq!(upserted.documents.len(), 1);
    let stored = &upserted.documents[0];
    assert_eq!(stored.path, "docs/one.md");
    assert_eq!(stored.aliases, vec!["docs/alias-of-one.md".to_string()]);
    assert_eq!(stored.bytes, exact.len() as u64);
    assert_digest(&stored.digest);

    let primary = store.read_document(&library.id, "docs/one.md").unwrap();
    assert_eq!(primary.path, "docs/one.md");
    assert_eq!(primary.digest, stored.digest);
    assert_eq!(primary.text, exact);

    let via_alias = store
        .read_document(&library.id, "docs/alias-of-one.md")
        .unwrap();
    assert_eq!(via_alias.path, "docs/one.md");
    assert_eq!(via_alias.digest, stored.digest);
    assert_eq!(via_alias.text, exact);
    assert_no_root(&primary.path, &root);
    assert_no_root(&primary.digest, &root);

    expect_err(
        store.read_document(&library.id, "docs/missing.md"),
        "NOT_FOUND",
    );
    expect_err(
        store.read_document(&library.id, "../outside.md"),
        "INVALID_PATH",
    );
    expect_err(
        store.read_document(&library.id, "/etc/passwd"),
        "INVALID_PATH",
    );
    expect_err(store.read_document(&library.id, "a\\b.md"), "INVALID_PATH");
    expect_err(
        store.read_document(&library.id, "a\u{0001}.md"),
        "INVALID_PATH",
    );
    expect_err(store.read_document("a/b", "docs/one.md"), "INVALID_ID");
}

#[test]
fn search_documents_is_case_insensitive_ordered_and_read_only() {
    let (_temp, base) = temp_base();
    let (store, root) = open_store(&base);
    let library = store.create_library("Corpus", None).unwrap();

    let upserted = store
        .upsert_documents(
            &library.id,
            &[
                doc(
                    "zeta.md",
                    "needle at top\nno match here\n   another NEEDLE line   \nneedle needle twice\n",
                ),
                doc("Alpha.md", "none\nindented needle\n"),
                doc("beta.txt", "first\nNEEDLE second\n"),
            ],
            &[],
        )
        .unwrap();
    let digest_of = |path: &str| find_document(&upserted, path).digest.clone();

    let tree_before = tree(&root);
    let snapshot_before = documents_snapshot(&upserted);
    let updated_before = upserted.updated_at.clone();

    let hits = store.search_documents(&library.id, "needle").unwrap();
    let observed: Vec<(&str, u64, &str)> = hits
        .iter()
        .map(|hit| (hit.path.as_str(), hit.line, hit.snippet.as_str()))
        .collect();
    assert_eq!(
        observed,
        vec![
            ("Alpha.md", 2, "indented needle"),
            ("beta.txt", 2, "NEEDLE second"),
            ("zeta.md", 1, "needle at top"),
            ("zeta.md", 3, "another NEEDLE line"),
            ("zeta.md", 4, "needle needle twice"),
        ]
    );
    for hit in &hits {
        assert_eq!(hit.digest, digest_of(&hit.path));
        assert_digest(&hit.digest);
        assert_no_root(&hit.path, &root);
        assert_no_root(&hit.digest, &root);
        assert_no_root(&hit.snippet, &root);
    }

    let upper = store.search_documents(&library.id, "NEEDLE").unwrap();
    assert_eq!(
        upper
            .iter()
            .map(|hit| (hit.path.as_str(), hit.line, hit.snippet.as_str()))
            .collect::<Vec<_>>(),
        observed
    );

    assert!(store.search_documents(&library.id, "").unwrap().is_empty());
    assert!(store
        .search_documents(&library.id, "   \t\n")
        .unwrap()
        .is_empty());
    assert!(store
        .search_documents(&library.id, "absent-token")
        .unwrap()
        .is_empty());

    let after = store.get_library(&library.id).unwrap();
    assert_eq!(documents_snapshot(&after), snapshot_before);
    assert_eq!(after.updated_at, updated_before);
    assert_eq!(tree(&root), tree_before);

    expect_err(
        store.search_documents("missing-library", "needle"),
        "NOT_FOUND",
    );
    expect_err(store.search_documents("../escape", "needle"), "INVALID_ID");
}

#[test]
fn record_run_and_list_runs_filter_and_preserve_provenance() {
    let (_temp, base) = temp_base();
    let (store, root) = open_store(&base);
    let library_a = store.create_library("Alpha", None).unwrap();
    let library_b = store.create_library("Beta", None).unwrap();

    expect_err(
        store.record_run(run_input("missing-library", "mind-1", "run-0")),
        "NOT_FOUND",
    );
    expect_err(
        store.record_run(run_input("../escape", "mind-1", "run-0")),
        "INVALID_ID",
    );

    let config = serde_json::json!({
        "provider": "local",
        "model": "bge",
        "dims": 384,
        "nested": { "values": [1, 2, 3], "flag": true },
    });
    let first = store
        .record_run(RunInput {
            library_id: library_a.id.clone(),
            mind_id: "mind-1".to_string(),
            run_id: "run-1".to_string(),
            doc_digests: vec!["d1".to_string(), "d2".to_string()],
            harness: "harness-x".to_string(),
            tier: "standard".to_string(),
            model: "model-y".to_string(),
            embedder_config: config.clone(),
            self_loop_summary: Some("loop summary".to_string()),
            note: Some("note one".to_string()),
        })
        .unwrap();
    assert_eq!(first.library_id, library_a.id);
    assert_eq!(first.mind_id, "mind-1");
    assert_eq!(first.run_id, "run-1");
    assert_eq!(first.doc_digests, vec!["d1".to_string(), "d2".to_string()]);
    assert_eq!(first.harness, "harness-x");
    assert_eq!(first.tier, "standard");
    assert_eq!(first.model, "model-y");
    assert_eq!(first.embedder_config, config);
    assert_eq!(first.self_loop_summary.as_deref(), Some("loop summary"));
    assert_eq!(first.note.as_deref(), Some("note one"));
    assert_iso8601_utc(&first.created_at);
    assert!(!first.id.is_empty());

    let second = store
        .record_run(RunInput {
            library_id: library_a.id.clone(),
            mind_id: "mind-2".to_string(),
            run_id: "run-2".to_string(),
            doc_digests: vec!["d3".to_string()],
            harness: "harness-z".to_string(),
            tier: "deep".to_string(),
            model: "model-w".to_string(),
            embedder_config: serde_json::json!({"provider": "other"}),
            self_loop_summary: None,
            note: None,
        })
        .unwrap();
    assert_eq!(second.self_loop_summary, None);
    assert_eq!(second.note, None);
    assert_eq!(second.doc_digests, vec!["d3".to_string()]);
    assert_iso8601_utc(&second.created_at);

    let third = store
        .record_run(RunInput {
            library_id: library_b.id.clone(),
            mind_id: "mind-1".to_string(),
            run_id: "run-3".to_string(),
            doc_digests: vec!["d4".to_string()],
            harness: "harness-x".to_string(),
            tier: "standard".to_string(),
            model: "model-y".to_string(),
            embedder_config: serde_json::json!({}),
            self_loop_summary: Some("loop".to_string()),
            note: None,
        })
        .unwrap();
    let fourth = store
        .record_run(RunInput {
            library_id: library_a.id.clone(),
            mind_id: "mind-1".to_string(),
            run_id: "run-4".to_string(),
            doc_digests: vec!["d5".to_string()],
            harness: "harness-x".to_string(),
            tier: "standard".to_string(),
            model: "model-y".to_string(),
            embedder_config: serde_json::json!({}),
            self_loop_summary: None,
            note: Some("note four".to_string()),
        })
        .unwrap();

    for record in [&first, &second, &third, &fourth] {
        assert_run_no_root(record, &root);
        assert!(!record.id.is_empty());
        assert_iso8601_utc(&record.created_at);
    }
    let mut unique_ids = vec![
        first.id.clone(),
        second.id.clone(),
        third.id.clone(),
        fourth.id.clone(),
    ];
    unique_ids.sort();
    unique_ids.dedup();
    assert_eq!(unique_ids.len(), 4);

    let all = store.list_runs(None, None).unwrap();
    assert_eq!(all.len(), 4);
    let ids = |runs: &[RunRecord]| -> Vec<String> {
        runs.iter().map(|record| record.id.clone()).collect()
    };
    assert_eq!(ids(&all), ids(&store.list_runs(None, None).unwrap()));
    for pair in all.windows(2) {
        let left = (iso_key(&pair[0].created_at), pair[0].id.as_str());
        let right = (iso_key(&pair[1].created_at), pair[1].id.as_str());
        assert!(left <= right, "runs must order by createdAt then id");
    }

    let by_library = store.list_runs(Some(&library_a.id), None).unwrap();
    assert_eq!(by_library.len(), 3);
    assert_eq!(
        ids(&by_library),
        all.iter()
            .filter(|record| record.library_id == library_a.id)
            .map(|record| record.id.clone())
            .collect::<Vec<_>>()
    );

    let by_mind = store.list_runs(None, Some("mind-1")).unwrap();
    assert_eq!(by_mind.len(), 3);
    assert_eq!(
        ids(&by_mind),
        all.iter()
            .filter(|record| record.mind_id == "mind-1")
            .map(|record| record.id.clone())
            .collect::<Vec<_>>()
    );

    let both = store
        .list_runs(Some(&library_a.id), Some("mind-1"))
        .unwrap();
    assert_eq!(both.len(), 2);
    assert_eq!(
        ids(&both),
        all.iter()
            .filter(|record| record.library_id == library_a.id && record.mind_id == "mind-1")
            .map(|record| record.id.clone())
            .collect::<Vec<_>>()
    );
    assert!(store
        .list_runs(None, Some("mind-missing"))
        .unwrap()
        .is_empty());

    store.delete_runs_for_library(&library_a.id).unwrap();
    assert!(store
        .list_runs(Some(&library_a.id), None)
        .unwrap()
        .is_empty());
    assert_eq!(
        ids(&store.list_runs(None, None).unwrap()),
        vec![third.id.clone()]
    );
    assert_eq!(store.get_library(&library_a.id).unwrap().id, library_a.id);

    store.delete_runs_for_library(&library_b.id).unwrap();
    assert!(store.list_runs(None, None).unwrap().is_empty());
    store.delete_runs_for_library(&library_b.id).unwrap();
}

#[test]
fn invalid_paths_are_rejected_and_writes_never_escape_root() {
    let (_temp, base) = temp_base();
    let (store, root) = open_store(&base);
    let library = store.create_library("Corpus", None).unwrap();

    let escape_path = base.join("escape.md");
    let absolute_escape = escape_path.to_string_lossy().to_string();
    let too_long = format!("{}.md", "a".repeat(1022));
    assert!(too_long.len() > 1024);
    let invalid_paths = [
        "",
        "/absolute.md",
        absolute_escape.as_str(),
        "../escape.md",
        "a/../b.md",
        "./dot.md",
        "a/./b.md",
        "a\\b.md",
        "a\u{0001}.md",
        "a\u{007f}.md",
        "a\nb.md",
        "a//b.md",
        "trailing/",
        too_long.as_str(),
    ];

    let tree_before = tree(&root);
    for bad in invalid_paths {
        let error = expect_err(
            store.upsert_documents(&library.id, &[doc(bad, "x")], &[]),
            "INVALID_PATH",
        );
        assert_no_root(&error.to_string(), &root);
    }
    assert!(!escape_path.exists());
    assert_eq!(tree(&root), tree_before);
    assert!(store.get_library(&library.id).unwrap().documents.is_empty());

    let exact_limit = format!("{}.md", "a".repeat(1021));
    assert_eq!(exact_limit.len(), 1024);
    let accepted = store
        .upsert_documents(&library.id, &[doc(&exact_limit, "edge")], &[])
        .unwrap();
    assert_eq!(accepted.documents.len(), 1);
    assert_eq!(accepted.documents[0].path, exact_limit);

    let over_limit = format!("{}.md", "a".repeat(1022));
    assert_eq!(over_limit.len(), 1025);
    expect_err(
        store.upsert_documents(&library.id, &[doc(&over_limit, "over")], &[]),
        "INVALID_PATH",
    );

    expect_err(
        store.upsert_documents("../escape", &[doc("ok.md", "x")], &[]),
        "INVALID_ID",
    );
    expect_err(store.delete_library(".."), "INVALID_ID");
    expect_err(store.delete_library("a/b"), "INVALID_ID");
}

#[test]
fn store_error_implements_standard_traits_and_exposes_stable_codes() {
    fn assert_error_traits<E: std::error::Error + std::fmt::Display + std::fmt::Debug>() {}
    assert_error_traits::<StoreError>();

    let (_temp, base) = temp_base();
    let invalid_root = Store::open(Path::new("relative"))
        .err()
        .expect("relative root must fail");
    assert_eq!(invalid_root.code().to_string(), "INVALID_ROOT");
    assert!(!invalid_root.to_string().is_empty());
    assert!(!format!("{invalid_root:?}").is_empty());
    let boxed: Box<dyn std::error::Error> = Box::new(invalid_root);

    let (store, _root) = open_store(&base);
    let invalid_input = store
        .create_library("  ", None)
        .err()
        .expect("blank name must fail");
    let invalid_id = store
        .get_library("../x")
        .err()
        .expect("traversal id must fail");
    let not_found = store
        .get_library("missing-library")
        .err()
        .expect("missing library must fail");
    let library = store.create_library("Corpus", None).unwrap();
    let invalid_path = store
        .read_document(&library.id, "../x.md")
        .err()
        .expect("traversal path must fail");

    let codes = [
        (&invalid_input, "INVALID_INPUT"),
        (&invalid_id, "INVALID_ID"),
        (&not_found, "NOT_FOUND"),
        (&invalid_path, "INVALID_PATH"),
    ];
    for (error, expected) in codes {
        assert_eq!(error.code().to_string(), expected);
        assert!(!error.to_string().is_empty());
        assert!(!format!("{error:?}").is_empty());
        let _: &dyn std::error::Error = error;
    }
    drop(boxed);
}
