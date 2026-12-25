//! The head-enumeration cost proof.
//! This lives in its own test binary on purpose: the read counters in
//! `mindcore_runtime::knowledge::store::reads` are process-global, so a measurement only
//! discriminates where nothing else shares them.
//!
//! The claim under test is the store's cost contract: enumerating a collection reads one ref
//! name and one commit per head, and never reads a document blob or walks a parent chain; and one
//! `head()` read costs one commit whatever the chain length. With the counters in place, an
//! implementation that read each head's blob, or walked its chain before returning the same
//! trailers, fails here — an outcome-only comparison could not see it.
//!
//! Both measurements share the counters, so they are one test: a second function in this binary
//! could run in parallel and reset the tally between `reset` and `tally`.

use mindcore_runtime::knowledge::store::reads;
use mindcore_runtime::knowledge::store::GitDocumentStore;
use mindcore_spi::knowledge::{DocumentRef, DocumentStore, StageRequest};

fn entry(id: &str) -> DocumentRef {
    DocumentRef {
        collection: "mind:contract".to_owned(),
        entry_id: id.to_owned(),
    }
}

#[tokio::test]
async fn heads_costs_one_commit_read_per_head_and_nothing_else() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store = GitDocumentStore::init(dir.path()).expect("bare repository");
    let attempt = store.begin_attempt().await.expect("attempt");

    // One document with two versions and an 8 KiB body, one with a single version, one
    // tombstoned: three heads, one of them the largest body in the collection.
    let big = format!("# Big\n\n{}\n", "x".repeat(8192));
    let long = entry("long-chain");
    let first = store
        .stage(StageRequest {
            document: &long,
            path: "docs/long.md",
            bytes: big.as_bytes(),
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("stage v1");
    store.publish(&attempt, &first).await.expect("publish v1");
    let second = store
        .stage(StageRequest {
            document: &long,
            path: "docs/long.md",
            bytes: b"# Big\n\nv2\n",
            expected_base: Some(1),
            attempt: &attempt,
        })
        .await
        .expect("stage v2");
    store.publish(&attempt, &second).await.expect("publish v2");

    let short = entry("short-chain");
    let only = store
        .stage(StageRequest {
            document: &short,
            path: "docs/short.md",
            bytes: b"# Small\n",
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("stage");
    store.publish(&attempt, &only).await.expect("publish");

    let stoned = entry("stoned");
    let live = store
        .stage(StageRequest {
            document: &stoned,
            path: "docs/stoned.md",
            bytes: b"# Stone\n",
            expected_base: None,
            attempt: &attempt,
        })
        .await
        .expect("stage");
    store.publish(&attempt, &live).await.expect("publish");
    let dead = store
        .stage(StageRequest {
            document: &stoned,
            path: "docs/stoned.md",
            bytes: b"",
            expected_base: Some(1),
            attempt: &attempt,
        })
        .await
        .expect("stage");
    store.publish(&attempt, &dead).await.expect("publish");

    reads::reset();
    let heads = store.heads("mind:contract").expect("heads");
    let tally = reads::tally();

    assert_eq!(
        heads
            .iter()
            .map(|head| (head.document.entry_id.as_str(), head.version, head.deleted))
            .collect::<Vec<_>>(),
        vec![
            ("long-chain", 2, false),
            ("short-chain", 1, false),
            ("stoned", 2, true),
        ],
        "one entry per head, ordered by entry id, from each head's own commit"
    );
    assert_eq!(
        tally,
        (0, heads.len(), 0),
        "three heads must cost three commit reads: {} document reads and {} parent walks \
         mean the enumeration touched a blob or a chain",
        tally.0,
        tally.2
    );

    // The second measurement, in the same function: the counters are process-global, so a second
    // test in this binary could run in parallel and reset this tally between `reset` and `tally`.
    {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("solo");
        for (base, bytes) in [
            (None, b"# Solo\n".as_slice()),
            (Some(1), b"# Solo\n\nv2\n"),
            (Some(2), b"# Solo\n\nv3\n"),
        ] {
            let candidate = store
                .stage(StageRequest {
                    document: &document,
                    path: "docs/solo.md",
                    bytes,
                    expected_base: base,
                    attempt: &attempt,
                })
                .await
                .expect("stage");
            store.publish(&attempt, &candidate).await.expect("publish");
        }

        // `head()` is the one-ref/one-commit path by contract; a three-version chain must not
        // make it read more than the head commit.
        reads::reset();
        let head = store.head(&document).await.expect("head").expect("head");
        assert_eq!(head.version, 3);
        assert_eq!(
            reads::tally(),
            (0, 1, 0),
            "head() reads one commit whatever the chain length"
        );
    }

    // A bounded read touches only the commits between the head and the requested version.
    // Eight versions of one document, then reads of the newest ones: the work must be local, not
    // linear in the document's whole history.
    {
        let dir = tempfile::tempdir().expect("temp dir");
        let store = GitDocumentStore::init(dir.path()).expect("bare repository");
        let attempt = store.begin_attempt().await.expect("attempt");
        let document = entry("deep");
        for version in 1..=8u64 {
            let body = format!("# Deep\n\nv{version}\n");
            let candidate = store
                .stage(StageRequest {
                    document: &document,
                    path: "docs/deep.md",
                    bytes: body.as_bytes(),
                    expected_base: (version > 1).then_some(version - 1),
                    attempt: &attempt,
                })
                .await
                .expect("stage");
            store.publish(&attempt, &candidate).await.expect("publish");
        }

        // `blob` of the head: one commit for the version lookup, one document read for the bytes.
        reads::reset();
        let bytes = store
            .blob(&mindcore_spi::knowledge::DocumentVersion {
                document: document.clone(),
                version: 8,
            })
            .await
            .expect("blob");
        assert_eq!(bytes, b"# Deep\n\nv8\n".to_vec());
        assert_eq!(
            reads::tally(),
            (1, 1, 0),
            "reading the head version must not walk the chain: one commit, one document"
        );

        let head = store.head(&document).await.expect("head").expect("head");
        let newest = mindcore_spi::knowledge::DocumentVersion {
            document: document.clone(),
            version: head.version,
        };

        // `log` of the single head version: one commit, no document.
        reads::reset();
        let log = store.log(&newest, &newest).await.expect("log");
        assert_eq!(log.len(), 1);
        assert_eq!(
            reads::tally(),
            (0, 1, 0),
            "a one-version log stops at its endpoint instead of walking to the root"
        );

        // A three-version range walks exactly three commits.
        reads::reset();
        let from = mindcore_spi::knowledge::DocumentVersion {
            document: document.clone(),
            version: 6,
        };
        let log = store.log(&from, &newest).await.expect("log");
        assert_eq!(log.len(), 3);
        assert_eq!(
            reads::tally(),
            (0, 3, 0),
            "a bounded range costs one commit per version in the range"
        );
    }
}
